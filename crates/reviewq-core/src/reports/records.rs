//! The record writes behind `save_finding`, `set_finding_outcome` and `save_section`: one
//! immediate transaction that replays a known call, applies the duplicate rules, the expected
//! revision and the per-run limits, then writes the record, its change row, the run's draft
//! sequence, a pass when one opens, the lead's activity when its own call makes a stored idle
//! state stale, and the call's result. A refusal is worded as the field error the agent
//! corrects in its turn. Text of only whitespace counts as empty wherever empty text removes
//! something.

use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_protocol::ids::{AgentSessionId, FindingId, RunId, SessionKey};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_protocol::tools::reviewing::results::{FindingReceipt, NoteReceipt};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension};

use super::rules::record_opens_pass;
use super::tool_calls::{self, NEW_FINDING, finding_target, note_target};
use super::{
    FindingAssessment, FindingFields, FindingPatch, FindingRecord, MAX_ACTIVE_FINDINGS,
    MAX_EXTRA_NOTES, NoteKey, NoteWrite, RecordField, Reports, capitalized, findings, refusals,
    sections,
};
use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::queue;
use crate::sqlite::report_drafts::passes;

/// The session a host hook names: the stop gate and the read-back after compaction. A hook
/// always speaks for the session's own agent, never for a subagent, so only a run's lead
/// session gets a block or a read-back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HookSession {
    /// Claude's hook: the ReviewQ session key of the linked conversation.
    Claude(SessionKey),
    /// Codex's hook: the thread it ran for.
    Codex(AgentSessionId),
}

/// Who last changed a record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Author {
    Lead,
    /// A child, by the Claude subagent's ID or the Codex child's thread ID.
    Subagent(String),
}

impl Author {
    /// The author of a change `caller` made.
    pub fn of(caller: &ToolCaller) -> Self {
        caller.child.as_ref().map_or(Self::Lead, |child| {
            Self::Subagent(child.as_str().to_owned())
        })
    }
}

/// One record write: `save_finding`, `set_finding_outcome` or `save_section`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecordWrite {
    /// A new finding. The store assigns the next unused ID, or returns an equal active
    /// finding under the duplicate rules.
    CreateFinding(Box<FindingFields>),
    /// Changes the fields `patch` gives. Changing a retired finding reopens it.
    ChangeFinding {
        id: FindingId,
        expected_revision: RecordRevision,
        patch: Box<FindingPatch>,
    },
    SetFindingOutcome(FindingAssessment),
    WriteNote(NoteWrite),
}

impl RecordWrite {
    /// The tool that makes this write.
    pub fn tool(&self) -> Tool {
        match self {
            Self::CreateFinding(_) | Self::ChangeFinding { .. } => Tool::SaveFinding,
            Self::SetFindingOutcome(_) => Tool::SetFindingOutcome,
            Self::WriteNote(_) => Tool::SaveSection,
        }
    }
}

/// The result of an accepted, equal or replayed record write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecordReceipt {
    Finding {
        id: FindingId,
        revision: RecordRevision,
        /// Records of the run with a change no published version shows yet.
        unpublished: u32,
    },
    Note {
        key: NoteKey,
        revision: RecordRevision,
        /// Records of the run with a change no published version shows yet.
        unpublished: u32,
    },
}

/// An accepted, equal or replayed record write, with the run it landed on so the caller can
/// settle that run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Recorded {
    pub run: RunId,
    pub receipt: RecordReceipt,
}

/// A record write the store refused. Nothing was written. The app words each as a field
/// error the agent corrects in its turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WriteRefusal {
    /// `id` names no finding of this run.
    UnknownFinding,
    /// The expected revision is not current. `changed` names the fields that differ between
    /// the expected and the current revision.
    StaleRevision {
        current: RecordRevision,
        changed: Vec<RecordField>,
    },
    /// The note exists, so the write must give its expected revision.
    RevisionRequired { current: RecordRevision },
    /// An empty body names a note that does not exist.
    UnknownNote,
    /// A new finding matches active finding `id`: equal titles and equal first locations, or
    /// equal titles and no locations on either. Its other content differs, so the caller
    /// changes `id` instead.
    DuplicateFinding { id: FindingId },
    /// The run would hold more than `MAX_ACTIVE_FINDINGS` active findings.
    TooManyFindings,
    /// The run would hold more than `MAX_EXTRA_NOTES` extra notes.
    TooManyExtraNotes,
    /// The finding would name a note for its proposed comment to reply to without having a
    /// proposed comment.
    ReplyWithoutComment,
}

/// The record a write names, for wording a refusal.
pub(super) enum Subject {
    NewFinding,
    Finding(FindingId),
    Note(NoteKey),
}

