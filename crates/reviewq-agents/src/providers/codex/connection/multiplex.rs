//! The loop that owns one daemon session's socket. It writes the requests callers queue,
//! hands each reply frame to its caller and every other frame to the question and live
//! caches. A request with a guard is checked beside that work, never in its way: a check reads
//! the store or a transcript and waits its turn there, while the loop keeps reading frames and
//! taking plain requests, and the request is written the moment its check passes. A request
//! is written only by its `write_by` and only while its caller has not withdrawn it. A
//! delivery's reply has no deadline: its entry stays until the reply or the session's end.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::FuturesUnordered;
use reviewq_core::Error;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use super::super::live_transcript::signals::Live;
use super::super::questions::live::Questions;
use super::frame::{Ended, receive_frame, send};
use super::queue::{AnswerRequest, Guarded, Inbox, Rpc};
use super::{
    AnswerError, CHECK_LIMIT, CallError, DEADLINE, Effect, IDLE_TIME, PLAIN_LIMIT, Pending, Reply,
    Served, Socket,
};

/// The request that opened a session.
pub(super) enum First {
    Plain(Rpc),
    Guarded(Box<(Rpc, Effect)>),
}

impl First {
    pub(super) fn reply(&self) -> &oneshot::Sender<Result<Reply, CallError>> {
        match self {
            Self::Plain(request) => &request.reply,
            Self::Guarded(guarded) => &guarded.0.reply,
        }
    }

    pub(super) fn into_reply(self) -> oneshot::Sender<Result<Reply, CallError>> {
        match self {
            Self::Plain(request) => request.reply,
            Self::Guarded(guarded) => guarded.0.reply,
        }
    }
}

/// How a guard check ended.
enum Outcome {
    Passed,
    Refused(Error),
    /// The request's `write_by` came first.
    Late,
    /// Its caller stopped waiting, so its place is free and nothing is written.
    Gone,
}

/// A request whose check ended, without its guard.
enum Checked {
    Rpc(Rpc),
    Answer(Box<AnswerRequest>),
}

/// One guard check in flight. It owns its request, so a loop that ends first drops it, and
/// its caller, whose request was never taken for a write, reads that nothing was sent.
type Check<'a> = BoxFuture<'a, (Checked, Outcome)>;

/// The loop's state for one daemon session.
struct Work<'a> {
    socket: &'a mut Socket,
    questions: &'a Mutex<Questions>,
    session: &'a Arc<Served>,
    id: &'a mut u64,
    /// Written requests waiting for their reply, by request ID, each until `DEADLINE` after
    /// it was written, or a delivery until its reply.
    pending: HashMap<u64, Pending>,
    checks: FuturesUnordered<Check<'a>>,
}

