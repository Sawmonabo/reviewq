//! The questions Codex asks on the open connection, as its frames show them: each waiting for
//! an answer, being answered, or ended, for `CACHE_LIFETIME` after it was seen.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_core::sessions::{QuestionAnswer, QuestionForm, request_id, visible};
use reviewq_protocol::api::sessions::{QuestionMode, QuestionState};
use reviewq_protocol::ids::AgentSessionId;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolQuestion, project_questions};

const MAX_FORMS: usize = 64;
const MAX_RESULT_SECONDS: u64 = 8;
const FRAME_BUDGET: usize = 48 * 1024;
const CACHE_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// Hands the stored answers to one question whose carrier ended, the connection that wrote
/// them or the entry that held them, to the settling task: the conversation and the request.
pub(in crate::providers::codex) type CarrierEnded = Box<dyn Fn(&str, &str) + Send>;

#[derive(Default)]
pub(in crate::providers::codex) struct Questions {
    live: HashMap<String, Live>,
    carrier_ended: Option<CarrierEnded>,
}

impl Questions {
    pub(in crate::providers::codex) fn on_carrier_end(&mut self, hand: CarrierEnded) {
        self.carrier_ended = Some(hand);
    }

    pub(in crate::providers::codex) fn pending_threads(&mut self) -> Vec<AgentSessionId> {
        self.prune();
        let mut threads: Vec<_> = self
            .live
            .values()
            .filter(|live| {
                matches!(
                    live.form.state,
                    QuestionState::Pending | QuestionState::Submitting
                )
            })
            .filter_map(|live| live.thread.parse().ok())
            .collect();
        threads.sort_unstable();
        threads.dedup();
        threads
    }

    pub(in crate::providers::codex) fn frames(&mut self, frame: &Value) {
        match frame.get("method").and_then(Value::as_str) {
            Some("item/tool/requestUserInput") => {
                if let Some(id) = frame.get("id").filter(|id| valid_server_request_id(id))
                    && let Some(params) = frame.get("params")
                    && let Ok(encoded) = serde_json::to_vec(params)
                    && encoded.len() <= FRAME_BUDGET
                    && let Ok(input) = serde_json::from_slice::<UserInputRequest>(&encoded)
                {
                    self.insert(id.clone(), input);
                }
            }
            Some("serverRequest/resolved") => {
                let Some(thread) = frame.pointer("/params/threadId").and_then(Value::as_str) else {
                    return;
                };
                let Some(id) = frame.pointer("/params/requestId") else {
                    return;
                };
                for live in self
                    .live
                    .values_mut()
                    .filter(|live| live.thread == thread && &live.server_request_id == id)
                {
                    live.form.state = match live.form.state {
                        QuestionState::Pending | QuestionState::Submitting => QuestionState::Closed,
                        existing => existing,
                    };
                }
            }
            Some("turn/completed") => {
                let Some(thread) = frame.pointer("/params/threadId").and_then(Value::as_str) else {
                    return;
                };
                let Some(turn) = frame.pointer("/params/turn/id").and_then(Value::as_str) else {
                    return;
                };
                for live in self
                    .live
                    .values_mut()
                    .filter(|live| live.thread == thread && live.form.turn.as_str() == turn)
                {
                    if live.form.state == QuestionState::Pending {
                        live.form.state = QuestionState::Closed;
                    }
                }
            }
            _ => {}
        }
    }

    fn insert(&mut self, server_request_id: Value, input: UserInputRequest) {
        self.prune();
        if self.live.len() >= MAX_FORMS
            || !visible(&input.thread_id, 256, false)
            || self.live.values().any(|live| {
                live.thread == input.thread_id
                    && live.server_request_id == server_request_id
                    && (live.form.state != QuestionState::Unavailable || live.submission.is_some())
            })
        {
            return;
        }
        let (Ok(turn), Ok(item)) = (input.turn_id.parse(), input.item_id.parse()) else {
            return;
        };
        let Some(questions) = project_questions(input.questions) else {
            return;
        };
        let request = request_id(&input.thread_id, &input.turn_id, &input.item_id);
        if self.live.get(&request).is_some_and(|prior| {
            prior.form.state != QuestionState::Unavailable || prior.submission.is_some()
        }) {
            return;
        }
        self.live.insert(
            request.clone(),
            Live {
                thread: input.thread_id,
                server_request_id,
                seen: Instant::now(),
                submission: None,
                form: QuestionForm {
                    request,
                    turn,
                    item,
                    blocking: input.is_blocking,
                    mode: QuestionMode::Agent,
                    answered_elsewhere: false,
                    state: QuestionState::Pending,
                    questions,
                    locator: None,
                    offers_terminal: false,
                    frees_composer: false,
                },
            },
        );
    }

