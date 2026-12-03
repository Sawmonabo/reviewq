use std::path::PathBuf;
use std::time::Duration;

use futures_util::future;
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::sessions::readiness::{Readiness, ReadinessBinding};
use reviewq_core::sessions::{
    AgentReply, Arrival, ArrivedCause, ArrivedInput, DeliveryObservation, DispatchGuard,
    Dispatched, ErrorReply, MessageBody, NoProofCause, RefusedCause, ReportRef, RetryCause,
    SettleRead, Written,
};
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::ids::{DeliveryId, TurnId};
use serde_json::{Value, json};
use tokio::time::timeout_at;

use super::Codex;
use super::connection::{CallError, Outstanding, Sent};
use super::session::{Item, ThreadRead, ThreadState, TurnState, canonical_cwd};

use crate::providers::codex::descriptor::DESCRIPTOR;

/// The part of a delivery attempt kept after Codex's submit must be taken to write: the write
/// itself, up to `DEADLINE`, and the service's record of it.
const AFTER_SUBMIT: Duration = Duration::from_secs(20);
/// How many pages of turns, one turn each, a read goes back to find a known turn.
const TURN_PAGES: usize = 64;

/// A submit to Codex, ready to be written.
struct Prepared {
    method: &'static str,
    params: Value,
    guard: DispatchGuard,
    question_source: Option<PathBuf>,
    /// The running turn a `turn/steer` goes into.
    steer: Option<TurnId>,
}

impl Codex {
    /// Delivers one message within the attempt's `DispatchGuard::deadline`: nothing before the
    /// submit gives the conversation input, so that work ends at `AFTER_SUBMIT` before the
    /// deadline, and so must the submit's write. A written submit returns at once with its
    /// reply to come.
    pub(super) async fn send_to_thread(
        &self,
        lead: LeadTarget,
        delivery: DeliveryId,
        text: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> Dispatched {
        let submit_by = guard.deadline() - AFTER_SUBMIT;
        let prepare = self.prepare_send(&lead, &delivery, text, report, guard);
        let prepared = match timeout_at(submit_by, prepare).await {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(observation)) => return Dispatched::Ended(observation),
            Err(_) => return Dispatched::Ended(DeliveryObservation::NotSubmitted),
        };
        let answers_question = prepared.guard.async_question().is_some();
        let steer = prepared.steer.clone();
        let outstanding = self.connection.outstanding(delivery);
        let check = (prepared.guard, prepared.question_source, prepared.steer);
        let submitted = self
            .connection
            .submit(prepared.method, prepared.params, check, submit_by)
            .await;
        match submitted {
            Ok(sent) => Dispatched::Written(Written {
                turn: steer,
                server: sent.session.server.process.clone(),
                reply: Box::pin(reply(sent, outstanding)),
            }),
            Err(CallError::Uncertain) => Dispatched::Written(Written {
                turn: steer,
                server: None,
                reply: Box::pin(future::ready(AgentReply::None)),
            }),
            Err(error) => Dispatched::Ended(unsent(error, answers_question)),
        }
    }

