//! Settling: the runs with an open pass or unpublished records and their facts from stored
//! session state, `rules::settle`'s decision for each, which publishes an update or records
//! `unfinished_review` or `update_failed`, and the failures settling and refused calls record.

use std::fmt::Write as _;

use reviewq_protocol::api::reports::{FailureKind, NoteSection, PassState};
use reviewq_protocol::api::sessions::RecoveryState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::RunId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::tools::Tool;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::Connection;

use super::closing::{MAX_RECOMPOSES, new_version, uncommented, update_facts};
use super::compose::links::LinkProviders;
use super::delivery_failures::{self, Noted};
use super::passes::findings_saved;
use super::passes::{self, EFFECTIVE_STATE};
use super::rules::{SettleFacts, Settlement, settle as settlement};
use super::{
    CommitKind, FailureRecord, PassId, PublishCommit, PublishOutcome, Reports, capitalized,
    sections,
};
use crate::Error;
use crate::followups::hold_executing_batch;
use crate::notifications::publish;
use crate::queue;
use crate::rows::{listed, parse, text};
use crate::sessions::presence;

/// A session that is working, blocked or asking is not idle. Reads `active_sessions`,
/// the same evidence the stage classifier reads, which keeps the stored state of a session
/// whose agent reports presence until its companion is gone, so a gone companion's lead does
/// not count as working. Such a lead whose companion is neither live nor gone is not idle
/// either, whatever it last reported, so a restart or a sleep settles nothing until it reports
/// or counts as gone. A lead with no stored activity is unknown, such as an agent's thread
/// running in another process, and its run is neither settled nor updated. A lead not yet seen starting a
/// turn for the open pass is not idle either: it has not begun the work the pass waits for. A
/// lead's own record write makes a stored idle or failed state unknown, because the call
/// proves its turn is running. A child counts as idle unless it shows work, because a child's
/// last turn can stay unknown long after the child ended.
///
/// `candidates` leaves out a run whose unresolved failure of the kind settling would record
/// (unfinished review for its pass, failed update without one) was recorded at its current
/// draft sequence, so it is not reworked until a record write or closing call changes it.
const BUSY: &str = "(s.state IN ('working','blocked') OR s.questions_pending=1)";
const UPDATE_KEPT_CHANGING: &str = "ReviewQ could not publish an update because the findings kept changing while it was composed. They are kept, and ReviewQ tries again the next time the run settles.";
const UPDATE_REFUSED: &str = "ReviewQ could not publish an update because this run's workspace or settings changed. Every saved finding and section is kept, and ReviewQ tries again the next time the run settles.";

/// A run that may need settling, with the facts `settle` decides from and what a failure it
/// finds records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettleCandidate {
    pub run: RunId,
    /// The run's draft sequence when read. A failure found by settling is recorded at it.
    pub sequence: Revision,
    /// The pass `facts.pass` describes: the pass an `unfinished_review` names. `None` with no
    /// pass, when an `update_failed` names only the run.
    pub pass: Option<PassId>,
    /// Findings saved, for an `unfinished_review` reason.
    pub active_findings: u32,
    /// The sections of the notes saved when the open pass is a full review, so an
    /// `unfinished_review` reason can name the notes its closing call still needs. `None`
    /// for a selected-thread pass or no pass.
    pub full_review_notes: Option<Vec<NoteSection>>,
    pub facts: SettleFacts,
}

impl Reports<'_> {
    /// The runs with an open pass or unpublished records, with their settle facts from
    /// stored session state, in one indexed read. Leaves out a run whose unresolved failure of
    /// the kind settling would record (`unfinished_review` for its open pass, `update_failed`
    /// when it has none) was recorded at its current draft sequence, so it is not reworked
    /// until a record write or closing call changes it. A lead whose agent reports presence counts
    /// as idle only when its companion is gone, or live and not busy; while it is unknown the run waits.
    pub(crate) async fn runs_to_settle(self) -> Result<Vec<SettleCandidate>, Error> {
        self.core.store().read(|db| candidates(db)).await
    }

    /// Records a failure with one notification when first seen for its run, pass and kind.
    /// A repeat updates the reason and sequence in place and raises nothing. A failure for a
    /// pass that is already closed is stored resolved.
    pub(crate) async fn record_failure(self, failure: FailureRecord) -> Result<(), Error> {
        self.core
            .store()
            .write(move |tx| record_failure(tx, &failure))
            .await
    }
}

/// Settles every run that may need it from its stored state: publishes the update a run owes,
/// or records `unfinished_review` for an open pass its idle lead left, or does nothing. Runs at
/// startup and on the periodic tick. A run already handled costs one read and no write, so
/// calls may overlap. One run's error does not stop the others; the first is returned after
/// all were tried.
pub async fn settle_due(reports: &Reports<'_>) -> Result<(), Error> {
    let mut first = None;
    for candidate in reports.runs_to_settle().await? {
        if let Err(error) = settle_run(reports, candidate).await {
            first.get_or_insert(error);
        }
    }
    first.map_or(Ok(()), Err)
}

