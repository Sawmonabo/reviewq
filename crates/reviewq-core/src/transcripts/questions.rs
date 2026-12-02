//! Question parts: how a question the agent asked was answered, and the part on the wire.

use std::collections::BTreeMap;

use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::transcripts::{TranscriptPart, TranscriptQuestionStatus};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::ids::numbers::SafeCount;

use crate::Error;
use crate::hosts::Question;

#[derive(Clone, Debug)]
pub enum QuestionOutcome {
    Answered(BTreeMap<String, Vec<String>>),
    Closed,
}

/// A question part on the wire. A secret question is left out here, the one place the
/// question list reaches the wire.
pub(super) fn question_part(
    index: u16,
    request: &str,
    questions: &[Question],
    outcome: Option<&QuestionOutcome>,
) -> Result<TranscriptPart, Error> {
    Ok(TranscriptPart::UserQuestion {
        native_index: SafeCount::new(u64::from(index)),
        request_id: ResourceId::new(request).map_err(|_| Error::Internal)?,
        questions: questions
            .iter()
            .filter(|question| !question.secret)
            .map(dto::Question::from)
            .collect(),
        status: outcome.map(|outcome| match outcome {
            QuestionOutcome::Answered(_) => TranscriptQuestionStatus::Answered,
            QuestionOutcome::Closed => TranscriptQuestionStatus::Closed,
        }),
        selected: outcome.and_then(|outcome| match outcome {
            QuestionOutcome::Answered(selected) if !selected.is_empty() => Some(selected.clone()),
            _ => None,
        }),
    })
}
