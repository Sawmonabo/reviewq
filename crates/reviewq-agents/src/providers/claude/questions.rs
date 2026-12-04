//! The questions Claude Code asks through its `AskUserQuestion` tool: their input as the tool
//! writes it, and the questions its plugin holds open until they are answered here or there.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::AgentIdentity;
use reviewq_core::providers::agents::provider::AgentQuestions;
use reviewq_core::sessions::{
    HeldQuestion, Question, QuestionAccess, QuestionAnswer, QuestionForm, QuestionOption,
    QuestionReceipt, request_id, stored_presence, visible,
};
use reviewq_core::transcripts::{QuestionOutcome, TranscriptSession};
use reviewq_protocol::api::sessions::{QuestionMode, QuestionState};
use reviewq_protocol::ids::{ReportHash, SubmissionId};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::Claude;
use super::plugin_sessions::{ClaudeQuestionAnswers, claude_answer_digest};
use super::transcript::{AwaitedResult, awaited_result};

use crate::providers::claude::descriptor::DESCRIPTOR;

#[cfg(test)]
mod tests;

/// The most bytes of a question call's input that are read.
pub(crate) const MAX_INPUT_BYTES: usize = 42 * 1024;

const MAX_FORMS: usize = 64;
const MAX_SESSION_FORMS: usize = 8;
/// How long a settled question stays in the list, and how long after an answer the composer
/// comes back while the answer waits for its end.
const RETAIN_FOR: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Questions(Mutex<Vec<LiveQuestion>>);

struct LiveQuestion {
    session: TranscriptSession,
    address: HeldQuestion,
    form: QuestionForm,
    expires: Option<Instant>,
    /// When the composer comes back while the answer waits for its end.
    frees_at: Option<Instant>,
    /// Where the last read of the transcript for the answer's result ended.
    read_to: Option<u64>,
    callback: Option<oneshot::Sender<ClaudeQuestionAnswers>>,
    submission: Option<Submission>,
}

impl LiveQuestion {
    fn matches(&self, other: &TranscriptSession, request: Option<&str>) -> bool {
        other.parent.is_none()
            && self.session.target == other.target
            && self.session.binding == other.binding
            && request.is_none_or(|request| self.form.request == request)
    }
}

struct Submission {
    id: SubmissionId,
    browser: [u8; 32],
    sent: ReportHash,
}

impl Claude {
    /// Holds the question `address` names in `access`'s session open, within the limits. An
    /// answer in flight that has ended counts against neither, so it is ended first, as a read
    /// of the list ends it.
    pub(crate) async fn watch_question(
        &self,
        access: &QuestionAccess,
        address: HeldQuestion,
        input: &[u8],
    ) -> Result<oneshot::Receiver<ClaudeQuestionAnswers>, Error> {
        let session = access.session().clone();
        if session.parent.is_some() || !self.supports_questions(session.binding.identity()) {
            return Err(Error::Forbidden);
        }
        let questions = project(input).ok_or(Error::Unavailable)?;
        let mut prompts = HashSet::new();
        if questions
            .iter()
            .any(|question| question.secret || !prompts.insert(&question.prompt))
        {
            return Err(Error::Unavailable);
        }
        let request = request_id(
            session.binding.identity().agent_session_id().as_str(),
            address.assistant.as_str(),
            address.call.as_str(),
        );
        self.end_answers(access).await?;
        let mut live = self.questions.0.lock().map_err(|_| Error::Internal)?;
        retain_current(&mut live);
        // An ask again of a question whose answer is in flight ends that answer's entry, and
        // the question opens again; any other entry for the request still refuses it.
        live.retain(|held| {
            !(held.form.state == QuestionState::Submitting
                && held.matches(&session, Some(&request)))
        });
        if live
            .iter()
            .any(|held| held.matches(&session, Some(&request)))
        {
            return Err(Error::Conflict);
        }
        if live.len() >= MAX_FORMS
            || live
                .iter()
                .filter(|held| held.matches(&session, None))
                .count()
                >= MAX_SESSION_FORMS
        {
            return Err(Error::Busy);
        }
        let (callback, receiver) = oneshot::channel();
        live.push(LiveQuestion {
            session,
            form: QuestionForm {
                request,
                turn: address.turn.clone(),
                item: address.assistant.clone(),
                blocking: true,
                mode: QuestionMode::Agent,
                state: QuestionState::Pending,
                answered_elsewhere: false,
                questions,
                locator: None,
                offers_terminal: false,
                frees_composer: false,
            },
            address,
            expires: None,
            frees_at: None,
            read_to: None,
            callback: Some(callback),
            submission: None,
        });
        Ok(receiver)
    }