async fn settle_run(reports: &Reports<'_>, candidate: SettleCandidate) -> Result<(), Error> {
    match settlement(candidate.facts) {
        Settlement::Nothing => Ok(()),
        Settlement::Unfinished => {
            // A missing comment refuses every closing call, so the reason names how many lack
            // one. Settling records this once per draft sequence, so the extra read is rare; a
            // run whose snapshot cannot be read gives the reason without that count.
            let uncommented = reports
                .update_snapshot(candidate.run.clone())
                .await
                .map_or(0, |snapshot| uncommented(&snapshot.findings).len());
            reports
                .record_failure(FailureRecord {
                    reason: unfinished_reason(
                        candidate.active_findings,
                        candidate.full_review_notes,
                        uncommented,
                    ),
                    run: candidate.run,
                    pass: candidate.pass,
                    kind: FailureKind::UnfinishedReview,
                    sequence: candidate.sequence,
                    turn: None,
                })
                .await
        }
        Settlement::PublishUpdate => {
            publish_update(reports, candidate.run, candidate.sequence).await
        }
    }
}

/// Publishes the update a settled run owes. A snapshot that shows an open pass, no version or
/// nothing unpublished means another trigger or the lead got there first, and nothing is
/// written. An update that cannot publish records `update_failed`.
async fn publish_update(
    reports: &Reports<'_>,
    run: RunId,
    mut sequence: Revision,
) -> Result<(), Error> {
    for _ in 0..=MAX_RECOMPOSES {
        let snapshot = match reports.update_snapshot(run.clone()).await {
            Ok(snapshot) => snapshot,
            Err(Error::Conflict) => {
                return update_failed(reports, run, sequence, UPDATE_REFUSED.to_owned()).await;
            }
            Err(error) => return Err(error),
        };
        sequence = snapshot.guard.sequence;
        if snapshot.pass.is_some()
            || snapshot
                .parent
                .as_ref()
                .is_none_or(|parent| parent.sequence == sequence)
        {
            return Ok(());
        }
        let facts = update_facts(&snapshot, None, None)?;
        let version = match new_version(&snapshot, facts, &LinkProviders::of(reports.core)?)? {
            Ok(version) => version,
            Err(too_large) => {
                return update_failed(reports, run, sequence, too_large.to_string()).await;
            }
        };
        let commit = PublishCommit {
            guard: snapshot.guard,
            kind: CommitKind::Update(Box::new(version)),
        };
        match reports.commit_publish(commit).await {
            Ok(PublishOutcome::Published(receipt)) => {
                // The version is readable without its index, so a failure here is ignored.
                let _ = reports.index_version(run, receipt).await;
                return Ok(());
            }
            Ok(PublishOutcome::Stale) => {}
            Ok(PublishOutcome::Unchanged | PublishOutcome::Invalid(_)) => {
                return Err(Error::Internal);
            }
            Err(Error::Conflict) => {
                return update_failed(reports, run, sequence, UPDATE_REFUSED.to_owned()).await;
            }
            Err(error) => return Err(error),
        }
    }
    update_failed(reports, run, sequence, UPDATE_KEPT_CHANGING.to_owned()).await
}

async fn update_failed(
    reports: &Reports<'_>,
    run: RunId,
    sequence: Revision,
    reason: String,
) -> Result<(), Error> {
    reports
        .record_failure(FailureRecord {
            run,
            pass: None,
            kind: FailureKind::UpdateFailed,
            reason,
            sequence,
            turn: None,
        })
        .await
}

/// Why the open pass is unfinished. A refused closing call leaves the pass open too, so the
/// reason says no closing call was accepted, and names the usual causes of such a refusal: the
/// required notes a full review still lacks and the `uncommented` findings still open with no
/// proposed comment.
fn unfinished_reason(
    findings: u32,
    full_review_notes: Option<Vec<NoteSection>>,
    uncommented: usize,
) -> String {
    let mut reason = format!(
        "The lead's last turn ended without closing the review: no {} or {} call in that turn was accepted. {}.",
        Tool::SubmitReview.as_str(),
        Tool::WaitForUser.as_str(),
        capitalized(&findings_saved(findings))
    );
    let notes = full_review_notes.and_then(|notes| sections::named(&sections::missing(notes)));
    let comments = match uncommented {
        0 => None,
        1 => Some("a proposed comment on 1 finding still open".to_owned()),
        count => Some(format!("proposed comments on {count} findings still open")),
    };
    let owed: Vec<_> = notes.into_iter().chain(comments).collect();
    if !owed.is_empty() {
        let _ = write!(
            reason,
            " The review still needs {} before it can publish.",
            owed.join(" and ")
        );
    }
    reason.push_str(" What is saved stays unpublished until the lead submits the review.");
    reason
}