impl Subject {
    /// How a message names the record: `F-03`, `this finding`, `the summary section` or
    /// `the extra section "Rollout"`.
    pub(super) fn name(&self) -> String {
        match self {
            Self::NewFinding => "this finding".to_owned(),
            Self::Finding(id) => id.to_string(),
            Self::Note(key) => key.spoken_name(),
        }
    }
}

/// A write that passed every rule: the record to store, or the stored one when the write
/// equals it.
pub(crate) enum Planned {
    Finding {
        record: Box<FindingRecord>,
        /// The outcome is new with this write, so its sequence is this change's.
        assessed: bool,
        changed: bool,
    },
    Note {
        key: NoteKey,
        revision: RecordRevision,
        body: String,
        changed: bool,
    },
}

impl Reports<'_> {
    /// Makes one record write in one immediate transaction; `write` says what it checks and
    /// stores.
    pub(crate) async fn write_record(
        self,
        provider: HostProvider,
        caller: CallerLookup,
        request: RecordWrite,
    ) -> Result<Result<Recorded, WriteRefusal>, Error> {
        self.core
            .store()
            .write(move |tx| write(tx, provider, &caller, request))
            .await
    }
}

/// Makes one record write and words its refusal as the one field error of the call. A caller
/// tied to no review is refused inside the write.
pub(super) async fn write_record(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    subject: Subject,
    request: RecordWrite,
) -> Result<Recorded, Error> {
    let sent = sent_revision(&request);
    reports
        .write_record(provider, caller, request)
        .await?
        .map_err(|refusal| Error::InvalidFields(vec![refusal_error(&refusal, &subject, sent)]))
}

/// Applies one record write. A known call returns its stored result, or
/// `IdempotencyConflict` when that call made another write. Checks the duplicate rules,
/// the expected revision and the per-run limits, and returns a broken rule as a
/// `WriteRefusal` with nothing written. Otherwise writes the record, appends its full
/// state to the change history, advances the run's draft sequence, opens a full-review
/// pass when `record_opens_pass` says so and stores the result for replay. A call from the
/// lead itself proves its turn is running, so a stored idle or failed state of the lead
/// becomes unknown until the host reports it again. Never reads or changes a user's
/// disposition.
fn write(
    tx: &mut WriteTransaction<'_>,
    provider: HostProvider,
    lookup: &CallerLookup,
    request: RecordWrite,
) -> Result<Result<Recorded, WriteRefusal>, Error> {
    let db = &**tx;
    let tool = request.tool();
    let caller = refusals::caller(db, provider, lookup, tool)?;
    let run = caller.lead.run_id().clone();
    let target = match &request {
        RecordWrite::CreateFinding(_) => NEW_FINDING.to_owned(),
        RecordWrite::ChangeFinding { id, .. } => finding_target(*id),
        RecordWrite::SetFindingOutcome(assessment) => finding_target(assessment.id),
        RecordWrite::WriteNote(note) => note_target(&note.key),
    };
    if let Some((stored, _)) = tool_calls::replay(db, &caller, tool, &target)? {
        let receipt = tool_calls::receipt_from(&stored)?;
        return Ok(Ok(Recorded { run, receipt }));
    }
    let planned = match request {
        RecordWrite::CreateFinding(fields) => findings::create(db, &caller, *fields)?,
        RecordWrite::ChangeFinding {
            id,
            expected_revision,
            patch,
        } => findings::change(db, run.as_str(), id, expected_revision, *patch)?,
        RecordWrite::SetFindingOutcome(assessment) => {
            findings::assess(db, run.as_str(), assessment)?
        }
        RecordWrite::WriteNote(note) => sections::write_note(db, run.as_str(), note)?,
    };
    let planned = match planned {
        Ok(planned) => planned,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let time = unix_millis().ok_or(Error::Internal)?;
    let mut activity_changed = false;
    if caller.role() == CallerRole::Lead {
        passes::lead_seen(db, run.as_str(), caller.turn.as_ref(), time)?;
        activity_changed = passes::lead_calling(db, run.as_str())?;
    }
    let changed = match &planned {
        Planned::Finding { changed, .. } | Planned::Note { changed, .. } => *changed,
    };
    let sequence = if changed {
        let sequence = record_change(db, run.as_str())?;
        match &planned {
            Planned::Finding {
                record, assessed, ..
            } => findings::record_finding(db, &caller, sequence, record, *assessed)?,
            Planned::Note {
                key,
                revision,
                body,
                ..
            } => sections::put_note(db, &caller, sequence, key, *revision, body)?,
        }
        open_pass(db, &caller, sequence, time)?;
        sequence
    } else {
        sequence(db, run.as_str())?
    };
    let unpublished = unpublished(db, run.as_str())?;
    let receipt = match planned {
        Planned::Finding { record, .. } => RecordReceipt::Finding {
            id: record.id,
            revision: record.revision,
            unpublished,
        },
        Planned::Note { key, revision, .. } => RecordReceipt::Note {
            key,
            revision,
            unpublished,
        },
    };
    let result = tool_calls::receipt_json(&receipt);
    tool_calls::store(db, &caller, tool, &target, sequence, &result)?;
    if activity_changed {
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[ResourceKey::Queue, ResourceKey::Run(Some(run.clone()))],
        )?;
    }
    Ok(Ok(Recorded { run, receipt }))
}

