//! What a review holds before `submit_review` publishes it. The five sections every first
//! version and full review holds are listed once for `submit_review`, `save_section`, what an
//! open full-review pass owes and the reason an unfinished review gives. A note is the stored
//! text of one section. Every finding still open holds a proposed comment.

use reviewq_domain::ledger::Tool;

use super::{NoteSection, SnapshotFinding};
use crate::access::FieldError;
use crate::reports::Publication;

/// The notes a first version or a full review needs before it publishes, in report order.
/// Once saved, none of them can be removed, so every later version of the run holds them too.
pub(super) const REQUIRED_NOTES: [NoteSection; 5] = [
    NoteSection::Summary,
    NoteSection::Rationale,
    NoteSection::Flow,
    NoteSection::Changes,
    NoteSection::Verification,
];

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

/// One error naming every finding that the version would show as open with no proposed
/// comment, by ID and title. The user reads a submitted report to decide what to post, so each
/// open finding carries the comment it would post: a new one, or a reply in its thread. Saving
/// a finding without one stays allowed until then. A finding the user withheld from GitLab
/// needs none.
pub(super) fn uncommented_error(findings: &[SnapshotFinding]) -> Option<FieldError> {
    let open: Vec<_> = findings
        .iter()
        .filter(|finding| {
            let withheld = finding
                .disposition
                .as_ref()
                .is_some_and(|user| user.publication == Some(Publication::Withheld));
            finding.record.is_active()
                && finding.record.fields.body.proposed_comment.is_none()
                && !withheld
        })
        .map(|finding| format!("{} \"{}\"", finding.record.id, finding.record.fields.title))
        .collect();
    let (verb, each) = match open.len() {
        0 => return None,
        1 => ("is", "it"),
        _ => ("are", "each"),
    };
    Some(FieldError::new(
        "",
        format!(
            "{} {verb} still open with no proposed comment. Please draft one for {each} with {}: give id, expectedRevision and proposedComment, and replyToNote when the comment answers an existing GitLab comment. A comment must be concise and brief. Then call {} again. Everything already saved is kept.",
            open.join(", "),
            Tool::SaveFinding.as_str(),
            Tool::SubmitReview.as_str(),
        ),
    ))
}
