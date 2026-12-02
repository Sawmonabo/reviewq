//! `save_section` and the notes it writes: which note a write names, the extra-section limit,
//! and the five sections every first version and full review holds, listed once for
//! `submit_review`, `save_section`, what an open full-review pass owes and the reason an
//! unfinished review gives. A note is the stored text of one section.

use reviewq_protocol::api::reports::NoteSection;
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;

use super::compose::layout::{FixedSection, repeated_fixed_section};
use super::field_checks::MarkdownField;
use super::findings::field_error;
use super::records::{Subject, blank, checked, write_record};
use super::{CallBinding, RecordWrite, Recorded, Reports, capitalized};
use crate::Error;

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
    binding: CallBinding,
    mut note: NoteWrite,
) -> Result<Recorded, Error> {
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
    write_record(reports, binding, subject, RecordWrite::WriteNote(note)).await
}