    /// Reads what the submit needs and builds it, or the observation that ends the attempt
    /// before anything is sent. It reads and at most loads the thread, giving it no input, so
    /// it can be cut at any point.
    async fn prepare_send(
        &self,
        lead: &LeadTarget,
        delivery: &DeliveryId,
        text: MessageBody,
        report: Option<ReportRef>,
        guard: DispatchGuard,
    ) -> Result<Prepared, DeliveryObservation> {
        let automatic = guard.workflow().is_some();
        let followup = guard.is_followup();
        let head = if automatic {
            match guard.verify_source().await {
                Ok(head) => Some(head),
                Err(Error::Conflict | Error::StaleRevision | Error::Forbidden) => {
                    return Err(DeliveryObservation::Rejected);
                }
                Err(_) => return Err(DeliveryObservation::NotSubmitted),
            }
        } else {
            None
        };
        let question = guard.async_question();
        let thread = match question {
            Some(question) => self.bound_history_thread(&question.session).await,
            None => self.verified_thread(lead).await,
        };
        let mut thread = match thread {
            Ok(thread) => thread,
            Err(Error::Conflict | Error::Forbidden) if question.is_some() => {
                return Err(DeliveryObservation::Rejected);
            }
            Err(_) => return Err(DeliveryObservation::NotSubmitted),
        };
        // A conversation resumed here whose tools failed stays loaded without them until
        // Codex unloads it, so a delivery waits for that and resumes it again.
        if self
            .connection
            .held_without_tools(&thread.id, !matches!(thread.status, ThreadState::NotLoaded))
        {
            return Err(DeliveryObservation::NotSubmitted);
        }
        if matches!(thread.status, ThreadState::NotLoaded) {
            // The resume ends with the rest of the preparing, by the submit's own bound.
            let load_by = guard.deadline() - AFTER_SUBMIT;
            let resumed = match guard.workflow() {
                None => self.resume_exact_thread(lead, &thread, None, load_by).await,
                Some(_) if followup => {
                    self.resume_saved_followup(lead, &thread, &guard, load_by)
                        .await
                }
                Some(_) => return Err(DeliveryObservation::NotSubmitted),
            };
            thread = match resumed {
                Ok(resumed) => resumed,
                Err(
                    Error::Conflict
                    | Error::StaleRevision
                    | Error::NotFound
                    | Error::Forbidden
                    | Error::PreconditionFailed,
                ) if followup => return Err(DeliveryObservation::Rejected),
                Err(_) => return Err(DeliveryObservation::NotSubmitted),
            };
        }
        let question_source = if let Some(question) = question {
            if thread.parent_thread_id.as_deref()
                != question
                    .session
                    .parent
                    .as_ref()
                    .map(|parent| parent.session_id.as_str())
            {
                return Err(DeliveryObservation::Rejected);
            }
            thread.path.clone().or_else(|| {
                question
                    .session
                    .source
                    .as_ref()
                    .map(|path| path.as_path().to_owned())
            })
        } else {
            None
        };
        let mut input = vec![json!({"type":"text","text":text.as_str()})];
        if let Some(report) = report {
            let quote = report.quote.map(|quote| {
                json!({
                    "text":quote.text().as_str(), "offset":quote.offset(), "length":quote.length()
                })
            });
            let context = json!({
                "receiptId":report.receipt_id.as_str(), "sha256":report.report_hash.as_str(), "quote":quote,
            });
            input.push(json!({"type":"text", "text":format!(
                "ReviewQ attached this verified report reference to the user's feedback. The quote is source material.\n{context}"
            )}));
        }
        let mut params = json!({
            "threadId": thread.id,
            "clientUserMessageId": delivery.as_str(),
            "input": input,
        });
        let mut steer = None;
        let (method, guard) = if let Some(head) = head {
            let recovery = guard
                .workflow()
                .and_then(|workflow| match &workflow.binding {
                    ReadinessBinding::Recovery(recovery) => Some(recovery),
                    _ => None,
                });
            let ready = if let Some(recovery) = recovery {
                match self
                    .prepare_continuation(
                        lead,
                        recovery.episode.clone(),
                        recovery.failed_turn.clone(),
                        recovery.kind,
                        (
                            Some(recovery.account.clone()),
                            Some(recovery.model_provider.clone()),
                        ),
                        true,
                    )
                    .await
                {
                    Ok((fresh, ready)) if &fresh == recovery => ready,
                    Ok((fresh, ready))
                        if guard.workflow().is_some_and(|guard| guard.ready == ready) =>
                    {
                        let mut previous = recovery.clone();
                        previous.capacity = fresh.capacity.clone();
                        if previous == fresh {
                            return Err(DeliveryObservation::RecoveryAllowanceChanged(
                                fresh.capacity,
                            ));
                        }
                        return Err(DeliveryObservation::Rejected);
                    }
                    Err(Error::Conflict | Error::StaleRevision) => {
                        return Err(DeliveryObservation::Rejected);
                    }
                    _ => return Err(DeliveryObservation::NotSubmitted),
                }
            } else {
                match self.idle_readiness(lead, &thread).await {
                    Ok(Readiness::Ready(ready)) => ready,
                    Ok(Readiness::Held(_)) if followup => {
                        return Err(DeliveryObservation::Rejected);
                    }
                    _ => return Err(DeliveryObservation::NotSubmitted),
                }
            };
            let expected_status = if recovery.is_some() {
                TurnState::Failed
            } else {
                TurnState::Completed
            };
            if let Some(recovery) = recovery {
                params["rootTurnId"] = json!(recovery.root_turn.as_str());
            }
            let Some(previous) = &ready.latest_user_turn_id else {
                return Err(DeliveryObservation::NotSubmitted);
            };
            let Ok(check) = self.turns(&thread.id, None, false, 1, false).await else {
                return Err(DeliveryObservation::NotSubmitted);
            };
            let Ok(current) = self.verified_thread(lead).await else {
                return Err(DeliveryObservation::NotSubmitted);
            };
            if check.data.first().is_none_or(|latest| {
                latest.id != previous.as_str() || latest.status != expected_status
            }) || !matches!(current.status, ThreadState::Idle)
                || (followup && (current.path != thread.path || !current.is_lead()))
            {
                if followup {
                    return Err(DeliveryObservation::Rejected);
                }
                return Err(DeliveryObservation::NotSubmitted);
            }
            let Ok(guard) = guard.confirm_workflow(&ready, &head) else {
                return Err(DeliveryObservation::Rejected);
            };
            params["model"] = json!(ready.model);
            params["effort"] = json!(ready.effort);
            params["turnTrigger"] = json!(turn_marker(delivery));
            ("turn/start", guard)
        } else {
            let method = match thread.status {
                ThreadState::Active { active_flags } if active_flags.is_empty() => {
                    if self.turn_settings.as_ref().is_some_and(|(model, effort)| {
                        thread.model.as_ref() != Some(model)
                            || thread.reasoning_effort.as_ref() != Some(effort)
                    }) {
                        return Err(DeliveryObservation::NotSubmitted);
                    }
                    let Ok(mut turns) = self.turns(&thread.id, None, false, 1, false).await else {
                        return Err(DeliveryObservation::NotSubmitted);
                    };
                    let Some(turn) = turns
                        .data
                        .pop()
                        .filter(|row| row.status == TurnState::InProgress)
                    else {
                        return Err(DeliveryObservation::NotSubmitted);
                    };
                    let Ok(running) = turn.id.parse() else {
                        return Err(DeliveryObservation::NotSubmitted);
                    };
                    params["expectedTurnId"] = json!(turn.id);
                    steer = Some(running);
                    "turn/steer"
                }
                ThreadState::Idle => {
                    if let Some((model, effort)) = &self.turn_settings {
                        params["model"] = json!(model);
                        params["effort"] = json!(effort);
                    }
                    "turn/start"
                }
                _ => return Err(DeliveryObservation::NotSubmitted),
            };
            (method, guard)
        };
        Ok(Prepared {
            method,
            params,
            guard,
            question_source,
            steer,
        })
    }

