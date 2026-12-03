//! What publishing composes from, read in one read transaction: the closing call's snapshot,
//! with its replay and refusal, and an update's.

use std::collections::{BTreeSet, HashMap, HashSet};

use reviewq_protocol::api::reports::{
    DiscussionAssessment, FindingDisposition, ReportSummary, VersionKind,
};
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{
    FindingId, GitSha, ProviderId, ReceiptId, ReportHash, RunId, TicketKey, TurnId,
};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::reviewing::results::SubmitReceipt;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::passes::{self, PassRow, RUN_TARGET};
use super::record_rows::{
    self, FINDING_COLUMNS, FINDING_WIDTH, NOTE_COLUMNS, finding_id, section_order,
};
use super::records::sequence;
use super::refusals;
use super::tool_calls::{self, submit_from};
use super::{FindingRecord, MAX_TICKET_LINKS, NoteRecord, OpenPass, PassId, ReportLinks, Reports};
use crate::Error;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::providers::git_hosting::MrIdentity;
use crate::queue;
use crate::rows::{parse, parsed_optional, stored, text};

/// What `submit_review` reads before composing.
pub enum ClosingRead {
    /// The same call was already answered. Return its acknowledgement unchanged.
    Replayed(SubmitReceipt),
    Current(Box<ClosingSnapshot>),
    /// The lead may not close the run now. Record `closing_refused`, then refuse the call
    /// with one root field error worded for the agent.
    Refused(RefusedClosing),
}

/// A closing call from a run's lead that the store refuses, with what its `closing_refused`
/// failure records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedClosing {
    pub run: RunId,
    /// The agent's turn the call ran in, when the host named it.
    pub turn: Option<TurnId>,
    /// The run's pass that is not closed, which the failure names.
    pub pass: Option<PassId>,
    /// The run's draft sequence, which the failure is recorded at.
    pub sequence: Revision,
}

/// A new closing call with the snapshot it composes from.
pub struct ClosingSnapshot {
    /// The run's lead, as the store attributed the call.
    pub caller: ToolCaller,
    /// The lead's last closing call on the run that committed.
    pub last_closing: Option<LastClosing>,
    pub snapshot: DraftSnapshot,
}

/// A committed closing call, which a repeat with nothing changed answers again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LastClosing {
    pub ack: SubmitReceipt,
    /// The run's draft sequence it committed at. An unchanged sequence means no record
    /// changed since.
    pub sequence: Revision,
    /// The assessments it closed a selected-thread pass with, so a repeat of them is told
    /// apart from assessments without a pass.
    pub assessments: Vec<DiscussionAssessment>,
}

/// Everything composing and the closing checks read, from one read transaction.
pub struct DraftSnapshot {
    pub guard: SnapshotGuard,
    pub cover: CoverFacts,
    /// The run's current version, which a new version follows.
    pub parent: Option<ParentVersion>,
    pub pass: Option<OpenPass>,
    /// In ID order: every active finding, every finding on the parent version and every
    /// finding changed since it.
    pub findings: Vec<SnapshotFinding>,
    /// Fixed sections in layout order, then extra notes in the order first saved.
    pub notes: Vec<NoteRecord>,
}

/// The state a commit rechecks. Copy it from the snapshot into the commit unchanged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnapshotGuard {
    pub lead: LeadTarget,
    /// The workspace and settings authority the version binds.
    pub authority: ReportAuthority,
    /// The run's draft sequence.
    pub sequence: Revision,
    /// The run's disposition revision: the version's starting one.
    pub disposition_revision: Revision,
    /// The current version, the parent of the one committed.
    pub head: Option<ReceiptId>,
    pub pass: Option<PassId>,
    /// The frozen batch of a selected-thread pass.
    pub batch: Option<String>,
    /// The ordinal of the lead's last accepted closing call, or 0 before its first. A closing
    /// call answered without a new version moves only this, and it moves where a full review
    /// starts, so a commit after it is stale.
    pub closing: i64,
}

/// Identifies the configured project, the Git hosting account and the checkout a report
/// binds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportAuthority(pub ReportHash);

