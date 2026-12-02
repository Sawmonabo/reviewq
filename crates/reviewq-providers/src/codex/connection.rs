use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::{SinkExt, StreamExt};
use reviewq_core::access::{AppError, Part};
use reviewq_core::hosts::{DispatchGuard, FollowupResume, QuestionAnswer, QuestionForm};
use reviewq_core::launch::LaunchProgress;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::tools::deadlines::LONG;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{WebSocketStream, client_async_with_config};

mod loads;
mod multiplex;
mod reach;
mod served;
mod tool_startups;

pub(super) use reach::Reach;
use reach::Sightings;

pub(super) use served::{Reply, Served};
pub(super) use tool_startups::Tools;

use super::live::Live;
use super::questions::Questions;

/// How many plain requests, those without a guard, may wait for their reply at once. Guarded
/// requests have `CHECK_LIMIT` places of their own, so at most `PLAIN_LIMIT + CHECK_LIMIT`
/// written requests wait for a reply at once.
const PLAIN_LIMIT: usize = 8;
const DISCOVERY_LIMIT: u64 = 16 * 1024;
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

/// The loop's two queues: plain requests, and those written only once their check passes.
struct Inbox {
    plain: mpsc::Receiver<Rpc>,
    guarded: mpsc::Receiver<Guarded>,
}

/// A queued request that is written only once its check passes.
enum Guarded {
    Rpc(Rpc, Effect),
    Answer(AnswerRequest),
}

/// A queued request. The loop writes it only by `write_by`, the same time its caller's wait
/// for a place and for the guard check end; past it the request is answered `BeforeSend`
/// with `Busy`, unsent.
struct Rpc {
    method: &'static str,
    params: Value,
    write_by: Instant,
    mark: Mark,
    reply: oneshot::Sender<Result<Reply, CallError>>,
}

/// A queued answer, written only by `write_by` as an `Rpc` is.
struct AnswerRequest {
    answer: QuestionAnswer,
    form: QuestionForm,
    write_by: Instant,
    mark: Mark,
    reply: oneshot::Sender<Result<QuestionForm, AnswerError>>,
}

/// Whether the loop began writing a request, shared with its caller. A caller that stops
/// waiting withdraws a request that was never written, so the loop never writes it, and so
/// `Uncertain` means on every path that the request may have been sent.
#[derive(Clone, Default)]
struct Mark(Arc<AtomicU8>);

impl Mark {
    const QUEUED: u8 = 0;
    const WRITTEN: u8 = 1;
    const WITHDRAWN: u8 = 2;

