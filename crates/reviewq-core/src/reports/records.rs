//! The four record tools: `save_finding`, `set_finding_outcome`, `save_section` and `read_draft`.
//! Each checks its Markdown fields with `markdown::check_field`, returns every field error
//! together, then makes one `Reports` call and words a `WriteRefusal`, or a caller the
//! store cannot bind, as a field error. The protocol checked field shapes, sizes and titles;
//! the transport caps the error list. Text of only whitespace counts as empty wherever empty
//! text removes something.

use reviewq_protocol::ids::FindingId;
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;

use reviewq_protocol::api::reports::{NoteSection, Severity};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, ReceiptId, RunId, SessionKey};

use super::{
    FindingAssessment, FindingFields, FindingPatch, FindingRecord, MAX_ACTIVE_FINDINGS,
    MAX_EXTRA_NOTES, NoteKey, NoteRecord, NoteWrite, OpenPass, RecordField, Reports, capitalized,
};
use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};

/// Budget of one `read_draft` page: the sum of the UTF-8 bytes of the text fields of the
/// records on it. A page holds whole records within the budget, and always at least one: a
/// record whose fields are all at their limits can exceed the budget alone, and then fills a
/// page by itself.
pub const MAX_DRAFT_PAGE_BYTES: usize = 64 * 1024;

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

/// `read_draft`: one page of the run's draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftRead {
    pub selection: DraftSelection,
    /// The `next` cursor of the previous page, sent with the same selection.
    pub after: Option<DraftCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftSelection {
    /// One line per active finding in ID order, then one per note.
    Short,
    /// These findings in full, in ID order. The protocol allows at most 10.
    Findings(Vec<FindingId>),
    /// These sections' notes in full. `Extra` returns every extra note in the order first
    /// saved.
    Notes(Vec<NoteSection>),
}

/// Where the next page starts, bound to the run and the selection it was issued for: the
/// index of its first entry in the selection's order. It continues only a read of the same run
/// and selection, while the run's draft sequence stays at `sequence`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftCursor {
    pub run: RunId,
    pub selection: DraftSelection,
    pub sequence: Revision,
    pub position: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DraftPage {
    /// The run's current version.
    pub receipt: Option<ReceiptId>,
    pub pass: Option<OpenPass>,
    pub entries: DraftEntries,
    pub next: Option<DraftCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DraftEntries {
    Short {
        findings: Vec<FindingLine>,
        notes: Vec<NoteLine>,
    },
    Full {
        findings: Vec<FindingRecord>,
        notes: Vec<NoteRecord>,
    },
}

/// One active finding in a short list or the read-back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingLine {
    pub id: FindingId,
    pub revision: RecordRevision,
    pub severity: Severity,
    /// The lead's blocking value.
    pub blocking: bool,
    pub title: String,
    pub author: Author,
}

/// One note in a short list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteLine {
    pub key: NoteKey,
    pub revision: RecordRevision,
    /// The body's length in Unicode scalar values.
    pub characters: u32,
}

/// Reads one page of the run's draft for the calling lead or child of `provider`. A read is
/// not replayed, so only the caller's lead and role are used.
///
/// Fails with `InvalidFields` for a requested ID that names no finding of the run or a cursor
/// issued for another read, with a field error at `/cursor` when the draft changed since the
/// cursor was issued, and with a root field error for a caller tied to no review. Other
/// store errors pass through.
pub async fn read_draft(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    read: DraftRead,
) -> Result<DraftPage, Error> {
    match reports.draft_page(provider, caller, read).await {
        Err(Error::CursorExpired) => Err(Error::InvalidFields(vec![FieldError::new(
            "/cursor",
            "A finding or section was saved or changed after this cursor was issued. Read again without cursor to start from the first page.",
        )])),
        page => page,
    }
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
            Self::Note(key) => match key.title() {
                Some(title) => format!("the extra section \"{title}\""),
                None => format!("the {} section", key.section()),
            },
        }
    }
}

/// Makes the store call and words its refusal as the one field error of the call. A caller
/// tied to no review is refused inside the write.
pub(super) async fn write_record(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    subject: Subject,
    write: RecordWrite,
) -> Result<Recorded, Error> {
    let sent = sent_revision(&write);
    reports
        .write_record(provider, caller, write)
        .await?
        .map_err(|refusal| Error::InvalidFields(vec![refusal_error(&refusal, &subject, sent)]))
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
