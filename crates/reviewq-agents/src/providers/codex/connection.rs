use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::launch::LaunchProgress;
use reviewq_core::sessions::{
    DispatchGuard, FollowupResume, QuestionAnswer, QuestionForm, WrittenTo,
};
use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::ids::{AgentSessionId, DeliveryId, TurnId};
use reviewq_protocol::tools::deadlines::LONG;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::WebSocketStream;

use self::daemon::Daemon;
pub(super) use self::daemon::home_owner;
use self::frame::{receive_frame, send};
use self::queue::{AnswerRequest, Guarded, Inbox, RequestWrite, Rpc, Withdraw, answer_by};
pub(super) use self::reach::Reach;
pub(super) use self::served::{Reply, Served, Server};
pub(super) use self::tool_startups::Tools;

use super::UNUSABLE;
use super::live_transcript::signals::Live;
use super::questions::live::Questions;

mod daemon;
mod frame;
mod loads;
mod multiplex;
mod queue;
mod reach;
mod served;
mod tool_startups;

#[cfg(test)]
mod tests;

/// How many plain requests, those without a guard, may wait for their reply at once. Guarded
/// requests have `CHECK_LIMIT` places of their own, so at most `PLAIN_LIMIT + CHECK_LIMIT`
/// written requests wait for a reply at once.
const PLAIN_LIMIT: usize = 8;
pub(super) const FRAME_LIMIT: usize = 2 * 1024 * 1024;
/// The JSON-RPC error code of a reply to a method the server does not have.
const METHOD_NOT_FOUND: i64 = -32601;
/// How long a written request waits for its reply, and how long one write may take. A
/// delivery's reply has no deadline: it is held until it comes or the connection ends.
const DEADLINE: Duration = Duration::from_secs(5);
/// How many guarded requests and answers may be in the loop at once, from their check to
/// their reply. One whose caller is gone gives its place up at once. While every place is
/// taken, a guarded request waits for one until its `write_by`, and plain requests are still
/// taken and written.
const CHECK_LIMIT: usize = 16;
const IDLE_TIME: Duration = Duration::from_secs(60);
/// How long a request that waits in line may wait for its place: without a deadline in
/// practice. The loop answers every request it takes within two `DEADLINE`s, sent or unsent,
/// connected or not, so the wait ends while the loop runs; a day only keeps the timer finite.
pub(super) const IN_LINE: Duration = Duration::from_secs(24 * 60 * 60);

pub(super) struct Connection {
    plain: mpsc::Sender<Rpc>,
    guarded: mpsc::Sender<Guarded>,
    questions: Arc<Mutex<Questions>>,
    pub(super) live: Arc<Live>,
    reach: Arc<Mutex<Reach>>,
    served: Arc<Mutex<Option<Arc<Served>>>>,
    loads: loads::Loads,
    /// The deliveries whose request may be written and whose reply has not come yet.
    outstanding: Arc<Mutex<HashSet<DeliveryId>>>,
}

/// A delivery written to the daemon, with its reply to come and the session that holds it.
pub(super) struct Sent {
    pub(super) reply: oneshot::Receiver<Result<Reply, CallError>>,
    pub(super) session: Arc<Served>,
}

/// A delivery counted as outstanding until this is dropped with its reply's wait.
pub(super) struct Outstanding {
    set: Arc<Mutex<HashSet<DeliveryId>>>,
    delivery: DeliveryId,
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        if let Ok(mut set) = self.set.lock() {
            set.remove(&self.delivery);
        }
    }
}

