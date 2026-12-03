use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::launch::LaunchProgress;
use reviewq_core::sessions::{DispatchGuard, FollowupResume, QuestionAnswer, QuestionForm};
use reviewq_protocol::ids::AgentSessionId;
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
pub(super) use self::served::{Reply, Served};
pub(super) use self::tool_startups::Tools;

use super::UNUSABLE;
use super::live_transcript::signals::Live;
use super::questions::Questions;

mod daemon;
mod frame;
mod loads;
mod multiplex;
mod queue;
mod reach;
mod served;
mod tool_startups;

/// How many plain requests, those without a guard, may wait for their reply at once. Guarded
/// requests have `CHECK_LIMIT` places of their own, so at most `PLAIN_LIMIT + CHECK_LIMIT`
/// written requests wait for a reply at once.
const PLAIN_LIMIT: usize = 8;
pub(super) const FRAME_LIMIT: usize = 2 * 1024 * 1024;
/// How long a written request waits for its reply, and how long one write may take.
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

type Socket = WebSocketStream<UnixStream>;

pub(super) struct Connection {
    plain: mpsc::Sender<Rpc>,
    guarded: mpsc::Sender<Guarded>,
    questions: Arc<Mutex<Questions>>,
    pub(super) live: Arc<Live>,
    reach: Arc<Mutex<Reach>>,
    served: Arc<Mutex<Option<Arc<Served>>>>,
    loads: loads::Loads,
}

struct Pending {
    reply: oneshot::Sender<Result<Reply, CallError>>,
    deadline: Instant,
    /// Whether it holds one of the `PLAIN_LIMIT` places.
    plain: bool,
}

enum Effect {
    Delivery(DispatchGuard, Option<PathBuf>),
    FollowupResume(FollowupResume),
    Launch(LaunchProgress),
    /// A guard that passes once its sender fires or is dropped, for tests of the loop.
    #[cfg(test)]
    Wait(oneshot::Receiver<()>),
}

impl Effect {
    async fn check(self, questions: &Mutex<Questions>) -> Result<(), Error> {
        match self {
            Self::Delivery(guard, question_source) => {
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
                guard.check(pending).await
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

fn pending_threads(questions: &Mutex<Questions>) -> Result<Vec<AgentSessionId>, Error> {
    Ok(questions
        .lock()
        .map_err(|_| Error::Internal)?
        .pending_threads())
}

pub(super) enum AnswerError {
    BeforeSend,
    Uncertain,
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

impl Connection {
    pub(super) fn new(executable: PathBuf, profile: PathBuf, owner: u32) -> Self {
        let (plain, plain_commands) = mpsc::channel(PLAIN_LIMIT);
        let (guarded, guarded_commands) = mpsc::channel(CHECK_LIMIT);
        let daemon = Daemon {
            executable,
            profile,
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
        }
    }

    pub(super) fn reach(&self) -> Reach {
        self.reach.lock().map_or(Reach::Unknown, |reach| *reach)
    }

    /// The daemon session the connection holds now, if any.
    pub(super) fn served(&self) -> Option<Arc<Served>> {
        self.served.lock().ok().and_then(|served| served.clone())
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
    /// `BeforeSend` with `Busy`, unsent.
    pub(super) async fn submit(
        &self,
        method: &'static str,
        params: Value,
        guard: DispatchGuard,
        question_source: Option<PathBuf>,
        write_by: Instant,
    ) -> Result<(), CallError> {
        let effect = Some(Effect::Delivery(guard, question_source));
        let (frame, _) = self
            .round_trip(method, params, effect, Some(write_by))
            .await?;
        rpc_result(frame).map(|_| ()).map_err(CallError::Remote)
    }

    pub(super) async fn interrupt(&self, params: Value) -> Result<(), CallError> {
        let (frame, _) = self
            .round_trip("turn/interrupt", params, None, None)
            .await?;
        rpc_result(frame).map(|_| ()).map_err(CallError::Remote)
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
        let write_by = write_by.unwrap_or_else(|| Instant::now() + LONG);
        let (reply, receive) = oneshot::channel();
        let mark = Withdraw(RequestWrite::default());
        let request = Rpc {
            method,
            params,
            write_by,
            state: mark.0.clone(),
            reply,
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
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(CallError::BeforeSend(Error::Unavailable)),
            Err(_) => return Err(CallError::BeforeSend(Error::Busy)),
        }
        // A request the loop dropped or never reached is unsent unless the loop took it to
        // write; only then may it have been sent.
        match timeout_at(answer_by(write_by), receive).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if mark.0.withdraw() => Err(CallError::BeforeSend(Error::Unavailable)),
            Err(_) if mark.0.withdraw() => Err(CallError::BeforeSend(Error::Busy)),
            Ok(Err(_)) | Err(_) => Err(CallError::Uncertain),
        }
    }
}

/// A place held in a connection's queue of guarded requests for one answer.
pub(super) struct AnswerSlot {
    permit: mpsc::OwnedPermit<Guarded>,
    write_by: Instant,
}

impl AnswerSlot {
    /// Sends `answer` in the place held and waits for whether the daemon took it. It must be
    /// written by the slot's `write_by`, its guard check included. The loop answers
    /// `BeforeSend` for an answer it never wrote and `Uncertain` for one whose write it
    /// began; a caller still waiting at `answer_by` withdraws one never written.
    pub(super) async fn answer(
        self,
        answer: QuestionAnswer,
        form: QuestionForm,
    ) -> Result<QuestionForm, AnswerError> {
        let write_by = self.write_by;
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
            Ok(Err(_)) | Err(_) => Err(AnswerError::Uncertain),
        }
    }
}

/// Sends one request to the running daemon of the Codex home `profile`, a real path, on a
/// session of its own, and returns the reply. For a caller with no `Connection`, such as the
/// installer. Discovery starts no daemon, so with none running this fails at once.
pub(super) async fn request_once(
    executable: &Path,
    profile: &Path,
    method: &str,
    params: Value,
) -> Result<Value, Error> {
    let owner = home_owner(profile)?;
    let daemon = Daemon {
        executable: executable.into(),
        profile: profile.into(),
        owner,
    };
    let (stream, _) = daemon.open().await?;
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
        let Some(frame) = receive_frame(socket).await? else {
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
/// `profile`, and returns that home as the server names it with the `initialized`
/// notification to send next.
pub(super) fn accept_initialize(result: Value, profile: &Path) -> Result<(PathBuf, Value), Error> {
    let initialized: Initialized =
        serde_json::from_value(result).map_err(|_| Error::Unavailable)?;
    if initialized.codex_home.canonicalize().ok().as_deref() != Some(profile) {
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

#[cfg(test)]
mod tests;
