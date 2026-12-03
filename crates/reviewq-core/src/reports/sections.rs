//! `save_section` and the notes it writes: which note a write names, the extra-section limit,
//! and the five sections every first version and full review holds, listed once for
//! `submit_review`, `save_section`, what an open full-review pass owes and the reason an
//! unfinished review gives. A note is the stored text of one section.

use reviewq_protocol::api::reports::NoteSection;
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_protocol::tools::reviewing::SaveSection;
use reviewq_protocol::tools::reviewing::results::NoteReceipt;
use rusqlite::{Connection, OptionalExtension, params};

use super::compose::layout::{FixedSection, repeated_fixed_section};
use super::field_checks::MarkdownField;
use super::findings::field_error;
use super::record_rows::{self, NOTE_COLUMNS, note_title};
use super::records::{
    Planned, Subject, author, blank, checked, count, given, input_revision, note_receipt,
    write_record,
};
use super::{RecordField, RecordWrite, Reports, WriteRefusal, capitalized};
use crate::Error;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::sessions::identity::HostProvider;

/// `extra` notes one run may hold. The store refuses a write that would exceed it.
pub const MAX_EXTRA_NOTES: u32 = 12;

/// The notes a first version or a full review needs before it publishes, in report order.
/// Once saved, none of them can be removed, so every later version of the run holds them too.
pub(super) const REQUIRED_NOTES: [NoteSection; 5] = [
    NoteSection::Summary,
    NoteSection::Rationale,
    NoteSection::Flow,
    NoteSection::Changes,
    NoteSection::Verification,
];

/// Which note a write or read names: a fixed section, or an `extra` note by its title.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteKey {
    section: NoteSection,
    title: Option<String>,
}

impl NoteKey {
    /// The note of a fixed section. `None` for `Extra`, which needs a title.
    pub fn fixed(section: NoteSection) -> Option<Self> {
        (section != NoteSection::Extra).then_some(Self {
            section,
            title: None,
        })
    }

    /// The `extra` note with this title.
    pub fn extra(title: String) -> Self {
        Self {
            section: NoteSection::Extra,
            title: Some(title),
        }
    }

    pub fn section(&self) -> NoteSection {
        self.section
    }

    /// The title of an `extra` note; `None` for a fixed section.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// How a message names the section: `the summary section` or
    /// `the extra section "Rollout"`.
    pub fn spoken_name(&self) -> String {
        match &self.title {
            Some(title) => format!("the extra section \"{title}\""),
            None => format!("the {} section", self.section),
        }
    }
}

/// A note at its current revision. The body of the `title` note is the report's title.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteRecord {
    pub key: NoteKey,
    pub revision: RecordRevision,
    pub body: String,
}

/// `save_section`: replaces one note. An empty body removes it. A removed note keeps its
/// revision count, so saving it again continues from there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteWrite {
    pub key: NoteKey,
    pub body: String,
    /// The revision the caller last read. Required while the note exists.
    pub expected_revision: Option<RecordRevision>,
}

/// Whether `section` is one of the required notes.
pub(super) fn is_required(section: NoteSection) -> bool {
    REQUIRED_NOTES.contains(&section)
}

/// The required notes missing from `saved`, in report order.
pub(super) fn missing(saved: impl IntoIterator<Item = NoteSection>) -> Vec<NoteSection> {
    let saved: Vec<_> = saved.into_iter().collect();
    REQUIRED_NOTES
        .into_iter()
        .filter(|section| !saved.contains(section))
        .collect()
}

/// `the flow section` or `the summary, flow and changes sections`, for a sentence; `None` when
/// `missing` is empty.
pub(super) fn named(missing: &[NoteSection]) -> Option<String> {
    let (last, rest) = missing.split_last()?;
    Some(match rest {
        [] => format!("the {last} section"),
        _ => {
            let rest: Vec<String> = rest.iter().map(ToString::to_string).collect();
            format!("the {} and {last} sections", rest.join(", "))
        }
    })
}

/// Replaces one note, or removes it with a body that is empty or only whitespace. A removal
/// is not checked for Markdown.
///
/// Fails with `InvalidFields` when the body breaks a Markdown rule for its section, an
/// `extra` note's title repeats a fixed section's heading, or the call removes a required
/// note, which every version must hold, with nothing written; or with one
/// field error for a store refusal: a missing or stale expected revision, removing a note that
/// is not saved, a run already at `MAX_EXTRA_NOTES`, or a caller the store cannot bind.
/// Other store errors pass through.
pub async fn save_section(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    input: SaveSection,
) -> Result<NoteReceipt, Error> {
    let key = match input.section {
        NoteSection::Extra => NoteKey::extra(given(input.title)?),
        section => NoteKey::fixed(section).ok_or(Error::InvalidRequest)?,
    };
    let mut note = NoteWrite {
        key,
        body: input.body,
        expected_revision: input.expected_revision.map(input_revision).transpose()?,
    };
    if blank(&note.body) {
        note.body.clear();
    }
    let mut errors = Vec::new();
    if let Some(section) = note.key.title().and_then(repeated_fixed_section) {
        // Every fixed section but Findings shows a note of its own; Findings holds the cards.
        let message = if section == FixedSection::Findings {
            format!(
                "Findings is the report's own section for saved findings. Save each finding with {}, or give the extra section another title.",
                Tool::SaveFinding.as_str()
            )
        } else {
            "This title repeats a heading the report already has. Give the extra section a title of its own, or put the text in the section of that name.".to_owned()
        };
        errors.push(FieldError::new("/title", message));
    }
    let subject = Subject::Note(note.key.clone());
    if note.body.is_empty() && is_required(note.key.section()) {
        errors.push(FieldError::new(
            "/body",
            format!(
                "{} is required in every version of the report, so it cannot be removed. Send its new text to replace it.",
                capitalized(&subject.name()),
            ),
        ));
    }
    if !note.body.is_empty()
        && let Some(field) = MarkdownField::for_note(note.key.section())
    {
        errors.extend(field_error("/body", field, &note.body));
    }
    checked(errors)?;
    let write = RecordWrite::WriteNote(note);
    note_receipt(
        write_record(reports, provider, caller, subject, write)
            .await?
            .receipt,
    )
}

