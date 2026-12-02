//! The closing call's errors for what is missing. Every finding still open holds a proposed
//! comment, which `submit_review` checks and the reason an unfinished review gives names when
//! one is missing. A full review touches every finding active on the current version.

use reviewq_protocol::api::reports::Publication;
use reviewq_protocol::ids::FindingId;
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::field_errors::FieldError;

use super::sections::{missing, named};
use super::{DraftSnapshot, SnapshotFinding};
use crate::reports::rules::untouched_findings;

/// The findings the version would show as open with no proposed comment, in ID order. The
/// user reads a submitted report to decide what to post, so each open finding carries the
/// comment it would post: a new one, or a reply in its thread. Saving a finding without one
/// stays allowed until then. A finding the user withheld from GitLab needs none.
pub(super) fn uncommented(findings: &[SnapshotFinding]) -> Vec<FindingId> {
    findings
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
        .map(|finding| finding.record.id)
        .collect()
}

/// One error for `uncommented`: what to do first, then the IDs alone, so a long list never
/// pushes the instruction out of view, and no authored title enters the sentence. The
/// transport sorts root errors by message before its cap, so the fixed opening sorts after
/// the missing-notes error (`A full review…`) and before every untouched-finding error
/// (`F-…`), and the cap never hides it.
pub(super) fn uncommented_error(findings: &[SnapshotFinding]) -> Option<FieldError> {
    let ids = uncommented(findings);
    let which = match ids.len() {
        0 => return None,
        1 => "the finding",
        _ => "each finding",
    };
    let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
    Some(FieldError::new(
        "",
        format!(
            "Each finding still open needs a proposed comment before the review is submitted. Please draft one for {which} listed at the end with {}: give id, expectedRevision and proposedComment, and replyToNote when the comment answers an existing GitLab comment. A comment must be concise and brief. Then call {} again. Everything already saved is kept. Still without one: {}.",
            Tool::SaveFinding.as_str(),
            Tool::SubmitReview.as_str(),
            ids.join(", "),
        ),
    ))
}

/// One error naming every required note a first version or a full review lacks. Only the
/// lead's closing call checks this. A required note cannot be removed once saved, so every
/// later version, an update or a selected-thread result, holds them as well.
pub(super) fn missing_notes_error(snapshot: &DraftSnapshot) -> Option<FieldError> {
    let missing = missing(snapshot.notes.iter().map(|note| note.key.section()));
    let names = named(&missing)?;
    let (verb, each) = if missing.len() == 1 {
        ("is", "it")
    } else {
        ("are", "each")
    };
    Some(FieldError::new(
        "",
        format!(
            "A full review, which includes the first version of a review, needs {names}, which {verb} not saved yet. Save {each} with {}, then call {} again. Everything already saved is kept.",
            Tool::SaveSection.as_str(),
            Tool::SubmitReview.as_str(),
        ),
    ))
}

/// One error per active finding of the current version that a full review neither changed
/// nor assessed, naming its ID and title.
pub(super) fn untouched_errors(snapshot: &DraftSnapshot) -> Vec<FieldError> {
    let parent_active: Vec<_> = snapshot
        .findings
        .iter()
        .filter(|finding| finding.parent.is_some())
        .map(|finding| finding.record.id)
        .collect();
    let touched: Vec<_> = snapshot
        .findings
        .iter()
        .filter(|finding| finding.touched)
        .map(|finding| finding.record.id)
        .collect();
    untouched_findings(&parent_active, &touched)
        .into_iter()
        .filter_map(|id| {
            snapshot
                .findings
                .iter()
                .find(|finding| finding.record.id == id)
        })
        .map(|finding| {
            FieldError::new(
                "",
                format!(
                    "{} \"{}\" is on the current version but this review neither changed it nor set its outcome. Set what became of it with {}, or change it with {}.",
                    finding.record.id,
                    finding.record.fields.title,
                    Tool::SetFindingOutcome.as_str(),
                    Tool::SaveFinding.as_str()
                ),
            )
        })
        .collect()
}