impl Connection {
    pub(super) fn new(executable: PathBuf, home: PathBuf, owner: u32) -> Self {
        let (plain, plain_commands) = mpsc::channel(PLAIN_LIMIT);
        let (guarded, guarded_commands) = mpsc::channel(CHECK_LIMIT);
        let daemon = Daemon {
            executable,
            home,
            owner,
        };
        let questions = Arc::new(Mutex::new(Questions::default()));
        let live = Arc::new(Live::default());
        let reach = Arc::new(Mutex::new(Reach::Unknown));
        let served = Arc::new(Mutex::new(None));
        tokio::spawn(daemon.run(
            Inbox {
                plain: plain_commands,
                guarded: guarded_commands,
            },
            questions.clone(),
            live.clone(),
            reach.clone(),
            served.clone(),
        ));
        Self {
            plain,
            guarded,
            questions,
            live,
            reach,
            served,
            loads: loads::Loads::default(),
            outstanding: Arc::default(),
        }
    }

    /// Counts `delivery` as outstanding until the hold is dropped.
    pub(super) fn outstanding(&self, delivery: DeliveryId) -> Outstanding {
        if let Ok(mut set) = self.outstanding.lock() {
            set.insert(delivery.clone());
        }
        Outstanding {
            set: self.outstanding.clone(),
            delivery,
        }
    }

    /// Whether a request for `delivery` may be written with its reply still to come here.
    pub(super) fn is_outstanding(&self, delivery: &DeliveryId) -> bool {
        self.outstanding
            .lock()
            .map_or(true, |set| set.contains(delivery))
    }

    pub(super) fn reach(&self) -> Reach {
        self.reach.lock().map_or(Reach::Unknown, |reach| *reach)
    }

    /// The daemon session the connection holds now, if any.
    pub(super) fn served(&self) -> Option<Arc<Served>> {
        self.served.lock().ok().and_then(|served| served.clone())
    }

    /// Names where an answer goes whose carrier ended: `hand` takes the conversation and the
    /// question's request.
    pub(super) fn on_carrier_end(&self, hand: super::questions::live::CarrierEnded) {
        if let Ok(mut questions) = self.questions.lock() {
            questions.on_carrier_end(hand);
        }
    }

    pub(super) fn questions(
        &self,
        thread: &str,
        request: Option<&str>,
    ) -> Result<Vec<QuestionForm>, Error> {
        Ok(self
            .questions
            .lock()
            .map_err(|_| Error::Internal)?
            .list(thread, request))
    }

    /// Holds a place in the queue of guarded requests for one answer, waiting its turn while a
    /// burst fills it. The answer must be written by `write_by`, this wait, its reservation
    /// and its check included. Taken before the answer is reserved, so a queue that stays full
    /// refuses the answer as `Busy` with nothing reserved and nothing to settle.
    pub(super) async fn answer_slot(&self, write_by: Instant) -> Result<AnswerSlot, Error> {
        match timeout_at(write_by, self.guarded.clone().reserve_owned()).await {
            Ok(Ok(permit)) => Ok(AnswerSlot { permit, write_by }),
            Ok(Err(_)) => Err(Error::Unavailable),
            Err(_) => Err(Error::Busy),
        }
    }

    /// Sends one request and returns its raw reply frame with the daemon session that
    /// answered it, for a caller that reads the error itself or needs that session.
    pub(super) async fn request(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<Reply, Error> {
        self.round_trip(method, params, None, None)
            .await
            .map_err(CallError::app)
    }

    /// Sends one request and reads its result as `T`. It must be written by `write_by`, by
    /// default `LONG` from now; a request that waits for its place in line however
    /// long that takes, such as a catalogue read for a launch or its preview, passes
    /// `IN_LINE` from now, so it is never answered `Busy` for waiting.
    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        write_by: Option<Instant>,
    ) -> Result<T, Error> {
        let (frame, _) = self
            .round_trip(method, params, None, write_by)
            .await
            .map_err(CallError::app)?;
        serde_json::from_value(rpc_result(frame)?).map_err(|_| Error::Unavailable)
    }