/// The reviewed revision a version or a closing call names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RevisionEvidence {
    Exact(GitSha),
    Unknown(String),
}

impl RevisionEvidence {
    /// The exact reviewed SHA, or `None` when the revision is unknown.
    pub fn exact(&self) -> Option<&GitSha> {
        match self {
            Self::Exact(sha) => Some(sha),
            Self::Unknown(_) => None,
        }
    }
}

/// ReviewQ's own facts for the first line, the cover lines and the report's links.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoverFacts {
    pub links: ReportLinks,
    pub project_path: String,
    pub iid: MergeRequestIid,
    /// The tickets linked to the review: distinct keys in key order, at most
    /// `MAX_TICKET_LINKS`.
    pub tickets: Vec<TicketKey>,
    /// The Git host's note each discussion named by the snapshot's outcomes and monitored links
    /// resolves to, by discussion ID. A discussion ReviewQ does not track is absent.
    pub thread_notes: HashMap<String, String>,
    /// The report's title when no `title` note exists.
    pub mr_title: String,
    /// The MR's target-branch SHA, when ReviewQ knows it.
    pub target_sha: Option<GitSha>,
    /// When the snapshot was read, in Unix milliseconds: the `Checked at` time of a version
    /// that does not carry its parent's (`VersionFacts::checked_at_ms`).
    pub read_at_ms: i64,
}

/// The run's current version.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParentVersion {
    pub summary: ReportSummary,
    pub kind: VersionKind,
    /// The draft sequence it published.
    pub sequence: Revision,
    /// Its `Checked at` time, in Unix milliseconds. An update carries it unless its closing
    /// call states a new revision.
    pub checked_at_ms: i64,
}

/// A finding with what composing needs beyond its record.
#[derive(Clone)]
pub struct SnapshotFinding {
    pub record: FindingRecord,
    /// Its row among the parent version's active findings.
    pub parent: Option<ParentFinding>,
    /// The current outcome was recorded after the parent version was published.
    pub outcome_is_new: bool,
    /// Changed or assessed after the open pass opened, or after the parent version when no
    /// pass is open.
    pub touched: bool,
    /// A subagent saved or changed it after the parent version.
    pub by_subagent: bool,
    /// The user's disposition at `guard.disposition_revision`. Its blocking value, when set,
    /// overrides the lead's.
    pub disposition: Option<FindingDisposition>,
    /// Monitored discussions linked to the finding at that revision.
    pub discussion_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParentFinding {
    pub revision: RecordRevision,
    /// The lead's blocking value on the parent version.
    pub blocking: bool,
}

impl Reports<'_> {
    /// Reads what `submit_review` composes from. A known call returns `Replayed`. A call from
    /// a run's lead returns `Current`, or `Refused` when the run's workspace or
    /// settings authority or its follow-up binding changed; the caller then records
    /// `closing_refused` and refuses the call. A call from a child, or one tied to no run's
    /// lead or child, is refused with its sentence; neither records a failure.
    pub(crate) async fn closing_snapshot(
        self,
        provider: &ProviderId,
        caller: CallerLookup,
    ) -> Result<ClosingRead, Error> {
        let agent = refusals::CallingAgent::new(self.core, provider);
        self.core
            .store()
            .read(move |db| closing(db, &agent, &caller))
            .await
    }

    /// Reads what an update composes from. `NotFound` for an unknown run, `Conflict` when it
    /// has no current workspace or settings authority.
    pub(crate) async fn update_snapshot(self, run: RunId) -> Result<DraftSnapshot, Error> {
        self.core.store().read(move |db| update(db, &run)).await
    }
}

