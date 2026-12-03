//! Question parts: how a question the agent asked was answered, and the part on the wire.

use std::collections::BTreeMap;

use reviewq_protocol::api::sessions::questions as dto;
use reviewq_protocol::api::transcripts::{
    RecordedAnswer, TranscriptPart, TranscriptQuestionStatus,
};
use reviewq_protocol::ids::ResourceId;
use reviewq_protocol::ids::numbers::SafeCount;

use crate::Error;
use crate::sessions::{Question, QuestionOption};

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
        answers: match outcome {
            Some(QuestionOutcome::Answered(selected)) => answers(questions, selected),
            _ => None,
        },
    })
}

/// The recorded answers by question ID, split against the shown question of that ID. An ID
/// with no recorded answer has no entry.
fn answers(
    questions: &[Question],
    selected: &BTreeMap<String, Vec<String>>,
) -> Option<BTreeMap<String, RecordedAnswer>> {
    let answers: BTreeMap<_, _> = selected
        .iter()
        .filter(|(_, recorded)| !recorded.is_empty())
        .map(|(id, recorded)| {
            let question = questions
                .iter()
                .find(|question| !question.secret && &question.id == id);
            (id.clone(), split(question, recorded))
        })
        .collect();
    (!answers.is_empty()).then_some(answers)
}

/// Which recorded answers mark an option chosen and which show as written. Some agents join
/// several choices with commas, so when one answer holds a comma and so does an option label of
/// a multiple-choice question, the answer cannot be split and shows as written. Otherwise every
/// answer marks its option, and an answer that is no option's label also shows as written.
fn split(question: Option<&Question>, recorded: &[String]) -> RecordedAnswer {
    let (multi_select, options): (bool, &[QuestionOption]) = question
        .map_or((false, &[]), |question| {
            (question.multi_select, &question.options)
        });
    let ambiguous = multi_select
        && matches!(recorded, [answer] if answer.contains(','))
        && options.iter().any(|option| option.label.contains(','));
    if ambiguous {
        return RecordedAnswer {
            chosen: Vec::new(),
            written: recorded.to_vec(),
        };
    }
    RecordedAnswer {
        chosen: recorded.to_vec(),
        written: recorded
            .iter()
            .filter(|answer| !options.iter().any(|option| &option.label == *answer))
            .cloned()
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A secret question's prompt can name what its answer protects, so it never reaches a reply.
    #[test]
    fn a_secret_question_is_left_off_the_wire() {
        let question = |id: &str, secret| Question {
            id: id.to_owned(),
            header: String::new(),
            prompt: format!("{id}?"),
            options: Vec::new(),
            allows_other: false,
            secret,
            multi_select: false,
        };
        let asked = [question("plain", false), question("private", true)];
        let TranscriptPart::UserQuestion { questions, .. } =
            question_part(0, "request", &asked, None).unwrap()
        else {
            panic!("a question part")
        };
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].id, "plain");
    }
}