impl<'a> Work<'a> {
    async fn serve(&mut self, inbox: &mut Inbox, live: &Live) {
        let session = self.session;
        let mut last_activity = Instant::now();
        loop {
            // A request whose caller is gone needs no reply and holds no place.
            self.pending.retain(|_, item| !item.reply.is_closed());
            let (question_active, question_deadline) = self
                .questions
                .lock()
                .ok()
                .map(|mut cache| cache.next())
                .unwrap_or((false, None));
            let next_deadline = self
                .pending
                .values()
                .filter_map(|item| item.deadline)
                .min()
                .or_else(|| (!question_active).then_some(last_activity + IDLE_TIME));
            let wake = match (next_deadline, question_deadline) {
                (Some(left), Some(right)) => left.min(right),
                (Some(value), None) | (None, Some(value)) => value,
                (None, None) => last_activity + IDLE_TIME,
            };
            // Plain and guarded requests have places of their own, so checks that wait long
            // never keep a plain request from being taken. A guarded request holds its place
            // from its check until its reply, and a delivery only until it is written.
            let plain = self.pending.values().filter(|item| item.plain).count();
            let checked = self
                .pending
                .values()
                .filter(|item| !item.plain && item.deadline.is_some())
                .count();
            let plain_room = plain < PLAIN_LIMIT;
            let check_room = self.checks.len() + checked < CHECK_LIMIT;
            let checking = !self.checks.is_empty();
            tokio::select! {
                request = inbox.plain.recv(), if plain_room => {
                    last_activity = Instant::now();
                    let Some(request) = request else { break };
                    if self.write(request, true).await.is_err() { break; }
                }
                request = inbox.guarded.recv(), if check_room => {
                    last_activity = Instant::now();
                    let Some(request) = request else { break };
                    self.take(request);
                }
                Some((request, outcome)) = self.checks.next(), if checking => {
                    last_activity = Instant::now();
                    if self.checked(request, outcome).await.is_err() { break; }
                }
                event = receive_frame(self.socket) => {
                    last_activity = Instant::now();
                    match event {
                        Ok(Some(frame)) if frame.get("method").is_some() => {
                            if let Ok(mut cache) = self.questions.lock() { cache.frames(&frame); }
                            live.frame(&frame);
                            session.tools.frame(&frame);
                        }
                        Ok(Some(frame)) => {
                            if let Some(id) = frame.get("id").and_then(Value::as_u64)
                                && let Some(active) = self.pending.remove(&id) {
                                let _ = active.reply.send(Ok((frame, session.clone())));
                            }
                        }
                        Ok(None) => (),
                        Err(ended) => {
                            // The frame was dropped unread, so whose reply it was is not
                            // known: each request that asked is told, and `end` answers
                            // the rest.
                            if ended == Ended::TooLarge {
                                for (_, item) in self.pending.extract_if(|_, item| item.told) {
                                    let _ = item
                                        .reply
                                        .send(Err(CallError::Remote(Error::PayloadTooLarge)));
                                }
                            }
                            break;
                        }
                    }
                }
                () = sleep_until(wake) => {
                    let now = Instant::now();
                    self.pending
                        .retain(|_, item| item.deadline.is_none_or(|deadline| deadline > now));
                    if self.pending.is_empty() && self.checks.is_empty() && !question_active
                        && now >= last_activity + IDLE_TIME
                    {
                        if !live.active() { break; }
                        last_activity = now;
                    }
                }
            }
        }
    }