/// `submit_review`'s read: a replay, the snapshot of a call from the run's lead, or a refusal
/// the caller records.
pub(crate) fn closing(
    db: &Connection,
    agent: &refusals::CallingAgent,
    lookup: &CallerLookup,
) -> Result<ClosingRead, Error> {
    let caller = refusals::caller(db, agent, lookup, Tool::SubmitReview)?;
    if let Some((stored, _)) = tool_calls::replay(db, &caller, Tool::SubmitReview, RUN_TARGET)? {
        return Ok(ClosingRead::Replayed(submit_from(&stored)?.0));
    }
    let Some(snapshot) = read(db, caller.lead.clone())? else {
        return Ok(ClosingRead::Refused(refused(
            db,
            caller.lead.run_id().clone(),
            &caller,
        )?));
    };
    if let Some(batch) = &snapshot.guard.batch {
        let bound: bool = db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM followup_batches WHERE batch_id=?1 AND run_id=?2
                   AND lead_session_key=?3 AND state='executing' AND authority_verified=1)",
            )?
            .query_row(
                params![
                    batch,
                    caller.lead.run_id().as_str(),
                    caller.lead.session_key().as_str()
                ],
                |row| row.get(0),
            )?;
        if !bound {
            return Ok(ClosingRead::Refused(refused(
                db,
                caller.lead.run_id().clone(),
                &caller,
            )?));
        }
    }
    let last_closing = tool_calls::last_closing(db, caller.lead.run_id().as_str())?
        .map(|(result, sequence, _)| {
            let (ack, assessments) = submit_from(&record_rows::from_json(&result)?)?;
            Ok::<_, Error>(LastClosing {
                ack,
                sequence: Revision::try_from(sequence).map_err(|_| Error::Internal)?,
                assessments,
            })
        })
        .transpose()?;
    Ok(ClosingRead::Current(Box::new(ClosingSnapshot {
        caller,
        last_closing,
        snapshot,
    })))
}

fn refused(db: &Connection, run: RunId, caller: &ToolCaller) -> Result<RefusedClosing, Error> {
    let pass = passes::current(db, run.as_str())?.map(|row| row.id);
    Ok(RefusedClosing {
        sequence: sequence(db, run.as_str())?,
        run,
        turn: caller.turn.clone(),
        pass,
    })
}

/// An update's snapshot. `NotFound` for an unknown run, `Conflict` without authority.
pub(crate) fn update(db: &Connection, run: &RunId) -> Result<DraftSnapshot, Error> {
    let lead = crate::sessions::lead_for_run(db, run)?.ok_or(Error::NotFound)?;
    read(db, lead)?.ok_or(Error::Conflict)
}