    /// Taken by the loop just before it writes: false when the caller withdrew the request.
    fn write(&self) -> bool {
        self.0
            .compare_exchange(
                Self::QUEUED,
                Self::WRITTEN,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Taken by a caller that stops waiting: true when the request was never written, and now
    /// never will be.
    fn withdraw(&self) -> bool {
        self.0
            .compare_exchange(
                Self::QUEUED,
                Self::WITHDRAWN,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }
}

/// A caller's hold on its request's `Mark`. Dropped with the caller's future, it withdraws a
/// request not yet written, so the loop never writes a request nobody waits for; one already
/// written stays written, and its dropped caller reports nothing.
struct Withdraw(Mark);

impl Drop for Withdraw {
    fn drop(&mut self) {
        self.0.withdraw();
    }
}

/// How long a caller waits for the loop's answer: the loop writes a request by `write_by` or
/// answers it unsent, a write takes at most `DEADLINE`, and so does the wait for its reply.
fn answer_by(write_by: Instant) -> Instant {
    write_by + DEADLINE + DEADLINE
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
    async fn check(self, questions: &Mutex<Questions>) -> Result<(), AppError> {
        match self {
            Self::Delivery(guard, question_source) => {
                if let Some(question) = guard.async_question() {
                    let path = question_source.ok_or(AppError::Unavailable)?;
                    if !crate::history::verify_pending_async_question(
                        question.session.clone(),
                        path,
                        question.question.clone(),
                    )
                    .await?
                    {
                        return Err(AppError::PreconditionFailed);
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

fn pending_threads(questions: &Mutex<Questions>) -> Result<Vec<AgentSessionId>, AppError> {
    Ok(questions
        .lock()
        .map_err(|_| AppError::Internal)?
        .pending_threads())
}

pub(super) enum AnswerError {
    BeforeSend,
    Uncertain,
}

pub(super) enum CallError {
    BeforeSend(AppError),
    Denied(AppError),
    Remote(AppError),
    Uncertain,
}

impl CallError {
    fn app(self) -> AppError {
        match self {
            Self::BeforeSend(error) | Self::Denied(error) | Self::Remote(error) => error,
            Self::Uncertain => AppError::Unavailable,
        }
    }
}
struct Daemon {
    executable: PathBuf,
    profile: PathBuf,
    owner: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Discovery {
    status: String,
    socket_path: PathBuf,
    app_server_version: Option<String>,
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
    ) -> Result<Vec<QuestionForm>, AppError> {
        Ok(self
            .questions
            .lock()
            .map_err(|_| AppError::Internal)?
            .list(thread, request))
    }

    /// Holds a place in the queue of guarded requests for one answer, waiting its turn while a
    /// burst fills it. The answer must be written by `write_by`, this wait, its reservation
    /// and its check included. Taken before the answer is reserved, so a queue that stays full
    /// refuses the answer as `Busy` with nothing reserved and nothing to settle.
    pub(super) async fn answer_slot(&self, write_by: Instant) -> Result<AnswerSlot, AppError> {
        match timeout_at(write_by, self.guarded.clone().reserve_owned()).await {
            Ok(Ok(permit)) => Ok(AnswerSlot { permit, write_by }),
            Ok(Err(_)) => Err(AppError::Unavailable),
            Err(_) => Err(AppError::Busy),
        }
    }

    /// Sends one request and returns its raw reply frame with the daemon session that
    /// answered it, for a caller that reads the error itself or needs that session.
    pub(super) async fn request(
        &self,
        method: &'static str,
        params: Value,
    ) -> Result<Reply, AppError> {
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
    ) -> Result<T, AppError> {
        let (frame, _) = self
            .round_trip(method, params, None, write_by)
            .await
            .map_err(CallError::app)?;
        serde_json::from_value(rpc_result(frame)?).map_err(|_| AppError::Unavailable)
    }

    /// Like `read`, for a catalogue a launch checks: an error Codex answered, other than the
    /// ones `rpc_result` and `passing_error` name, or a reply ReviewQ cannot read, is
    /// `Unusable`, since asking again gets the same answer, as for a method Codex dropped.
    pub(super) async fn read_catalogue<T: DeserializeOwned>(
        &self,
        method: &'static str,
        params: Value,
        write_by: Option<Instant>,
    ) -> Result<T, AppError> {
        let (frame, _) = self
            .round_trip(method, params, None, write_by)
            .await
            .map_err(CallError::app)?;
        super::catalog::passing_error(&frame).map_or(Ok(()), Err)?;
        let value = rpc_result(frame).map_err(|error| match error {
            AppError::Unavailable => AppError::Unusable(Part::Codex),
            error => error,
        })?;
        serde_json::from_value(value).map_err(|_| AppError::Unusable(Part::Codex))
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
        let mark = Withdraw(Mark::default());
        let request = Rpc {
            method,
            params,
            write_by,
            mark: mark.0.clone(),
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
            Ok(Err(_)) => return Err(CallError::BeforeSend(AppError::Unavailable)),
            Err(_) => return Err(CallError::BeforeSend(AppError::Busy)),
        }
        // A request the loop dropped or never reached is unsent unless the loop took it to
        // write; only then may it have been sent.
        match timeout_at(answer_by(write_by), receive).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) if mark.0.withdraw() => Err(CallError::BeforeSend(AppError::Unavailable)),
            Err(_) if mark.0.withdraw() => Err(CallError::BeforeSend(AppError::Busy)),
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
        let mark = Withdraw(Mark::default());
        self.permit.send(Guarded::Answer(AnswerRequest {
            answer,
            form,
            write_by,
            mark: mark.0.clone(),
            reply,
        }));
        match timeout_at(answer_by(write_by), result).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) | Err(_) if mark.0.withdraw() => Err(AnswerError::BeforeSend),
            Ok(Err(_)) | Err(_) => Err(AnswerError::Uncertain),
        }
    }
}

impl Daemon {
    async fn run(
        self,
        mut inbox: Inbox,
        questions: Arc<Mutex<Questions>>,
        live: Arc<Live>,
        reach: Arc<Mutex<Reach>>,
        served: Arc<Mutex<Option<Arc<Served>>>>,
    ) {
        let mut id = 1_u64;
        let mut sightings = Sightings::new();
        loop {
            // A session starts for the first request that needs one. An answer needs a question
            // the open session showed, so one that comes with no session open is unsent.
            let first = tokio::select! {
                request = inbox.plain.recv() => match request {
                    Some(request) => multiplex::First::Plain(request),
                    None => break,
                },
                request = inbox.guarded.recv() => match request {
                    Some(Guarded::Rpc(request, guard)) => {
                        multiplex::First::Guarded(Box::new((request, guard)))
                    }
                    Some(Guarded::Answer(answer)) => {
                        let _ = answer.reply.send(Err(AnswerError::BeforeSend));
                        continue;
                    }
                    None => break,
                },
            };
            if first.reply().is_closed() {
                continue;
            }
            let connected = timeout(DEADLINE, async {
                let (stream, bound) = self.open().await?;
                Ok::<_, AppError>((self.handshake(stream).await, bound))
            })
            .await;
            let (reached, connected) = match connected {
                Ok(Ok((socket, bound))) => (
                    Reach::Bound(bound.map(|bound| sightings.age(bound))),
                    socket,
                ),
                Ok(Err(error)) => (Reach::Unknown, Err(error)),
                Err(_) => (Reach::Unknown, Err(AppError::Unavailable)),
            };
            if let Ok(mut current) = reach.lock() {
                *current = reached;
            }
            let Ok((mut socket, home)) = connected else {
                let _ = first
                    .into_reply()
                    .send(Err(CallError::BeforeSend(AppError::Unavailable)));
                continue;
            };
            let session = Arc::new(Served::new(home.join("hooks.json")));
            if let Ok(mut current) = served.lock() {
                *current = Some(session.clone());
            }
            multiplex::run(
                &mut socket,
                first,
                &mut inbox,
                &questions,
                &live,
                &session,
                &mut id,
            )
            .await;
            live.disconnect();
            session.tools.end();
            if let Ok(mut current) = served.lock() {
                *current = None;
            }

            if let Ok(mut cache) = questions.lock() {
                cache.disconnect();
            }
        }
    }

    /// Connects to the profile's daemon socket and reads when it was bound.
    async fn open(&self) -> Result<(UnixStream, Option<SystemTime>), AppError> {
        let discovery = self.discover().await?;
        let socket_path = self.verified_socket(&discovery.socket_path).await?;
        let bound = tokio::fs::metadata(&socket_path)
            .await
            .ok()
            .and_then(|socket| socket.modified().ok());
        let stream = UnixStream::connect(socket_path)
            .await
            .map_err(|_| AppError::Unavailable)?;
        Ok((stream, bound))
    }

    /// Opens the session on `stream` and returns it with the Codex home the daemon names.
    async fn handshake(&self, stream: UnixStream) -> Result<(Socket, PathBuf), AppError> {
        if stream.peer_cred().map_err(|_| AppError::Unavailable)?.uid() != self.owner {
            return Err(AppError::Forbidden);
        }

        let config = WebSocketConfig::default()
            .max_message_size(Some(FRAME_LIMIT))
            .max_frame_size(Some(FRAME_LIMIT))
            .max_write_buffer_size(256 * 1024);
        let (mut ws, _) = client_async_with_config("ws://localhost/", stream, Some(config))
            .await
            .map_err(|_| AppError::Unavailable)?;
        let result = exchange(&mut ws, 1, "initialize", initialize_params())
            .await
            .map_err(|_| AppError::Unavailable)??;
        let (home, initialized) = accept_initialize(result, &self.profile)?;
        send(&mut ws, initialized)
            .await
            .map_err(|_| AppError::Unavailable)?;
        Ok((ws, home))
    }

    async fn verified_socket(&self, locator: &Path) -> Result<PathBuf, AppError> {
        let parent = locator.parent().ok_or(AppError::Forbidden)?;
        if !parent.starts_with(&self.profile)
            || tokio::fs::canonicalize(parent).await.ok().as_deref() != Some(parent)
        {
            return Err(AppError::Forbidden);
        }
        let metadata = tokio::fs::symlink_metadata(locator)
            .await
            .map_err(|_| AppError::Unavailable)?;
        if metadata.uid() != self.owner {
            return Err(AppError::Forbidden);
        }
        if metadata.file_type().is_socket() {
            return Ok(locator.into());
        }
        if !metadata.is_symlink() {
            return Err(AppError::Forbidden);
        }
        // Codex uses a private short socket path when it publishes a Unix locator.
        let target = tokio::fs::canonicalize(locator)
            .await
            .map_err(|_| AppError::Unavailable)?;
        let target_parent = target.parent().ok_or(AppError::Forbidden)?;
        let directory = tokio::fs::metadata(target_parent)
            .await
            .map_err(|_| AppError::Unavailable)?;
        let socket = tokio::fs::symlink_metadata(&target)
            .await
            .map_err(|_| AppError::Unavailable)?;
        if directory.uid() != self.owner
            || directory.mode() & 0o777 != 0o700
            || socket.uid() != self.owner
            || !socket.file_type().is_socket()
        {
            return Err(AppError::Forbidden);
        }
        Ok(target)
    }

    async fn discover(&self) -> Result<Discovery, AppError> {
        let mut child = Command::new(&self.executable)
            .args(["app-server", "daemon", "version"])
            .current_dir(Path::new("/"))
            .env("CODEX_HOME", &self.profile)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| AppError::Unavailable)?;
        let stdout = child.stdout.take().ok_or(AppError::Unavailable)?;
        let mut bytes = Vec::new();
        stdout
            .take(DISCOVERY_LIMIT + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| AppError::Unavailable)?;
        if bytes.len() as u64 > DISCOVERY_LIMIT
            || !child
                .wait()
                .await
                .map_err(|_| AppError::Unavailable)?
                .success()
        {
            return Err(AppError::Unavailable);
        }
        let discovery: Discovery =
            serde_json::from_slice(&bytes).map_err(|_| AppError::Unavailable)?;
        if discovery.status != "running"
            || discovery
                .app_server_version
                .as_deref()
                .is_none_or(str::is_empty)
        {
            return Err(AppError::Unavailable);
        }
        Ok(discovery)
    }
}

/// The user whose Codex daemon ReviewQ may talk to for the Codex home `profile`, a real
/// path: its owner, and only for a folder no other user can write to. The one rule for both
/// ways ReviewQ talks to a daemon, the service's connection and a single request.
pub(super) fn home_owner(profile: &Path) -> Result<u32, AppError> {
    let metadata = std::fs::metadata(profile).map_err(|_| AppError::Unavailable)?;
    if !metadata.is_dir() || metadata.mode() & 0o022 != 0 {
        return Err(AppError::Forbidden);
    }
    Ok(metadata.uid())
}

/// Sends one request to the running daemon of the Codex home `profile`, a real path, on a
/// session of its own, and returns the reply. For a caller with no `Connection`, such as the
/// installer. Discovery starts no daemon, so with none running this fails at once.
pub(super) async fn request_once(
    executable: &Path,
    profile: &Path,
    method: &str,
    params: Value,
) -> Result<Value, AppError> {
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
        .map_err(|_| AppError::Unavailable)?;
    let _ = socket.close(None).await;
    reply
}

async fn exchange(
    socket: &mut Socket,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Result<Value, AppError>, ()> {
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
pub(super) fn accept_initialize(
    result: Value,
    profile: &Path,
) -> Result<(PathBuf, Value), AppError> {
    let initialized: Initialized =
        serde_json::from_value(result).map_err(|_| AppError::Unavailable)?;
    if initialized.codex_home.canonicalize().ok().as_deref() != Some(profile) {
        return Err(AppError::Forbidden);
    }
    Ok((initialized.codex_home, json!({"method":"initialized"})))
}

pub(super) fn rpc_result(mut frame: Value) -> Result<Value, AppError> {
    if let Some(result) = frame
        .as_object_mut()
        .and_then(|object| object.remove("result"))
    {
        return Ok(result);
    }
    Err(match frame.pointer("/error/code").and_then(Value::as_i64) {
        Some(-32600 | -32602) => AppError::NotFound,
        _ => AppError::Unavailable,
    })
}

async fn send(socket: &mut Socket, value: Value) -> Result<(), ()> {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| ())
}

async fn receive_frame(socket: &mut Socket) -> Result<Option<Value>, ()> {
    match socket.next().await.ok_or(())?.map_err(|_| ())? {
        Message::Text(text) => serde_json::from_str(&text).map(Some).map_err(|_| ()),
        Message::Ping(_) => {
            socket.flush().await.map_err(|_| ())?;
            Ok(None)
        }
        Message::Close(_) => Err(()),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests;