/// Advances the run's draft sequence and returns the new value.
fn record_change(db: &Connection, run: &str) -> Result<Revision, Error> {
    let value: i64 = db
        .prepare_cached(
            "INSERT INTO report_drafts(run_id, sequence) VALUES(?1, 1)
             ON CONFLICT(run_id) DO UPDATE SET sequence=sequence+1 RETURNING sequence",
        )?
        .query_row([run], |row| row.get(0))?;
    Revision::try_from(value).map_err(|_| Error::Internal)
}

/// The change row's call identity: provider, native session, turn, call and author.
pub(crate) fn author(caller: &ToolCaller) -> Option<String> {
    match Author::of(caller) {
        Author::Lead => None,
        Author::Subagent(agent) => Some(agent),
    }
}

/// Opens a full-review pass for a record saved on a run with no version and no open pass.
fn open_pass(
    db: &Connection,
    caller: &ToolCaller,
    sequence: Revision,
    time: i64,
) -> Result<(), Error> {
    let run = caller.lead.run_id().as_str();
    let has_version: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM report_heads WHERE run_id=?1)")?
        .query_row([run], |row| row.get(0))?;
    let pass_open = passes::current_id(db, run)?.is_some();
    if record_opens_pass(has_version, pass_open) {
        let before = sequence.get().saturating_sub(1);
        passes::open_for_record(db, run, before, time)?;
    }
    Ok(())
}

/// The revision a write names as the one its caller last read.
fn sent_revision(write: &RecordWrite) -> Option<RecordRevision> {
    match write {
        RecordWrite::CreateFinding(_) => None,
        RecordWrite::ChangeFinding {
            expected_revision, ..
        } => Some(*expected_revision),
        RecordWrite::SetFindingOutcome(assessment) => Some(assessment.expected_revision),
        RecordWrite::WriteNote(note) => note.expected_revision,
    }
}

/// Whether authored text is empty or only whitespace, which means no text.
pub(super) fn blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// `Ok` when no field broke a rule, otherwise every error at once.
pub(super) fn checked(errors: Vec<FieldError>) -> Result<(), Error> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidFields(errors))
    }
}

/// A store refusal as the field error the agent can act on in the same turn. `sent` is the
/// revision the write named, which a stale-revision refusal compares with the current one.
fn refusal_error(
    refusal: &WriteRefusal,
    subject: &Subject,
    sent: Option<RecordRevision>,
) -> FieldError {
    let name = subject.name();
    let read = Tool::ReadDraft.as_str();
    match refusal {
        WriteRefusal::UnknownFinding => FieldError::new(
            "/id",
            format!(
                "{} is not a finding of this review. Call {read} to see the saved IDs.",
                capitalized(&name),
            ),
        ),
        WriteRefusal::StaleRevision { current, changed } => FieldError::new(
            "/expectedRevision",
            match sent {
                Some(sent) if sent > *current => format!(
                    "{} is at revision {current}, and revision {sent}, which you sent, does not exist yet: send the revision that {read} or a tool result showed you. Read it again with {read}, then send your change with expectedRevision {current}.",
                    capitalized(&name),
                ),
                _ => format!(
                    "{} is at revision {current} now, and {} since the revision you sent. Read it again with {read}, then send your change with expectedRevision {current}.",
                    capitalized(&name),
                    changed_fields(changed),
                ),
            },
        ),
        WriteRefusal::RevisionRequired { current } => FieldError::new(
            "/expectedRevision",
            format!(
                "{} is already saved at revision {current}. Read it with {read}, then send expectedRevision {current} to replace it.",
                capitalized(&name),
            ),
        ),
        WriteRefusal::UnknownNote => FieldError::new(
            "/body",
            format!(
                "{} is not saved, so there is nothing to remove. Send a body to save it.",
                capitalized(&name),
            ),
        ),
        WriteRefusal::DuplicateFinding { id } => FieldError::new(
            "/title",
            format!(
                "{id} is already saved with this title at the same place. Change {id} instead: send its id and the expectedRevision that {read} shows."
            ),
        ),
        WriteRefusal::TooManyFindings => FieldError::new(
            "",
            format!(
                "This review already holds {MAX_ACTIVE_FINDINGS} active findings. Fold this into a related finding, or retire findings that no longer apply with {}.",
                Tool::SetFindingOutcome.as_str()
            ),
        ),
        WriteRefusal::ReplyWithoutComment => FieldError::new(
            "/replyToNote",
            format!(
                "{} has no proposed comment to send as this reply, so give proposedComment with text other than whitespace in the same call, or leave out replyToNote.",
                capitalized(&name),
            ),
        ),
        WriteRefusal::TooManyExtraNotes => FieldError::new(
            "/title",
            format!(
                "This review already holds {MAX_EXTRA_NOTES} extra sections. Add this text to one of them or to another section."
            ),
        ),
    }
}