    /// Like `read`, for a read whose refusal decides something: an overloaded or draining daemon
    /// answers `Busy` or `Unavailable`, a passing failure, never the `NotFound` of a refusal.
    pub(super) async fn read_decisive<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, Error> {
        let (frame, _) = self
            .round_trip(method, params, None, None)
            .await
            .map_err(CallError::app)?;
        frame::passing_error(&frame).map_or(Ok(()), Err)?;
        serde_json::from_value(rpc_result(frame)?).map_err(|_| Error::Unavailable)
    }

    /// Like `read_decisive`, for a page of a record searched for a message: every error reply
    /// other than a passing failure is the agent's refusal, `NotFound`, but for a method this
    /// Codex does not have, which says nothing of the record and is `Unavailable`; and a session that a
    /// frame over `FRAME_LIMIT` ended while the request waited is `PayloadTooLarge`, since the
    /// frame may be its reply.
    pub(super) async fn read_refusable<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<T, Error> {
        let (frame, _) = self
            .round_trip_told(method, params, None, None, true)
            .await
            .map_err(CallError::app)?;
        frame::passing_error(&frame).map_or(Ok(()), Err)?;
        if let Some(error) = frame.get("error") {
            let code = error.get("code").and_then(Value::as_i64);
            return Err(if code == Some(METHOD_NOT_FOUND) {
                Error::Unavailable
            } else {
                Error::NotFound
            });
        }
        serde_json::from_value(rpc_result(frame)?).map_err(|_| Error::Unavailable)
    }