pub(crate) fn write_note(
    db: &Connection,
    run: &str,
    note: NoteWrite,
) -> Result<Result<Planned, WriteRefusal>, Error> {
    let NoteWrite {
        key,
        body,
        expected_revision,
    } = note;
    let section = key.section().to_string();
    let title = note_title(&key);
    let sql = format!(
        "SELECT c.body<>'', {NOTE_COLUMNS} FROM report_draft_sections n
         JOIN report_draft_changes c ON c.run_id=n.run_id AND c.sequence=n.sequence
         WHERE n.run_id=?1 AND n.section=?2 AND n.title=?3"
    );
    let stored = {
        let mut statement = db.prepare_cached(&sql)?;
        let mut found = statement.query(params![run, section, title])?;
        match found.next()? {
            Some(row) => Some((row.get::<_, bool>(0)?, record_rows::note(row, 1)?)),
            None => None,
        }
    };
    let present = stored.as_ref().is_some_and(|(present, _)| *present);
    if body.is_empty() && stored.is_none() {
        return Ok(Err(WriteRefusal::UnknownNote));
    }
    // An equal write, including the removal of a removed note, returns the current receipt.
    if let Some((present, current)) = &stored
        && (if *present {
            current.body == body
        } else {
            body.is_empty()
        })
    {
        return Ok(Ok(Planned::Note {
            revision: current.revision,
            key,
            body,
            changed: false,
        }));
    }
    if let Some((_, current)) = &stored {
        match expected_revision {
            Some(expected) if expected != current.revision => {
                let earlier: Option<String> = db
                    .prepare_cached(
                        "SELECT body FROM report_draft_changes
                         WHERE run_id=?1 AND note_section=?2 AND note_title=?3 AND revision=?4",
                    )?
                    .query_row(
                        params![run, section, title, expected.as_sqlite_integer()],
                        |row| row.get(0),
                    )
                    .optional()?;
                let changed = earlier
                    .is_some_and(|earlier| earlier != current.body)
                    .then_some(RecordField::Body)
                    .into_iter()
                    .collect();
                return Ok(Err(WriteRefusal::StaleRevision {
                    current: current.revision,
                    changed,
                }));
            }
            None if present => {
                return Ok(Err(WriteRefusal::RevisionRequired {
                    current: current.revision,
                }));
            }
            _ => {}
        }
    }
    if key.section() == NoteSection::Extra && !present && extra_notes(db, run)? >= MAX_EXTRA_NOTES {
        return Ok(Err(WriteRefusal::TooManyExtraNotes));
    }
    let revision = match &stored {
        Some((_, current)) => current.revision.next().ok_or(Error::Conflict)?,
        None => RecordRevision::FIRST,
    };
    Ok(Ok(Planned::Note {
        key,
        revision,
        body,
        changed: true,
    }))
}

pub(crate) fn put_note(
    db: &Connection,
    caller: &ToolCaller,
    sequence: Revision,
    key: &NoteKey,
    revision: RecordRevision,
    body: &str,
) -> Result<(), Error> {
    let run = caller.lead.run_id().as_str();
    let section = key.section().to_string();
    let title = note_title(key);
    db.prepare_cached(
        "INSERT INTO report_draft_changes(run_id, sequence, note_section, note_title, revision,
           author, body)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?
    .execute(params![
        run,
        sequence.as_sqlite_integer(),
        section,
        title,
        revision.as_sqlite_integer(),
        author(caller),
        body,
    ])?;
    // The note's revision, its presence and its first sequence are its change rows'.
    db.prepare_cached(
        "INSERT INTO report_draft_sections(run_id, section, title, sequence) VALUES(?1, ?2, ?3, ?4)
         ON CONFLICT(run_id, section, title) DO UPDATE SET sequence=excluded.sequence",
    )?
    .execute(params![run, section, title, sequence.as_sqlite_integer()])?;
    Ok(())
}

/// The run's saved `extra` notes: each with a body at its current revision.
fn extra_notes(db: &Connection, run: &str) -> Result<u32, Error> {
    count(
        db,
        &format!(
            "SELECT count(*) FROM report_draft_sections n
             JOIN report_draft_changes c ON c.run_id=n.run_id AND c.sequence=n.sequence
             WHERE n.run_id=?1 AND n.section='{}' AND c.body<>''",
            NoteSection::Extra.as_str()
        ),
        run,
    )
}