/// `"title and issue have changed"`, or `"it has changed"` when the store names no field.
fn changed_fields(changed: &[RecordField]) -> String {
    let names: Vec<String> = changed.iter().map(ToString::to_string).collect();
    match names.as_slice() {
        [] => "it has changed".to_owned(),
        [one] => format!("{one} has changed"),
        [first @ .., last] => format!("{} and {last} have changed", first.join(", ")),
    }
}

/// The run's draft sequence: 0 before its first accepted change.
pub(crate) fn sequence(db: &Connection, run: &str) -> Result<Revision, Error> {
    let value: Option<i64> = db
        .prepare_cached("SELECT sequence FROM report_drafts WHERE run_id=?1")?
        .query_row([run], |row| row.get(0))
        .optional()?;
    Revision::try_from(value.unwrap_or(0)).map_err(|_| Error::Internal)
}

/// The one count `sql` selects for `run`.
pub(crate) fn count(db: &Connection, sql: &str, run: &str) -> Result<u32, Error> {
    let value: i64 = db.prepare_cached(sql)?.query_row([run], |row| row.get(0))?;
    u32::try_from(value).map_err(|_| Error::Internal)
}

/// Records of the run with a change no published version shows yet.
pub(crate) fn unpublished(db: &Connection, run: &str) -> Result<u32, Error> {
    count(
        db,
        "SELECT (SELECT count(*) FROM report_draft_findings f WHERE f.run_id=l.run_id AND f.sequence>l.published_sequence)
              + (SELECT count(*) FROM report_draft_sections n WHERE n.run_id=l.run_id AND n.sequence>l.published_sequence)
         FROM (SELECT ?1 AS run_id) x LEFT JOIN report_drafts l USING(run_id)",
        run,
    )
}

/// The run's active findings.
pub(crate) fn active_findings(db: &Connection, run: &str) -> Result<u32, Error> {
    count(
        db,
        "SELECT count(*) FROM report_draft_findings WHERE run_id=?1 AND state='active'",
        run,
    )
}

/// `lead`, or the subagent's ID, as the tools name a record's author.
pub(super) fn author_name(author: Author) -> String {
    match author {
        Author::Lead => "lead".to_owned(),
        Author::Subagent(agent) => agent,
    }
}

/// A finding write's receipt as the tool returns it.
pub(super) fn finding_receipt(receipt: RecordReceipt) -> Result<FindingReceipt, Error> {
    match receipt {
        RecordReceipt::Finding {
            id,
            revision,
            unpublished,
        } => Ok(FindingReceipt {
            id,
            revision: revision.get(),
            unpublished: u64::from(unpublished),
        }),
        RecordReceipt::Note { .. } => Err(Error::Internal),
    }
}

/// A section write's receipt as the tool returns it.
pub(super) fn note_receipt(receipt: RecordReceipt) -> Result<NoteReceipt, Error> {
    match receipt {
        RecordReceipt::Note {
            key,
            revision,
            unpublished,
        } => Ok(NoteReceipt {
            section: key.section(),
            title: key.title().map(str::to_owned),
            revision: revision.get(),
            unpublished: u64::from(unpublished),
        }),
        RecordReceipt::Finding { .. } => Err(Error::Internal),
    }
}

/// A field the protocol's validator requires in this input. The two never disagree, so a
/// missing one is `InvalidRequest`.
pub(super) fn given<T>(value: Option<T>) -> Result<T, Error> {
    value.ok_or(Error::InvalidRequest)
}

/// Optional Markdown: empty text is no text.
pub(super) fn written(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// A revision a tool input names.
pub(super) fn input_revision(value: u64) -> Result<RecordRevision, Error> {
    RecordRevision::try_from(value).map_err(|_| Error::InvalidRequest)
}