fn candidates(db: &Connection) -> Result<Vec<SettleCandidate>, Error> {
    let sql = format!(
        "WITH candidates(run_id) AS (
           SELECT run_id FROM report_drafts WHERE sequence>published_sequence
           UNION SELECT run_id FROM review_passes WHERE state<>'closed')
         SELECT x.run_id, coalesce(l.sequence, 0), p.pass_id, {EFFECTIVE_STATE},
           (SELECT count(*) FROM report_draft_findings f WHERE f.run_id=x.run_id AND f.state='active'),
           (p.pass_id IS NULL OR p.lead_started_at_ms IS NOT NULL)
             AND EXISTS(SELECT 1 FROM sessions s WHERE s.session_key=r.lead_session_key
               AND s.state IS NOT NULL)
             AND NOT EXISTS(SELECT 1 FROM active_sessions s WHERE s.run_id=x.run_id
               AND s.parent_session_key IS NULL AND {BUSY})
             AND NOT EXISTS(SELECT 1 FROM session_presence c WHERE c.session_key=r.lead_session_key
               AND {unknown}),
           NOT EXISTS(SELECT 1 FROM active_sessions s WHERE s.run_id=x.run_id
             AND s.parent_session_key IS NOT NULL AND {BUSY}),
           EXISTS(SELECT 1 FROM recovery_episodes e WHERE e.run_id=x.run_id AND e.state IN ({recovering})),
           EXISTS(SELECT 1 FROM report_heads h WHERE h.run_id=x.run_id),
           coalesce(l.sequence>l.published_sequence, 0),
           CASE WHEN p.kind='full_review' THEN coalesce((SELECT group_concat(DISTINCT n.section)
             FROM report_draft_sections n
             JOIN report_draft_changes c ON c.run_id=n.run_id AND c.sequence=n.sequence
             WHERE n.run_id=x.run_id AND c.body<>''), '') END
         FROM candidates x JOIN runs r ON r.run_id=x.run_id
         JOIN reviews v ON v.review_id=r.review_id AND v.state='open'
         LEFT JOIN report_drafts l ON l.run_id=x.run_id
         LEFT JOIN review_passes p ON p.run_id=x.run_id AND p.state<>'closed'
         WHERE NOT EXISTS(SELECT 1 FROM report_delivery_failures d WHERE d.run_id=x.run_id
             AND coalesce(d.pass_id, 0)=coalesce(p.pass_id, 0)
             AND d.kind=CASE WHEN p.pass_id IS NULL THEN 'update_failed' ELSE 'unfinished_review' END
             AND d.state='unresolved' AND d.draft_sequence=coalesce(l.sequence, 0))
         ORDER BY x.run_id",
        unknown = presence::unknown("c.seen_at_ms"),
        recovering = listed(RecoveryState::BUSY),
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query([])?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let pass: Option<i64> = row.get(2)?;
        let state: Option<String> = row.get(3)?;
        candidates.push(SettleCandidate {
            run: parse(text(row, 0)?)?,
            sequence: Revision::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?,
            pass: pass
                .map(PassId::try_from)
                .transpose()
                .map_err(|_| Error::Internal)?,
            active_findings: u32::try_from(row.get::<_, i64>(4)?).map_err(|_| Error::Internal)?,
            full_review_notes: row
                .get::<_, Option<String>>(10)?
                .map(|sections| {
                    sections
                        .split(',')
                        .filter(|section| !section.is_empty())
                        .map(parse)
                        .collect::<Result<Vec<_>, _>>()
                })
                .transpose()?,
            facts: SettleFacts {
                lead_idle: row.get(5)?,
                children_idle: row.get(6)?,
                recovery_pending: row.get(7)?,
                pass: state
                    .map(|state| state.parse::<PassState>().map_err(|_| Error::Internal))
                    .transpose()?,
                has_version: row.get(8)?,
                unpublished: row.get(9)?,
            },
        });
    }
    Ok(candidates)
}

/// Records a failure once per run, pass and kind. An unfinished selected-thread pass holds
/// its batch for input, so a successor batch can take over its records once its slot goes.
fn record_failure(tx: &mut WriteTransaction<'_>, failure: &FailureRecord) -> Result<(), Error> {
    let lead = crate::sessions::lead_for_run(tx, &failure.run)?.ok_or(Error::NotFound)?;
    let time = unix_millis().ok_or(Error::Internal)?;
    let noted = delivery_failures::note(tx, &lead, failure, time)?;
    if failure.kind == FailureKind::UnfinishedReview
        && let Some(row) = passes::current(tx, failure.run.as_str())?
        && Some(row.id) == failure.pass
        && let Some(batch) = &row.batch
    {
        hold_executing_batch(tx, batch)?;
    }
    if let Noted::First(notification) = noted {
        publish(tx, notification.as_slice())?;
    }
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Review(Some(lead.review_id().clone())),
            ResourceKey::Run(Some(lead.run_id().clone())),
            ResourceKey::Report(Some(lead.run_id().clone())),
        ],
    )?;
    Ok(())
}