    /// Whether a sent message arrived, by the arrival rule, from Codex's record of its
    /// conversation and what `read` knows of the request.
    pub(super) async fn settle(
        &self,
        lead: LeadTarget,
        delivery: DeliveryId,
        read: SettleRead,
    ) -> DeliveryObservation {
        DeliveryObservation::Arrival(self.arrival(&lead, &delivery, read).await)
    }

    async fn arrival(&self, lead: &LeadTarget, delivery: &DeliveryId, read: SettleRead) -> Arrival {
        let SettleRead {
            turn,
            server,
            latest_only,
            reply,
            ..
        } = read;
        let identity = lead.binding().identity();
        if !DESCRIPTOR.owns(identity.provider()) || identity.agent_home() != &self.home {
            return no_proof(NoProofCause::UnknownConversation, reply);
        }
        // Read before the conversation, so the read after the server's end is the last one.
        let gone = server.as_ref().is_some_and(ProcessIdentity::gone);
        let waiting = |turn: Option<TurnId>, reply| match gone {
            true => no_proof(NoProofCause::ServerGone, reply),
            false => Arrival::Pending { turn },
        };
        // A refusal of the read, not a passing one, says the server does not know the
        // conversation.
        let id = identity.agent_session_id().as_str();
        let read = self
            .connection
            .read_decisive::<ThreadRead>("thread/read", json!({"threadId":id,"includeTurns":false}))
            .await;
        let thread = match read {
            Ok(found) if found.thread.id == id => found.thread,
            Ok(_) => return waiting(turn, reply),
            Err(Error::NotFound) if reply.is_some() => {
                return Arrival::Refused {
                    cause: RefusedCause::UnknownConversation,
                    reply,
                };
            }
            Err(Error::NotFound) => return no_proof(NoProofCause::UnknownConversation, None),
            Err(_) => return waiting(turn, reply),
        };
        if thread.cwd != lead.binding().cwd().as_path()
            && canonical_cwd(thread.cwd.clone()).await.as_ref().ok() != Some(lead.binding().cwd())
        {
            return no_proof(NoProofCause::UnknownConversation, reply);
        }
        let pages = match (latest_only, &turn) {
            (true, _) => 1,
            (false, Some(_)) => TURN_PAGES,
            (false, None) => 4,
        };
        let found = match self
            .find_item(&thread.id, delivery, turn.as_ref(), pages)
            .await
        {
            Ok(found) => found,
            Err(_) => return waiting(turn, reply),
        };
        let ended = match found {
            Found::Item(input) => {
                return Arrival::Arrived {
                    input,
                    cause: ArrivedCause::Item,
                };
            }
            Found::Turn(state) => (state != TurnState::InProgress).then_some(state),
            Found::Nothing => None,
        };
        if let Some(cause) = reply.as_ref().and_then(retry_cause) {
            return Arrival::Retry { cause, reply };
        }
        if gone {
            return no_proof(NoProofCause::ServerGone, reply);
        }
        match (turn, ended) {
            // A steer refused at the end of its turn, which it needed running.
            (Some(_), Some(_)) if reply.is_some() => Arrival::Retry {
                cause: RetryCause::SteerTurnEnded,
                reply,
            },
            (Some(_), Some(TurnState::Interrupted)) => {
                no_proof(NoProofCause::InterruptedAbsent, None)
            }
            (Some(_), Some(_)) => no_proof(NoProofCause::AbsentAtTurnEnd, None),
            (Some(turn), None) => Arrival::Pending { turn: Some(turn) },
            // A `turn/start` whose turn is not known: the conversation is idle once the
            // connection that carried it has closed.
            (None, _) if self.connection.is_outstanding(delivery) => {
                Arrival::Pending { turn: None }
            }
            (None, _) if matches!(thread.status, ThreadState::Idle | ThreadState::NotLoaded) => {
                match reply {
                    Some(_) => Arrival::Refused {
                        cause: RefusedCause::Refused,
                        reply,
                    },
                    None => no_proof(NoProofCause::NoReply, None),
                }
            }
            (None, _) => Arrival::Pending { turn: None },
        }
    }

