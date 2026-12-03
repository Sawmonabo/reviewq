//! The outcome of each question a Claude row asks, read from the rows after it.

use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::sessions::{Question, request_id};
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::reader::{Lines, end_of_line, io_error};
use reviewq_core::transcripts::file::records::Record;
use reviewq_core::transcripts::{QuestionOutcome, VisiblePartKind};
use reviewq_protocol::ids::InputId;

use super::records::{ASK_USER_QUESTION, result};

pub(super) const QUESTION_LOOKAHEAD_BYTES: u64 = 4 * 1024 * 1024;
const QUESTION_LOOKAHEAD_LINES: usize = 128;

/// What the rows after a question call say about it.
enum Lookahead {
    /// No row the lookahead read answers the call.
    NotFound,
    /// The row that answers the call, with the outcome it gives, if any.
    Found(Option<QuestionOutcome>),
}

impl Lookahead {
    fn outcome(self) -> Option<QuestionOutcome> {
        match self {
            Self::NotFound => None,
            Self::Found(outcome) => outcome,
        }
    }
}

/// One question call and where to look for its result: the rows from `start` up to
/// `complete`, within `budget`.
struct QuestionScan<'a, 'f> {
    source: &'a FileSource,
    lines: &'a mut Lines<'f>,
    start: u64,
    complete: u64,
    budget: &'a mut u64,
    assistant: &'a InputId,
    call: &'a InputId,
    questions: &'a [Question],
}

/// An answer in flight whose result the transcript may hold: its question call, the call's
/// questions, and where the last read of the rows after it ended.
pub(crate) struct AwaitedResult {
    pub(crate) assistant: InputId,
    pub(crate) call: InputId,
    pub(crate) questions: Vec<Question>,
    /// `None` before the first read.
    pub(crate) from: Option<u64>,
}

impl QuestionScan<'_, '_> {
    fn read(self) -> Lookahead {
        let mut start = self.start;
        for _ in 0..QUESTION_LOOKAHEAD_LINES {
            if start >= self.complete || *self.budget == 0 {
                break;
            }
            let Ok(end) = self.lines.next(start, self.complete, self.budget) else {
                return Lookahead::NotFound;
            };
            if let Some(result) = result(
                self.source,
                self.lines.input(start, end),
                self.assistant,
                self.call,
                self.questions,
            ) {
                return Lookahead::Found(result.outcome());
            }
            start = end;
        }
        Lookahead::NotFound
    }
}

/// Reads the rows of `source` that the reads for `awaited` have not read yet for the result of
/// its call, `QUESTION_LOOKAHEAD_BYTES` of them at most: from where the last read ended, or, for
/// the first read, from that many bytes before the file's end. Gives the place the read reached,
/// for the next read, and the outcome of the result it found; a result without an answer
/// closes the question.
pub(crate) fn awaited_result(
    source: &FileSource,
    awaited: &AwaitedResult,
    cancel: &AtomicBool,
) -> Result<(u64, Option<QuestionOutcome>), Error> {
    let length = source.file.metadata().map_err(io_error)?.len();
    let mut tail = QUESTION_LOOKAHEAD_BYTES;
    let complete = end_of_line(&source.file, length, &mut tail, cancel)?;
    let mut lines = Lines::new(&source.file, cancel);
    // A row read whole whatever its size: the bound counts the rows' bytes instead.
    let mut unlimited = u64::MAX;
    let mut start = match awaited.from {
        Some(from) if from <= complete => from,
        _ => match complete.saturating_sub(QUESTION_LOOKAHEAD_BYTES) {
            0 => 0,
            back => lines.next(back - 1, complete, &mut unlimited)?,
        },
    };
    let first = start;
    while start < complete && start - first < QUESTION_LOOKAHEAD_BYTES {
        let end = lines.next(start, complete, &mut unlimited)?;
        if let Some(found) = result(
            source,
            lines.input(start, end),
            &awaited.assistant,
            &awaited.call,
            &awaited.questions,
        ) {
            return Ok((
                end,
                Some(found.outcome().unwrap_or(QuestionOutcome::Closed)),
            ));
        }
        start = end;
    }
    Ok((start, None))
}