    /// Like `read`, for a catalogue a launch checks: an error Codex answered, other than the
    /// ones `rpc_result` and `passing_error` name, or a reply ReviewQ cannot read, is
    /// `Unusable`, since asking again gets the same answer, as for a method Codex dropped.
    pub(super) async fn read_catalogue<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        write_by: Option<Instant>,
    ) -> Result<T, Error> {
        let (frame, _) = self
            .round_trip(method, params, None, write_by)
            .await
            .map_err(CallError::app)?;
        frame::passing_error(&frame).map_or(Ok(()), Err)?;
        let value = rpc_result(frame).map_err(|error| match error {
            Error::Unavailable => UNUSABLE,
            error => error,
        })?;
        serde_json::from_value(value).map_err(|_| UNUSABLE)
    }

    /// Submits a delivery, written only by `write_by`: past it the delivery is answered
    /// `BeforeSend` with `Busy`, unsent. Once written it returns at once with its reply to
    /// come, which no deadline cuts: it comes, or the connection ends. `steer` is the running
    /// turn a `turn/steer` goes into.
    pub(super) async fn submit(
        &self,
        method: &'static str,
        params: Value,
        delivery: (DispatchGuard, Option<PathBuf>, Option<TurnId>),
        write_by: Instant,
    ) -> Result<Sent, CallError> {
        let (guard, question_source, steer) = delivery;
        let effect = Effect::Delivery(guard, question_source, steer);
        self.submit_checked(method, params, effect, write_by).await
    }

    /// Submits a launch's first turn, checked against the attempt first, as `submit` does a
    /// delivery: written only by `write_by`, its reply to come with no deadline.
    pub(super) async fn submit_launch(
        &self,
        params: Value,
        guard: LaunchProgress,
        write_by: Instant,
    ) -> Result<Sent, CallError> {
        let effect = Effect::Launch(guard);
        self.submit_checked("turn/start", params, effect, write_by)
            .await
    }

    async fn submit_checked(
        &self,
        method: &'static str,
        params: Value,
        effect: Effect,
        write_by: Instant,
    ) -> Result<Sent, CallError> {
        let effect = Some(effect);
        let (wrote, mut written) = oneshot::channel();
        let (receive, mark) = self
            .queue(method, params, effect, write_by, Some(wrote), false)
            .await?;
        // Until the loop takes the request to write it, it may still be withdrawn unsent;
        // once taken, the loop names its session at once.
        let session = match timeout_at(answer_by(write_by), &mut written).await {
            Ok(Ok(session)) => session,
            Ok(Err(_)) => return Err(unwritten(receive, &mark).await),
            Err(_) if mark.0.withdraw() => return Err(CallError::BeforeSend(Error::Busy)),
            Err(_) => match written.await {
                Ok(session) => session,
                Err(_) => return Err(unwritten(receive, &mark).await),
            },
        };
        Ok(Sent {
            reply: receive,
            session,
        })
    }

    /// Sends `turn/interrupt`, and answers the process of the daemon that took it, when it is
    /// visible from here.
    pub(super) async fn interrupt(
        &self,
        params: Value,
    ) -> Result<Option<ProcessIdentity>, CallError> {
        let (frame, served) = self
            .round_trip("turn/interrupt", params, None, None)
            .await?;
        rpc_result(frame).map_err(CallError::Remote)?;
        Ok(served.server.process.clone())
    }

    /// Sends one request of a launch, checked against the attempt first, and written only by
    /// `write_by` when there is one. Returns the reply with the daemon session that answered.
    pub(super) async fn launch<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        guard: LaunchProgress,
        write_by: Option<Instant>,
    ) -> Result<(T, Arc<Served>), CallError> {
        let effect = Some(Effect::Launch(guard));
        let (frame, session) = self.round_trip(method, params, effect, write_by).await?;
        let value = rpc_result(frame).map_err(CallError::Remote)?;
        let value = serde_json::from_value(value).map_err(|_| CallError::Uncertain)?;
        Ok((value, session))
    }

    /// Queues one request and returns its reply. It must be written by `write_by`, by
    /// default `LONG` from now: the wait for a place in the queue, the loop's wait
    /// for the guard check and its last look before the write all end then, each leaving the
    /// request unsent as `BeforeSend` with `Busy`. The loop answers `Denied` for a guard that
    /// refused, and waits for the reply from the moment it wrote the request, so `Uncertain`
    /// means it may have been sent. A caller still waiting at `answer_by` withdraws a request
    /// that was never written.
    async fn round_trip(
        &self,
        method: &'static str,
        params: Value,
        guard: Option<Effect>,
        write_by: Option<Instant>,
    ) -> Result<Reply, CallError> {
        self.round_trip_told(method, params, guard, write_by, false)
            .await
    }

    /// `round_trip`, answered `Remote` with `PayloadTooLarge` when `told` and a frame over
    /// `FRAME_LIMIT` ends the session while the request waits for its reply.
    async fn round_trip_told(
        &self,
        method: &'static str,
        params: Value,
        guard: Option<Effect>,
        write_by: Option<Instant>,
        told: bool,
    ) -> Result<Reply, CallError> {
        let write_by = write_by.unwrap_or_else(|| Instant::now() + LONG);
        let (receive, mark) = self
            .queue(method, params, guard, write_by, None, told)
            .await?;
        // A request the loop dropped or never reached is unsent unless the loop took it to
        // write; only then may it have been sent.
        match timeout_at(answer_by(write_by), receive).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if mark.0.withdraw() => Err(CallError::BeforeSend(Error::Unavailable)),
            Err(_) if mark.0.withdraw() => Err(CallError::BeforeSend(Error::Busy)),
            Ok(Err(_)) | Err(_) => Err(CallError::Uncertain),
        }
    }

    /// Puts one request in its line, waiting for a place until `write_by`, and returns the
    /// receiver of its reply with the caller's hold on its write.
    async fn queue(
        &self,
        method: &'static str,
        params: Value,
        guard: Option<Effect>,
        write_by: Instant,
        wrote: Option<oneshot::Sender<Arc<Served>>>,
        told: bool,
    ) -> Result<(oneshot::Receiver<Result<Reply, CallError>>, Withdraw), CallError> {
        let (reply, receive) = oneshot::channel();
        let mark = Withdraw(RequestWrite::default());
        let request = Rpc {
            method,
            params,
            write_by,
            state: mark.0.clone(),
            reply,
            wrote,
            told,
        };
        let queued = match guard {
            Some(guard) => timeout_at(write_by, self.guarded.reserve())
                .await
                .map(|permit| permit.map(|permit| permit.send(Guarded::Rpc(request, guard)))),
            None => timeout_at(write_by, self.plain.reserve())
                .await
                .map(|permit| permit.map(|permit| permit.send(request))),
        };
        match queued {
            Ok(Ok(())) => Ok((receive, mark)),
            Ok(Err(_)) => Err(CallError::BeforeSend(Error::Unavailable)),
            Err(_) => Err(CallError::BeforeSend(Error::Busy)),
        }
    }
}