    /// Starts the check of one guarded request or answer. The check ends at the request's
    /// `write_by`, or as soon as its caller stops waiting.
    fn take(&mut self, request: Guarded) {
        let questions = self.questions;
        let server = self.session.server.process.clone();
        let check: Check<'a> = match request {
            Guarded::Rpc(mut request, guard) => Box::pin(async move {
                let write_by = request.write_by;
                let outcome = tokio::select! {
                    () = request.reply.closed() => Outcome::Gone,
                    checked = timeout_at(write_by, guard.check(questions, server)) => {
                        outcome(checked)
                    }
                };
                (Checked::Rpc(request), outcome)
            }),
            Guarded::Answer(mut request) => Box::pin(async move {
                let AnswerRequest {
                    answer,
                    reply,
                    write_by,
                    ..
                } = &mut request;
                let outcome = tokio::select! {
                    () = reply.closed() => Outcome::Gone,
                    checked = timeout_at(*write_by, answer.check()) => outcome(checked),
                };
                (Checked::Answer(Box::new(request)), outcome)
            }),
        };
        self.checks.push(check);
    }

    /// Finishes a request once its check ended: writes it when the check passed, and
    /// otherwise tells its caller that nothing was sent, `Denied` when the guard refused and
    /// `BeforeSend` with `Busy` when its `write_by` came first.
    async fn checked(&mut self, request: Checked, outcome: Outcome) -> Result<(), ()> {
        match (request, outcome) {
            (_, Outcome::Gone) => Ok(()),
            (Checked::Rpc(request), Outcome::Passed) => self.write(request, false).await,
            (Checked::Rpc(request), Outcome::Refused(error)) => {
                let _ = request.reply.send(Err(CallError::Denied(error)));
                Ok(())
            }
            (Checked::Rpc(request), Outcome::Late) => {
                let _ = request.reply.send(Err(CallError::BeforeSend(Error::Busy)));
                Ok(())
            }
            (Checked::Answer(answer), Outcome::Passed) => self.answer(*answer).await,
            (Checked::Answer(answer), _) => {
                let _ = answer.reply.send(Err(AnswerError::BeforeSend));
                Ok(())
            }
        }
    }

    /// Writes `request` and waits for its reply until `DEADLINE` after the write, or a
    /// delivery until its reply, unless its `write_by` passed or its caller withdrew it.
    /// `plain` says whether it holds one of the plain places. `Err` when the write failed,
    /// which leaves the request `Uncertain` and ends the session.
    async fn write(&mut self, mut request: Rpc, plain: bool) -> Result<(), ()> {
        if Instant::now() >= request.write_by {
            let _ = request.reply.send(Err(CallError::BeforeSend(Error::Busy)));
            return Ok(());
        }
        // The one step that decides a write: a caller that withdrew first, or whose future
        // was dropped, keeps its request unwritten.
        if !request.state.write() {
            return Ok(());
        }
        let delivery = request
            .wrote
            .take()
            .map(|wrote| wrote.send(self.session.clone()));
        *self.id = self.id.wrapping_add(1).max(2);
        let id = *self.id;
        let wire = json!({"id": id, "method": request.method, "params": request.params});
        if !matches!(timeout(DEADLINE, send(self.socket, wire)).await, Ok(Ok(()))) {
            let _ = request.reply.send(Err(CallError::Uncertain));
            return Err(());
        }
        self.pending.insert(
            id,
            Pending {
                reply: request.reply,
                deadline: delivery.is_none().then(|| Instant::now() + DEADLINE),
                plain,
                told: request.told,
            },
        );
        Ok(())
    }

    /// Sends an answer whose check passed, when the question cache still has the question
    /// open for it, its `write_by` has not passed and its caller has not withdrawn it. `Err`
    /// when the write failed, which ends the session.
    async fn answer(&mut self, request: AnswerRequest) -> Result<(), ()> {
        let AnswerRequest {
            answer,
            form,
            write_by,
            state,
            reply,
        } = request;
        if Instant::now() >= write_by {
            let _ = reply.send(Err(AnswerError::BeforeSend));
            return Ok(());
        }
        if !state.write() {
            return Ok(());
        }
        let prepared = self
            .questions
            .lock()
            .map_err(|_| Error::Internal)
            .and_then(|mut cache| cache.prepare(answer, form));
        let result = match prepared {
            Ok((form, Some(outbound))) => {
                // A write that began may have reached the daemon: the answer is submitting,
                // and this session's end hands it to the settling task.
                if !matches!(
                    timeout(DEADLINE, send(self.socket, outbound)).await,
                    Ok(Ok(()))
                ) {
                    let _ = reply.send(Ok(form));
                    return Err(());
                }
                Ok(form)
            }
            Ok((form, None)) => Ok(form),
            Err(_) => Err(AnswerError::BeforeSend),
        };
        let _ = reply.send(result);
        Ok(())
    }

    /// Answers every written request whose reply did not come as `Uncertain`. A request
    /// still being checked is dropped with its check, unwritten, which its caller reads as
    /// `BeforeSend`.
    fn end(self) {
        for (_, item) in self.pending {
            let _ = item.reply.send(Err(CallError::Uncertain));
        }
    }
}

/// Serves one daemon session from its `first` request until the socket fails, every
/// `Connection` is gone, or it has been idle for `IDLE_TIME` with nothing live. Every request
/// it took is answered: one still waiting for its reply as `Uncertain`, and one never written
/// as `BeforeSend`.
pub(super) async fn run(
    socket: &mut Socket,
    first: First,
    inbox: &mut Inbox,
    questions: &Mutex<Questions>,
    live: &Live,
    session: &Arc<Served>,
    id: &mut u64,
) {
    let mut work = Work {
        socket,
        questions,
        session,
        id,
        pending: HashMap::new(),
        checks: FuturesUnordered::new(),
    };
    let opened = match first {
        First::Plain(request) => work.write(request, true).await,
        First::Guarded(guarded) => {
            let (request, guard) = *guarded;
            work.take(Guarded::Rpc(request, guard));
            Ok(())
        }
    };
    if opened.is_ok() {
        work.serve(inbox, live).await;
    }
    work.end();
}

fn outcome(checked: Result<Result<(), Error>, tokio::time::error::Elapsed>) -> Outcome {
    match checked {
        Ok(Ok(())) => Outcome::Passed,
        Ok(Err(error)) => Outcome::Refused(error),
        Err(_) => Outcome::Late,
    }
}