    pub(in crate::providers::codex) fn list(
        &mut self,
        thread: &str,
        request: Option<&str>,
    ) -> Vec<QuestionForm> {
        self.prune();
        let mut results: Vec<_> = self
            .live
            .values()
            .filter(|live| {
                live.thread == thread && request.is_none_or(|request| live.form.request == request)
            })
            .collect();
        results.sort_unstable_by_key(|live| {
            (
                !matches!(
                    live.form.state,
                    QuestionState::Pending | QuestionState::Submitting
                ),
                std::cmp::Reverse(live.seen),
            )
        });
        results
            .into_iter()
            .take(8)
            .map(|live| live.form.clone())
            .collect()
    }

    pub(in crate::providers::codex) fn prepare(
        &mut self,
        answer: QuestionAnswer,
        expected: QuestionForm,
    ) -> Result<(QuestionForm, Option<Value>), Error> {
        self.prune();
        let live = self
            .live
            .get_mut(&answer.request)
            .filter(|live| live.thread == answer.identity().agent_session_id().as_str())
            .ok_or(Error::NotFound)?;
        if live.form.state != QuestionState::Pending {
            return Ok((live.form.clone(), None));
        }
        if live.form != expected || live.submission.is_some() {
            return Err(Error::Conflict);
        }
        answer.validate(&live.form)?;
        live.submission = Some(Submission {
            expires: Instant::now() + Duration::from_secs(MAX_RESULT_SECONDS),
        });
        live.form.state = QuestionState::Submitting;
        let answers = answer
            .answers
            .into_iter()
            .map(|(id, values)| (id, json!({"answers":values})))
            .collect::<serde_json::Map<_, _>>();
        Ok((
            live.form.clone(),
            Some(json!({"id":live.server_request_id, "result":{"answers":answers}})),
        ))
    }

    /// The connection ended: a question waiting for an answer can no longer take one here, and
    /// each answer in flight, once, goes to the settling task for one read of the rollout.
    pub(in crate::providers::codex) fn disconnect(&mut self) {
        for live in self.live.values_mut() {
            match live.form.state {
                QuestionState::Pending => live.form.state = QuestionState::Unavailable,
                QuestionState::Submitting if live.submission.take().is_some() => {
                    live.form.offers_terminal = true;
                    if let Some(hand) = &self.carrier_ended {
                        hand(&live.thread, &live.form.request);
                    }
                }
                _ => {}
            }
        }
    }

    pub(in crate::providers::codex) fn next(&mut self) -> (bool, Option<tokio::time::Instant>) {
        self.prune();
        let expiration = self
            .live
            .values()
            .filter_map(|live| match live.form.state {
                QuestionState::Pending => Some(live.seen + CACHE_LIFETIME),
                // Once **Open in terminal** shows, the answer's wait wakes nothing here.
                QuestionState::Submitting if !live.form.offers_terminal => {
                    live.submission.as_ref().map(|value| value.expires)
                }
                _ => None,
            })
            .min()
            .map(tokio::time::Instant::from_std);
        (expiration.is_some(), expiration)
    }

    /// Drops the entries seen longer ago than `CACHE_LIFETIME`, handing an answer one of them
    /// still carried to the settling task, and offers the terminal beside each answer sent
    /// `MAX_RESULT_SECONDS` ago.
    fn prune(&mut self) {
        let now = Instant::now();
        let hand = &self.carrier_ended;
        self.live.retain(|_, live| {
            let keep = now - live.seen <= CACHE_LIFETIME;
            if !keep
                && live.form.state == QuestionState::Submitting
                && live.submission.is_some()
                && let Some(hand) = hand
            {
                hand(&live.thread, &live.form.request);
            }
            keep
        });
        for live in self.live.values_mut() {
            if live.form.state == QuestionState::Submitting
                && live
                    .submission
                    .as_ref()
                    .is_some_and(|value| value.expires <= now)
            {
                live.form.offers_terminal = true;
            }
        }
    }
}

struct Live {
    thread: String,
    server_request_id: Value,
    form: QuestionForm,
    seen: Instant,
    submission: Option<Submission>,
}

struct Submission {
    expires: Instant,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserInputRequest {
    thread_id: String,
    turn_id: String,
    item_id: String,
    is_blocking: bool,
    questions: Vec<ToolQuestion>,
}

fn valid_server_request_id(value: &Value) -> bool {
    value.as_i64().is_some() || value.as_str().is_some_and(|id| visible(id, 256, false))
}