type Socket = WebSocketStream<UnixStream>;

struct Pending {
    reply: oneshot::Sender<Result<Reply, CallError>>,
    /// `None` for a delivery, which waits for its reply or the connection's end and holds no
    /// place meanwhile.
    deadline: Option<Instant>,
    /// Whether it holds one of the `PLAIN_LIMIT` places.
    plain: bool,
    /// Whether it is told when a frame over `FRAME_LIMIT` ends the session.
    told: bool,
}

enum Effect {
    /// A delivery's check, with the source of the question it answers and the running turn a
    /// steer goes into.
    Delivery(DispatchGuard, Option<PathBuf>, Option<TurnId>),
    FollowupResume(FollowupResume),
    Launch(LaunchProgress),
    /// A guard that passes once its sender fires or is dropped, for tests of the loop.
    #[cfg(test)]
    Wait(oneshot::Receiver<()>),
}

impl Effect {
    /// Checks the request just before it is written to the daemon whose process is `server`.
    async fn check(
        self,
        questions: &Mutex<Questions>,
        server: Option<ProcessIdentity>,
    ) -> Result<(), Error> {
        match self {
            Self::Delivery(guard, question_source, turn) => {
                if let Some(question) = guard.async_question() {
                    let path = question_source.ok_or(Error::Unavailable)?;
                    if !crate::providers::codex::transcript::questions::verify_pending_async_question(
                        question.session.clone(),
                        path,
                        question.question.clone(),
                    )
                    .await?
                    {
                        return Err(Error::PreconditionFailed);
                    }
                }
                let pending = if guard.is_followup() {
                    pending_threads(questions)?
                } else {
                    Vec::new()
                };
                guard.check(pending, WrittenTo { turn, server }).await
            }
            Self::FollowupResume(guard) => guard.check(pending_threads(questions)?).await,
            Self::Launch(guard) => guard.check().await,
            #[cfg(test)]
            Self::Wait(release) => {
                let _ = release.await;
                Ok(())
            }
        }
    }
}

/// How an answer known unwritten ended: nothing reached the daemon.
pub(super) enum AnswerError {
    BeforeSend,
}

pub(super) enum CallError {
    BeforeSend(Error),
    Denied(Error),
    Remote(Error),
    Uncertain,
}

impl CallError {
    fn app(self) -> Error {
        match self {
            Self::BeforeSend(error) | Self::Denied(error) | Self::Remote(error) => error,
            Self::Uncertain => Error::Unavailable,
        }
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Initialized {
    codex_home: PathBuf,
}

/// A place held in a connection's queue of guarded requests for one answer.
pub(super) struct AnswerSlot {
    permit: mpsc::OwnedPermit<Guarded>,
    write_by: Instant,
}

impl AnswerSlot {
    /// Sends `answer` in the place held and waits for whether the daemon took it. It must be
    /// written by the slot's `write_by`, its guard check included. The loop answers
    /// `BeforeSend` for an answer it never wrote; a caller still waiting at `answer_by`
    /// withdraws one never written. One whose write began is submitting, and its connection's
    /// end hands it to the settling task.
    pub(super) async fn answer(
        self,
        answer: QuestionAnswer,
        form: QuestionForm,
    ) -> Result<QuestionForm, AnswerError> {
        let write_by = self.write_by;
        let written = QuestionForm {
            state: QuestionState::Submitting,
            ..form.clone()
        };
        let (reply, result) = oneshot::channel();
        let mark = Withdraw(RequestWrite::default());
        self.permit.send(Guarded::Answer(AnswerRequest {
            answer,
            form,
            write_by,
            state: mark.0.clone(),
            reply,
        }));
        match timeout_at(answer_by(write_by), result).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) if mark.0.withdraw() => Err(AnswerError::BeforeSend),
            Ok(Err(_)) | Err(_) => Ok(written),
        }
    }
}