    pub(crate) fn settle_question(
        &self,
        session: &TranscriptSession,
        address: &HeldQuestion,
        status: QuestionState,
        answer_digest: Option<ReportHash>,
    ) -> bool {
        let Ok(mut live) = self.questions.0.lock() else {
            return false;
        };
        let Some(held) = live
            .iter_mut()
            .find(|held| held.matches(session, None) && held.address == *address)
        else {
            return false;
        };
        if matches!(
            held.form.state,
            QuestionState::Answered | QuestionState::Closed
        ) {
            return false;
        }
        held.callback = None;
        if held.form.state == status {
            return false;
        }
        held.form.state = status;
        held.form.answered_elsewhere = status == QuestionState::Answered
            && !held
                .submission
                .as_ref()
                .is_some_and(|submission| answer_digest.as_ref() == Some(&submission.sent));
        held.expires = Some(Instant::now() + RETAIN_FOR);
        true
    }
}

impl Claude {
    /// Ends each answer in flight in `access`'s session that has ended: when the session's
    /// presence is gone, at a later turn, or at its result in the session's transcript.
    async fn end_answers(&self, access: &QuestionAccess) -> Result<(), Error> {
        let session = access.session();
        let waiting = {
            let mut live = self.questions.0.lock().map_err(|_| Error::Internal)?;
            retain_current(&mut live);
            live.iter().any(|held| {
                held.form.state == QuestionState::Submitting && held.matches(session, None)
            })
        };
        if !waiting {
            return Ok(());
        }
        let key = session.target.session_key().clone();
        let presence = self
            .store
            .read(move |db| stored_presence(db, &key, None, None))
            .await?;
        self.questions
            .0
            .lock()
            .map_err(|_| Error::Internal)?
            .retain(|held| {
                held.form.state != QuestionState::Submitting
                    || !held.matches(session, None)
                    || presence.as_ref().is_none_or(|presence| {
                        !presence.gone
                            && presence
                                .turn_id
                                .as_ref()
                                .is_none_or(|turn| turn == held.form.turn.as_str())
                    })
            });
        self.read_results(access).await
    }

    /// Ends each answer in flight in `access`'s session whose result the session's transcript
    /// holds: the question closes, answered or not as the result says.
    async fn read_results(&self, access: &QuestionAccess) -> Result<(), Error> {
        let session = access.session();
        let awaited: Vec<(String, AwaitedResult)> = {
            let live = self.questions.0.lock().map_err(|_| Error::Internal)?;
            live.iter()
                .filter(|held| {
                    held.form.state == QuestionState::Submitting && held.matches(session, None)
                })
                .map(|held| {
                    let awaited = AwaitedResult {
                        assistant: held.address.assistant.clone(),
                        call: held.address.call.clone(),
                        questions: held.form.questions.clone(),
                        from: held.read_to,
                    };
                    (held.form.request.clone(), awaited)
                })
                .collect()
        };
        for (request, awaited) in awaited {
            let read = access
                .read_transcript(move |source, cancel| awaited_result(&source, &awaited, cancel))
                .await;
            // A transcript that cannot be read now is read again at the next look.
            let Ok(Some((reached, outcome))) = read else {
                continue;
            };
            let mut live = self.questions.0.lock().map_err(|_| Error::Internal)?;
            if let Some(held) = live.iter_mut().find(|held| {
                held.form.state == QuestionState::Submitting
                    && held.matches(session, Some(&request))
            }) {
                held.read_to = Some(reached);
                if let Some(outcome) = outcome {
                    held.form.state = match outcome {
                        QuestionOutcome::Answered(_) => QuestionState::Answered,
                        QuestionOutcome::Closed => QuestionState::Closed,
                    };
                    held.callback = None;
                    held.expires = Some(Instant::now() + RETAIN_FOR);
                }
            }
        }
        Ok(())
    }
}

impl AgentQuestions for Claude {
    fn supports_questions(&self, identity: &AgentIdentity) -> bool {
        DESCRIPTOR.owns(identity.provider()) && identity.agent_home() == &self.home
    }