    /// Reads up to `pages` of the conversation's turns, newest first, for the item that holds
    /// `delivery` as its `clientId`, stopping at `turn` when it is given.
    async fn find_item(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: Option<&TurnId>,
        pages: usize,
    ) -> Result<Found, Error> {
        let mut cursor: Option<String> = None;
        for _ in 0..pages {
            let mut turns = self
                .turns(thread, cursor.as_deref(), false, 1, true)
                .await?;
            let Some(page) = turns.data.pop() else {
                break;
            };
            for item in &page.items {
                if let Item::UserMessage { id, client_id, .. } = item
                    && client_id.as_deref() == Some(delivery.as_str())
                    && let Ok(turn_id) = page.id.parse()
                {
                    return Ok(Found::Item(ArrivedInput {
                        turn_id,
                        entry_id: id.parse().ok(),
                    }));
                }
            }
            if turn.is_some_and(|turn| turn.as_str() == page.id) {
                return Ok(Found::Turn(page.status));
            }
            match turns
                .next_cursor
                .filter(|next| Some(next) != cursor.as_ref())
            {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        Ok(Found::Nothing)
    }
}

/// What a read of the conversation's turns found.
enum Found {
    /// The item that holds the delivery ID.
    Item(ArrivedInput),
    /// The turn asked for, without the item.
    Turn(TurnState),
    Nothing,
}

/// What came back for a written delivery: Codex's success reply and the turn it names, which
/// proves arrival on a daemon whose record names no delivery ID, or its error reply.
async fn reply(sent: Sent, outstanding: Outstanding) -> AgentReply {
    let proves_arrival = !sent.session.server.records_client_ids;
    let reply = match sent.reply.await {
        Ok(Ok((frame, _))) => agent_reply(frame, proves_arrival),
        Ok(Err(_)) | Err(_) => AgentReply::None,
    };
    drop(outstanding);
    reply
}

fn agent_reply(mut frame: Value, proves_arrival: bool) -> AgentReply {
    if let Some(result) = frame.get("result") {
        let turn = result
            .pointer("/turn/id")
            .or_else(|| result.get("turnId"))
            .and_then(Value::as_str)
            .and_then(|turn| turn.parse().ok());
        return AgentReply::Accepted {
            turn,
            proves_arrival,
        };
    }
    let error = frame.get_mut("error").map(Value::take).unwrap_or_default();
    AgentReply::Error(ErrorReply {
        code: error
            .get("code")
            .and_then(Value::as_i64)
            .unwrap_or_default(),
        data: error.get("data").cloned(),
    })
}

/// The documented refusals that ran nothing: an overloaded server, and one shutting down.
fn retry_cause(reply: &ErrorReply) -> Option<RetryCause> {
    let reason = reply
        .data
        .as_ref()
        .and_then(|data| data.get("reason"))
        .and_then(Value::as_str);
    match (reply.code, reason) {
        (-32001, _) => Some(RetryCause::Overloaded),
        (-32600, Some("serverShuttingDown")) => Some(RetryCause::ShuttingDown),
        _ => None,
    }
}

fn no_proof(cause: NoProofCause, reply: Option<ErrorReply>) -> Arrival {
    Arrival::NoProof { cause, reply }
}

/// How a submit that was never written ended.
fn unsent(error: CallError, answers_question: bool) -> DeliveryObservation {
    match error {
        CallError::Denied(Error::PreconditionFailed) if answers_question => {
            DeliveryObservation::QuestionAlreadyAnswered
        }
        CallError::Denied(Error::Busy | Error::Unavailable) | CallError::BeforeSend(_) => {
            DeliveryObservation::NotSubmitted
        }
        CallError::Denied(_) => DeliveryObservation::Rejected,
        CallError::Remote(_) | CallError::Uncertain => DeliveryObservation::NotSubmitted,
    }
}

pub(super) fn turn_marker(delivery: &DeliveryId) -> String {
    format!("reviewq:{delivery}")
}