/// Sends one request to the running daemon of the Codex home `home`, a real path, on a
/// session of its own, and returns the reply. For a caller with no `Connection`, such as the
/// installer. Discovery starts no daemon, so with none running this fails at once.
pub(super) async fn request_once(
    executable: &Path,
    home: &Path,
    method: &str,
    params: Value,
) -> Result<Value, Error> {
    let owner = home_owner(home)?;
    let daemon = Daemon {
        executable: executable.into(),
        home: home.into(),
        owner,
    };
    let (stream, ..) = daemon.open().await?;
    let (mut socket, _) = daemon.handshake(stream).await?;
    let reply = exchange(&mut socket, 2, method, params)
        .await
        .map_err(|_| Error::Unavailable)?;
    let _ = socket.close(None).await;
    reply
}

async fn exchange(
    socket: &mut Socket,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Result<Value, Error>, ()> {
    send(socket, json!({"id":id,"method":method,"params":params})).await?;
    loop {
        let Some(frame) = receive_frame(socket).await.map_err(|_| ())? else {
            continue;
        };
        if frame.get("id").and_then(Value::as_u64) != Some(id) || frame.get("method").is_some() {
            continue;
        }
        return Ok(rpc_result(frame));
    }
}

/// The parameters of the `initialize` request that opens every Codex app-server session.
pub(super) fn initialize_params() -> Value {
    json!({
        "clientInfo": {"name":"reviewq","version":env!("CARGO_PKG_VERSION")},
        "capabilities": {"experimentalApi":true}
    })
}

/// Accepts an `initialize` result only from a server whose Codex home leads to the real path
/// `home`, and returns that home as the server names it with the `initialized`
/// notification to send next.
pub(super) fn accept_initialize(result: Value, home: &Path) -> Result<(PathBuf, Value), Error> {
    let initialized: Initialized =
        serde_json::from_value(result).map_err(|_| Error::Unavailable)?;
    if initialized.codex_home.canonicalize().ok().as_deref() != Some(home) {
        return Err(Error::Forbidden);
    }
    Ok((initialized.codex_home, json!({"method":"initialized"})))
}

pub(super) fn rpc_result(mut frame: Value) -> Result<Value, Error> {
    if let Some(result) = frame
        .as_object_mut()
        .and_then(|object| object.remove("result"))
    {
        return Ok(result);
    }
    Err(match frame.pointer("/error/code").and_then(Value::as_i64) {
        Some(-32600 | -32602) => Error::NotFound,
        _ => Error::Unavailable,
    })
}

/// What a delivery the loop never named a session for ended as: what the loop answered, or
/// unsent when it dropped the request before taking it to write.
async fn unwritten(
    receive: oneshot::Receiver<Result<Reply, CallError>>,
    mark: &Withdraw,
) -> CallError {
    match receive.await {
        Ok(Err(error)) => error,
        Err(_) if mark.0.withdraw() => CallError::BeforeSend(Error::Unavailable),
        Ok(Ok(_)) | Err(_) => CallError::Uncertain,
    }
}

fn pending_threads(questions: &Mutex<Questions>) -> Result<Vec<AgentSessionId>, Error> {
    Ok(questions
        .lock()
        .map_err(|_| Error::Internal)?
        .pending_threads())
}