    fn questions(
        &self,
        access: QuestionAccess,
        request: Option<String>,
    ) -> BoxFuture<'_, Result<Vec<QuestionForm>, Error>> {
        Box::pin(async move {
            self.end_answers(&access).await?;
            let live = self.questions.0.lock().map_err(|_| Error::Internal)?;
            Ok(live
                .iter()
                .filter(|held| held.matches(access.session(), request.as_deref()))
                .map(|held| held.form.clone())
                .collect())
        })
    }

    fn answer_question(
        &self,
        answer: QuestionAnswer,
    ) -> BoxFuture<'_, Result<QuestionForm, Error>> {
        Box::pin(async move {
            answer.check().await?;
            let mut live = self.questions.0.lock().map_err(|_| Error::Internal)?;
            retain_current(&mut live);
            let held = live
                .iter_mut()
                .find(|held| held.matches(answer.session(), Some(&answer.request)))
                .ok_or(Error::NotFound)?;
            answer.require_address()?;
            answer.validate(&held.form)?;
            let digest = Sha256::digest(
                serde_json::to_vec(&answer.answers).map_err(|_| Error::InvalidRequest)?,
            )
            .into();
            if let Some(submission) = &held.submission {
                return if submission.id == answer.submission
                    && submission.browser == digest
                    && !held.form.answered_elsewhere
                {
                    Ok(held.form.clone())
                } else {
                    Err(Error::Conflict)
                };
            }
            if held.form.state != QuestionState::Pending {
                return Err(Error::StaleRevision);
            }
            let answers = held
                .form
                .questions
                .iter()
                .map(|question| {
                    (
                        question.prompt.clone(),
                        answer.answers[&question.id].join(", "),
                    )
                })
                .collect();
            let sent = claude_answer_digest(&answers).ok_or(Error::InvalidRequest)?;
            let callback = held.callback.take().ok_or(Error::Unavailable)?;
            if callback.send(answers).is_err() {
                held.form.state = QuestionState::Unavailable;
                held.expires = Some(Instant::now() + RETAIN_FOR);
                return Err(Error::Unavailable);
            }
            held.submission = Some(Submission {
                id: answer.submission,
                browser: digest,
                sent,
            });
            held.form.state = QuestionState::Submitting;
            held.frees_at = Some(Instant::now() + RETAIN_FOR);
            Ok(held.form.clone())
        })
    }

    /// Claude Code's answers are held by its plugin, not stored, so none is left to settle.
    fn settle_answer(&self, _: QuestionAccess, _: QuestionReceipt) -> BoxFuture<'_, QuestionState> {
        Box::pin(async { QuestionState::Closed })
    }
}

#[derive(Deserialize)]
struct QuestionInput {
    questions: Vec<ToolQuestion>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolQuestion {
    header: String,
    question: String,
    kind: Option<String>,
    options: Option<Vec<ToolOption>>,
    #[serde(default)]
    multi_select: bool,
    #[serde(default, alias = "is_secret", alias = "secret")]
    is_secret: bool,
}

#[derive(Deserialize)]
struct ToolOption {
    label: String,
    #[serde(default)]
    description: String,
    preview: Option<String>,
}

/// The questions of one call's input, or `None` when the input is not a valid question set.
pub(crate) fn project(input: &[u8]) -> Option<Vec<Question>> {
    if input.len() > MAX_INPUT_BYTES {
        return None;
    }
    let input: QuestionInput = serde_json::from_slice(input).ok()?;
    if !(1..=4).contains(&input.questions.len()) {
        return None;
    }
    input
        .questions
        .into_iter()
        .enumerate()
        .map(|(index, question)| {
            if !visible(&question.header, 1024, false) || !visible(&question.question, 8192, true) {
                return None;
            }
            let options = question.options.unwrap_or_default();
            match question.kind.as_deref() {
                None | Some("choice") if (2..=4).contains(&options.len()) => (),
                Some("text") if options.is_empty() && !question.multi_select => (),
                _ => return None,
            }
            let mut seen = HashSet::new();
            let options = options
                .into_iter()
                .map(|option| {
                    if !visible(&option.label, 1024, false)
                        || !seen.insert(option.label.clone())
                        || option.description.len() > 4096
                    {
                        return None;
                    }
                    Some(QuestionOption {
                        label: option.label,
                        description: option.description,
                        preview: option
                            .preview
                            .filter(|preview| visible(preview, 8192, true)),
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Question {
                id: format!("question-{}", index + 1),
                header: question.header,
                prompt: question.question,
                options,
                allows_other: true,
                secret: question.is_secret,
                multi_select: question.multi_select,
            })
        })
        .collect()
}

fn retain_current(live: &mut Vec<LiveQuestion>) {
    let now = Instant::now();
    live.retain_mut(|held| {
        if held.form.state == QuestionState::Pending
            && held
                .callback
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
        {
            held.form.state = QuestionState::Unavailable;
            held.callback = None;
            held.expires = Some(now + RETAIN_FOR);
        }
        if held.frees_at.is_some_and(|frees_at| frees_at <= now) {
            held.form.frees_composer = true;
        }
        held.expires.is_none_or(|expires| expires > now)
    });
}