pub(super) fn attach_outcomes(
    source: &FileSource,
    lines: &mut Lines<'_>,
    end: u64,
    complete: u64,
    budget: &mut u64,
    record: &mut Record,
) {
    for part in &mut record.parts {
        let VisiblePartKind::UserQuestion {
            request,
            questions,
            outcome,
        } = &mut part.kind
        else {
            continue;
        };
        let mut matching = record.tool_calls.iter().filter(|(call, name)| {
            name == ASK_USER_QUESTION
                && *request
                    == request_id(
                        source.session_id.as_str(),
                        record.id.as_str(),
                        call.as_str(),
                    )
        });
        if let Some((call, _)) = matching.next()
            && matching.next().is_none()
        {
            *outcome = QuestionScan {
                source,
                lines: &mut *lines,
                start: end,
                complete,
                budget: &mut *budget,
                assistant: &record.id,
                call,
                questions,
            }
            .read()
            .outcome();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::sync::atomic::AtomicBool;

    use reviewq_core::transcripts::Position;
    use reviewq_core::transcripts::file::read;
    use serde_json::{Value, json};

    use super::*;
    use crate::providers::claude::transcript::CLAUDE;

    #[test]
    fn history_uses_the_exact_visible_opening_and_result() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let opening = |id, kind| {
            json!({
                "type": kind, "uuid": id, "sessionId": "session", "isSidechain": false,
                "message": {"role": "assistant", "content": [{
                    "type": "tool_use", "name": "AskUserQuestion", "id": "repeated-call",
                    "input": {"questions": [
                        {"header":"Lanes", "question":"Which lanes?", "multiSelect":true,
                         "options":[{"label":"North", "preview":"North diagram"},{"label":"South"}]},
                        {"header":"Name", "question":"Name the plan?", "multiSelect":true,
                         "options":[{"label":"Pitch"},{"label":"Draft"}]},
                        {"header":"Regions", "question":"Which regions?", "multiSelect":true,
                         "options":[{"label":"North"},{"label":"South"},{"label":"North, South"}]},
                        {"header":"Private", "question":"Private question?", "isSecret":true,
                         "options":[{"label":"One"},{"label":"Two"}]}
                    ]}
                }]}
            })
        };
        let result = |id, assistant, failed, candidates: Value| {
            json!({
                "type": "user", "uuid": id, "sessionId": "session", "isSidechain": false,
                "sourceToolAssistantUUID": assistant,
                "message": {"role": "user", "content": [{"type":"tool_result", "tool_use_id":"repeated-call",
                             "is_error": failed, "content":"unprojected provider body"}]},
                "toolUseResult": candidates,
            })
        };
        for row in [
            opening("first", "assistant"),
            opening("copy", "api-request-blob"),
            result("unrelated", "other", true, Value::Null),
            result(
                "first-result",
                "first",
                false,
                json!({"answers":{
                "Which lanes?":"North, South", "Name the plan?":"Custom name, with a comma",
                "Which regions?":"North, South", "Private question?":"private answer"
            }, "annotations":{"Name the plan?":"unprojected annotation"}}),
            ),
            opening("second", "assistant"),
            result("second-result", "second", true, Value::Null),
            opening("third", "assistant"),
        ] {
            writeln!(file, "{row}").unwrap();
        }
        let source = FileSource {
            file: file.reopen().unwrap(),
            format: &CLAUDE,
            session_id: "session".parse().unwrap(),
            fingerprint: [0; 32],
            root_session: None,
            path: file.path().to_path_buf(),
        };
        let (page, _) =
            read::page(&source, Position::default(), 12, &AtomicBool::new(false)).unwrap();
        let mut forms = Vec::new();
        for entry in &page.entries {
            for part in &entry.parts {
                assert!(!part.text.contains("unprojected"));
                if let VisiblePartKind::UserQuestion {
                    request,
                    questions,
                    outcome,
                } = &part.kind
                {
                    assert!(part.content.is_none());
                    forms.push((request, questions, outcome));
                }
            }
        }
        let [
            (first, questions, Some(QuestionOutcome::Answered(selected))),
            (second, _, Some(QuestionOutcome::Closed)),
            (third, _, None),
        ] = forms.as_slice()
        else {
            panic!("one answered, one closed, and one unresolved exact question");
        };
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert!(questions[0].multi_select);
        assert_eq!(
            questions[0].options[0].preview.as_deref(),
            Some("North diagram")
        );
        assert_eq!(selected.len(), 3);
        assert_eq!(selected["question-1"], ["North", "South"]);
        assert_eq!(selected["question-2"], ["Custom name, with a comma"]);
        assert_eq!(selected["question-3"], ["North, South"]);
    }

    /// An answer sent from ReviewQ whose hook never reports back ends when the transcript
    /// holds the question's result: a read before the result finds nothing and keeps its
    /// place, and the next read goes on from there and finds it.
    #[test]
    fn an_answer_in_flight_ends_at_its_transcript_result() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        let input = json!({"questions": [{"header":"Config", "question":"Which config?",
            "options":[{"label":"Staging"},{"label":"Production"}]}]});
        let call = json!({
            "type": "assistant", "uuid": "asking", "sessionId": "session", "isSidechain": false,
            "message": {"role": "assistant", "content": [{
                "type": "tool_use", "name": "AskUserQuestion", "id": "call", "input": input
            }]}
        });
        writeln!(file, "{call}").unwrap();
        let source = |file: &tempfile::NamedTempFile| FileSource {
            file: file.reopen().unwrap(),
            format: &CLAUDE,
            session_id: "session".parse().unwrap(),
            fingerprint: [0; 32],
            root_session: None,
            path: file.path().to_path_buf(),
        };
        let mut awaited = AwaitedResult {
            assistant: "asking".parse().unwrap(),
            call: "call".parse().unwrap(),
            questions: crate::providers::claude::questions::project(input.to_string().as_bytes())
                .unwrap(),
            from: None,
        };
        let cancel = AtomicBool::new(false);
        let (reached, None) = awaited_result(&source(&file), &awaited, &cancel).unwrap() else {
            panic!("a question with no result yet ended");
        };
        awaited.from = Some(reached);
        let result = json!({
            "type": "user", "uuid": "answer", "sessionId": "session", "isSidechain": false,
            "sourceToolAssistantUUID": "asking",
            "message": {"role": "user", "content": [{"type":"tool_result", "tool_use_id":"call",
                         "content":"answered"}]},
            "toolUseResult": {"answers": {"Which config?": "Staging"}},
        });
        writeln!(file, "{result}").unwrap();
        let (_, Some(QuestionOutcome::Answered(selected))) =
            awaited_result(&source(&file), &awaited, &cancel).unwrap()
        else {
            panic!("the question's result in the transcript did not end the answer");
        };
        assert_eq!(selected["question-1"], ["Staging"]);
    }
}