/// The snapshot of `lead`'s run, or `None` when its project no longer has authority.
fn read(db: &Connection, lead: LeadTarget) -> Result<Option<DraftSnapshot>, Error> {
    let Some(authority) = for_project(db, &queue::identity(db, lead.review_id())?)? else {
        return Ok(None);
    };
    let run = lead.run_id().as_str();
    let sequence = sequence(db, run)?;
    let head: Option<(String, i64)> = db
        .prepare_cached("SELECT receipt_id, disposition_version FROM report_heads WHERE run_id=?1")?
        .query_row([run], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let disposition_revision =
        Revision::try_from(head.as_ref().map_or(0, |head| head.1)).map_err(|_| Error::Internal)?;
    let head = head.map(|(receipt, _)| parse(&receipt)).transpose()?;
    let parent = head
        .as_ref()
        .map(|receipt| super::versions::version(db, lead.run_id(), receipt))
        .transpose()?
        .map(|version| ParentVersion {
            summary: version.summary,
            kind: version.kind,
            sequence: version.draft_sequence,
            checked_at_ms: version.checked_at_ms,
        });
    let row = passes::current(db, run)?;
    let pass = row
        .as_ref()
        .map(|row| passes::describe(db, row))
        .transpose()?;
    let since = parent
        .as_ref()
        .map_or(0, |parent| parent.sequence.as_sqlite_integer());
    let closing =
        tool_calls::last_closing(db, run)?.map(|(_, sequence, ordinal)| (sequence, ordinal));
    let touched = Touched::began(row.as_ref(), closing);
    let findings = findings(
        db,
        &lead,
        head.as_ref().map(|receipt| receipt.as_str()),
        since,
        &touched,
        disposition_revision,
    )?;
    let cover = cover(
        db,
        &lead,
        pass.as_ref().and_then(|pass| pass.batch.as_ref()),
        &findings,
    )?;
    let notes = notes(db, run)?;
    Ok(Some(DraftSnapshot {
        guard: SnapshotGuard {
            lead,
            authority,
            sequence,
            disposition_revision,
            head,
            pass: row.as_ref().map(|row| row.id),
            batch: row.and_then(|row| row.batch),
            closing: closing.map_or(0, |(_, ordinal)| ordinal),
        },
        cover,
        parent,
        pass,
        findings,
        notes,
    }))
}

/// The review's own facts: its MR, the issue tracker's site, its linked tickets and the notes the
/// discussions named by `findings` resolve to.
fn cover(
    db: &Connection,
    lead: &LeadTarget,
    batch: Option<&crate::reports::FrozenBatch>,
    findings: &[SnapshotFinding],
) -> Result<CoverFacts, Error> {
    let review = lead.review_id().as_str();
    let (origin, project_path, iid, mr_title): (String, String, String, String) = db
        .prepare_cached("SELECT origin, project_path, iid, title FROM reviews WHERE review_id=?1")?
        .query_row([review], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    let iid = MergeRequestIid::new(&iid).map_err(|_| Error::Internal)?;
    let tracker_origin: Option<String> = db
        .prepare_cached("SELECT origin FROM connections WHERE kind='issue_tracker'")?
        .query_row([], |row| row.get(0))
        .optional()?;
    let tickets = db
        .prepare_cached(
            // A review keeps its tickets after they leave the board, as the queue shows it.
            "SELECT ticket_key FROM scoped_review_issues WHERE review_id=?1
             UNION SELECT ticket_key FROM retained_review_tickets WHERE review_id=?1
             ORDER BY ticket_key LIMIT ?2",
        )?
        .query_map(params![review, MAX_TICKET_LINKS as i64], |row| {
            row.get::<_, String>(0)
        })?
        .map(|key| parse(&key?))
        .collect::<Result<_, _>>()?;
    Ok(CoverFacts {
        links: ReportLinks::new(&origin, &project_path, &iid, tracker_origin.as_deref())?,
        project_path,
        iid,
        tickets,
        thread_notes: thread_notes(db, review, findings)?,
        mr_title,
        target_sha: batch.and_then(|batch| batch.target_sha.clone()),
        read_at_ms: unix_millis().ok_or(Error::Internal)?,
    })
}

/// The Git host's note each discussion that `findings` name, in an outcome or a monitored link,
/// resolves to, by discussion ID: the original note ReviewQ tracks the discussion by, in the
/// newest monitor generation that has it, and the lowest note ID when it tracks several.
fn thread_notes(
    db: &Connection,
    review: &str,
    findings: &[SnapshotFinding],
) -> Result<HashMap<String, String>, Error> {
    let named: BTreeSet<&str> = findings
        .iter()
        .flat_map(|finding| {
            let outcome = finding.record.outcome.iter();
            outcome
                .flat_map(|outcome| &outcome.discussion_ids)
                .chain(&finding.discussion_ids)
        })
        .map(String::as_str)
        .collect();
    let mut notes = HashMap::new();
    if named.is_empty() {
        return Ok(notes);
    }
    let named = serde_json::to_string(&named).map_err(|_| Error::Internal)?;
    let mut statement = db.prepare_cached(
        "SELECT discussion_id, original_note_id FROM followup_threads
         WHERE review_id=?1 AND discussion_id IN (SELECT value FROM json_each(?2))
         ORDER BY generation DESC, length(original_note_id), original_note_id",
    )?;
    let mut found = statement.query(params![review, named])?;
    while let Some(row) = found.next()? {
        notes
            .entry(row.get::<_, String>(0)?)
            .or_insert(row.get::<_, String>(1)?);
    }
    Ok(notes)
}

/// Where the work a full review is checked against began, in the run's own order rather than
/// by time.
struct Touched {
    /// A finding whose change sequence is above this was changed or assessed since.
    after_sequence: i64,
    /// An accepted `save_finding` or `set_finding_outcome` call with an ordinal above this also
    /// touched its finding, even when it equalled the stored record and so advanced nothing.
    after_call: i64,
}

impl Touched {
    /// The open pass's opening; with no pass, the lead's last accepted closing call, or the
    /// run's start when it has none. A version that settling published by itself is no
    /// closing call, so it does not move the start: what the lead did before it still counts.
    /// `closing` is that call's sequence and ordinal.
    fn began(pass: Option<&PassRow>, closing: Option<(i64, i64)>) -> Self {
        if let Some(pass) = pass {
            return Self {
                after_sequence: pass.opened_sequence,
                after_call: pass.opened_call,
            };
        }
        let (after_sequence, after_call) = closing.unwrap_or((0, 0));
        Self {
            after_sequence,
            after_call,
        }
    }
}

/// Every active finding, every finding on the parent version and every finding changed
/// since it, in ID order.
fn findings(
    db: &Connection,
    lead: &LeadTarget,
    head: Option<&str>,
    since: i64,
    touched: &Touched,
    disposition: Revision,
) -> Result<Vec<SnapshotFinding>, Error> {
    let run = lead.run_id().as_str();
    let mut parent: HashMap<u32, ParentFinding> = HashMap::new();
    if let Some(head) = head {
        let mut statement = db.prepare_cached(
            "SELECT p.finding, p.record_revision, c.blocking FROM report_findings p
             LEFT JOIN report_draft_changes c ON c.run_id=p.run_id AND c.finding IS NOT NULL
               AND c.finding=p.finding AND c.revision=p.record_revision
             WHERE p.run_id=?1 AND p.receipt_id=?2",
        )?;
        let mut found = statement.query(params![run, head])?;
        while let Some(row) = found.next()? {
            let id = finding_id(row.get(0)?)?;
            parent.insert(
                id.number(),
                ParentFinding {
                    revision: stored(row.get::<_, i64>(1)?)?,
                    blocking: row.get(2)?,
                },
            );
        }
    }
    let mut dispositions = dispositions(db, run, disposition)?;
    let mut discussions = discussions(db, lead)?;
    let parent_ids =
        serde_json::to_string(&parent.keys().collect::<Vec<_>>()).map_err(|_| Error::Internal)?;
    let by_subagents: HashSet<i64> = db
        .prepare_cached(
            "SELECT finding FROM report_draft_changes WHERE run_id=?1 AND sequence>?2
               AND finding IS NOT NULL AND author IS NOT NULL",
        )?
        .query_map(params![run, since], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let called: HashSet<i64> = db
        .prepare_cached(&format!(
            "SELECT json_extract(result, '$.id') FROM report_tool_calls
             WHERE run_id=?1 AND tool IN ('{}','{}') AND ordinal>?2",
            Tool::SaveFinding.as_str(),
            Tool::SetFindingOutcome.as_str()
        ))?
        .query_map(params![run, touched.after_call], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let sql = format!(
        "SELECT {FINDING_COLUMNS}, f.sequence, f.outcome_sequence
         FROM report_draft_findings f JOIN report_draft_changes c ON c.run_id=f.run_id AND c.sequence=f.sequence
         WHERE f.run_id=?1 AND (f.state='active' OR f.sequence>?2
           OR f.finding IN (SELECT value FROM json_each(?3)))
         ORDER BY f.finding"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut found = statement.query(params![run, since, parent_ids])?;
    let mut findings = Vec::new();
    while let Some(row) = found.next()? {
        let record = record_rows::finding(row, 0)?;
        let changed: i64 = row.get(FINDING_WIDTH)?;
        let outcome: Option<i64> = row.get(FINDING_WIDTH + 1)?;
        let key = record.id.number();
        findings.push(SnapshotFinding {
            parent: parent.get(&key).copied(),
            outcome_is_new: outcome.is_some_and(|outcome| outcome > since),
            touched: changed > touched.after_sequence || called.contains(&i64::from(key)),
            by_subagent: by_subagents.contains(&i64::from(key)),
            disposition: dispositions.remove(&key),
            discussion_ids: discussions.remove(&key).unwrap_or_default(),
            record,
        });
    }
    Ok(findings)
}

/// The user's disposition of each finding at revision `at`, by finding number.
fn dispositions(
    db: &Connection,
    run: &str,
    at: Revision,
) -> Result<HashMap<u32, FindingDisposition>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT d.finding, d.blocking, d.publication, d.reason FROM finding_dispositions d
         WHERE d.run_id=?1 AND d.removed=0 AND d.disposition_version=(
           SELECT max(h.disposition_version) FROM finding_dispositions h
           WHERE h.run_id=d.run_id AND h.finding=d.finding AND h.disposition_version<=?2)",
    )?;
    let mut found = statement.query(params![run, at.as_sqlite_integer()])?;
    let mut dispositions = HashMap::new();
    while let Some(row) = found.next()? {
        let id = finding_id(row.get(0)?)?;
        dispositions.insert(
            id.number(),
            FindingDisposition {
                blocking: row.get(1)?,
                publication: parsed_optional(row, 2)?,
                reason: row.get(3)?,
            },
        );
    }
    Ok(dispositions)
}

/// The discussions the run's follow-up monitor links to each finding, by finding number.
fn discussions(db: &Connection, lead: &LeadTarget) -> Result<HashMap<u32, Vec<String>>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT DISTINCT tf.finding_id, t.discussion_id FROM followup_monitors m
         JOIN followup_thread_findings tf ON tf.review_id=m.review_id AND tf.generation=m.generation
         JOIN followup_threads t ON t.review_id=tf.review_id AND t.generation=tf.generation
           AND t.original_note_id=tf.original_note_id
         WHERE m.review_id=?1 AND m.run_id=?2 AND t.discussion_id IS NOT NULL
         ORDER BY tf.finding_id, t.discussion_id",
    )?;
    let mut found = statement.query(params![lead.review_id().as_str(), lead.run_id().as_str()])?;
    let mut discussions: HashMap<u32, Vec<String>> = HashMap::new();
    while let Some(row) = found.next()? {
        let Ok(id) = text(row, 0)?.parse::<FindingId>() else {
            continue;
        };
        discussions
            .entry(id.number())
            .or_default()
            .push(row.get(1)?);
    }
    Ok(discussions)
}

/// The run's notes: fixed sections in their order, then extra notes in the order first saved.
/// A note's first sequence is its oldest change row's; the `+` keeps the lookup on the note's
/// own rows (`report_draft_change_section`) rather than a walk of the run's changes in order.
fn notes(db: &Connection, run: &str) -> Result<Vec<NoteRecord>, Error> {
    let sql = format!(
        "SELECT {NOTE_COLUMNS}, (SELECT min(+f.sequence) FROM report_draft_changes f
           WHERE f.run_id=n.run_id AND f.note_section=n.section AND f.note_title=n.title)
         FROM report_draft_sections n
         JOIN report_draft_changes c ON c.run_id=n.run_id AND c.sequence=n.sequence
         WHERE n.run_id=?1 AND c.body<>''"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut found = statement.query([run])?;
    let mut notes = Vec::new();
    while let Some(row) = found.next()? {
        let first: i64 = row.get(4)?;
        notes.push((first, record_rows::note(row, 0)?));
    }
    notes.sort_by_key(|(first, note)| (section_order(note.key.section()), *first));
    Ok(notes.into_iter().map(|(_, note)| note).collect())
}

/// Hashes the configured project, its Git host principal and its checkout, or `None` when the
/// project is not configured. A changed hash means the report's authority changed.
pub(crate) fn for_project(
    db: &Connection,
    mr: &MrIdentity,
) -> Result<Option<ReportAuthority>, Error> {
    let material: Option<String> = db.query_row(
        "SELECT json_array(p.origin, p.project_id, s.origin, s.identity_id, hex(r.checkout), hex(r.common_dir))
         FROM settings_projects p
         LEFT JOIN connections s ON s.kind='git_hosting'
         LEFT JOIN settings_repositories r USING(project_id)
         WHERE p.origin=?1 AND p.project_id=?2",
        params![mr.origin().as_str(), mr.project_id().as_str()],
        |row| row.get(0),
    ).optional()?;
    Ok(
        material
            .map(|value| ReportAuthority(ReportHash::from_sha256(Sha256::digest(value).into()))),
    )
}
