//! Claude Code's routes under `/api/v1`: each path once, which the service mounts and the
//! hidden commands post to. The plugin links and registers its session, reports its presence,
//! asks for a held message and reports how its send ended, holds its questions open and a
//! request for the stop of its running turn, and calls the reviewing and managing tools. Each route answers whether or not this installation
//! has Claude Code: what needs Claude Code itself answers `Unavailable` without it.

use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Weak};

use futures_util::future::BoxFuture;
use http::HeaderValue;
use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::identity::{AgentBinding, AgentIdentity};
use reviewq_core::providers::agents::routes::{
    HeaderMap, Method, Route, RouteAccess, RouteHandler, RouteRequest, reply,
};
use reviewq_core::providers::agents::services::{AgentStore, SessionCallbacks, ToolDispatch};
use reviewq_core::sessions::{HookContext, ProvenLink, link_proven};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::{Core, Error, Result, WeakCore};
use reviewq_protocol::api::queue::ReviewSelection;
use reviewq_protocol::ids::{PageCursor, lowercase_hex};
use reviewq_protocol::tools::managing::MAX_MANAGEMENT_REQUEST_BYTES;
use reviewq_protocol::tools::{TOOLS, Tool};
use reviewq_utils::fs::AbsolutePath;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::link::{Linked, protocol};
use crate::providers::claude::Claude;
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::plugin_sessions::PluginProof;
use crate::tools::reviewing::MAX_TOOL_BODY_BYTES;

mod delivery;
mod interrupt;
mod presence;
mod questions;
mod tools;

/// Links the session `claude-companion --target` runs for to a review.
pub(crate) const LINK: &str = "/agents/claude/link";
/// The registered lead of the session `claude-companion` runs for, if any.
pub(crate) const REGISTRATION: &str = "/agents/claude/registration";
/// The plugin's report of its session's presence, which a held message is offered on.
pub(crate) const HEARTBEAT: &str = "/agents/claude/heartbeat";
/// The plugin's check before it hands an offered message over.
pub(crate) const DELIVERY_CHECK: &str = "/agents/claude/delivery-check";
/// The plugin's hook events and how its send of a message ended.
pub(crate) const HOOK: &str = "/agents/claude/hook";
/// A question the session asks, held until it is answered.
pub(crate) const QUESTION: &str = "/agents/claude/question";
/// How a held question ended in the session.
pub(crate) const QUESTION_FINISHED: &str = "/agents/claude/question-finished";
/// A request held for the stop of the session's running turn.
pub(crate) const INTERRUPT: &str = "/agents/claude/interrupt";
/// One managing tool call; the body names the tool.
pub(crate) const MANAGING: &str = "/tools/managing";
/// The proof the plugin's module made with its generation and keeps only in memory. It reaches
/// the hidden command on standard input and travels on in this header.
pub(crate) const PROOF_HEADER: &str = "x-reviewq-session-proof";
/// Largest body of the link, the registration, the heartbeat, the delivery check, the hook and
/// the request held for a stop.
const SESSION_BODY_LIMIT: usize = 16_384;
/// Largest body of a held question.
const QUESTION_BODY_LIMIT: usize = 64 * 1024;
/// Largest body of a question's end.
const QUESTION_FINISHED_BODY_LIMIT: usize = 4096;
/// Largest managing call: the largest MCP request body, which holds the same input, with room
/// for the tool's name.
const MANAGING_BODY_LIMIT: usize = MAX_MANAGEMENT_REQUEST_BYTES + 4096;

/// Each reviewing tool with a route, and its path: `/tools/reviewing/` and the tool's segment.
static REVIEWING: LazyLock<Vec<(Tool, String)>> = LazyLock::new(|| {
    TOOLS
        .into_iter()
        .filter_map(|tool| Some((tool, reviewing_path(&tool.route()?))))
        .collect()
});

/// What Claude Code's routes call besides Claude Code itself: core and the tool calls'
/// dispatcher while they are there, Claude Code's rows, and the service's shutdown, which
/// ends a held question. None of them keeps core open.
pub(crate) struct RouteServices {
    pub(crate) core: WeakCore,
    pub(crate) tools: Weak<dyn ToolDispatch>,
    pub(crate) store: AgentStore,
    pub(crate) shutdown: watch::Receiver<bool>,
}

/// What Claude Code's routes share: the services, the plugin's proof, and Claude Code when
/// this installation has it.
struct SharedRoutes {
    core: WeakCore,
    dispatcher: Weak<dyn ToolDispatch>,
    proof: PluginProof,
    shutdown: watch::Receiver<bool>,
    claude: Weak<Claude>,
}

/// What one request of Claude Code's routes reaches: core, which holds it open until the
/// request ends, and what the routes share.
struct ClaudeRoutes<'a> {
    core: Core,
    dispatcher: &'a Weak<dyn ToolDispatch>,
    proof: &'a PluginProof,
    shutdown: &'a watch::Receiver<bool>,
    claude: Option<Arc<Claude>>,
}

impl ClaudeRoutes<'_> {
    /// Claude Code, when this installation has it; `Unavailable` otherwise.
    fn present(&self) -> Result<&Claude> {
        self.claude.as_deref().ok_or(Error::Unavailable)
    }

    /// Links the session the body names to its target, after Claude Code proves it. While the
    /// session's module is live or unknown, only its own module may link it. A target that
    /// names several reviews fails with `Error::Ambiguous`, which the error reply writes as
    /// `409` with the candidates. A target ticket whose lookup has not finished answers the
    /// cursor the same body goes on from.
    async fn link(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let command: ClaudeCommand = request.decode()?;
        protocol(command.protocol_version)?;
        let claude = self.present()?;
        let source = self.core.settings().reader().await?;
        let proof = claude.prove(command.context()?).await?;
        let target = command.target.ok_or(Error::InvalidRequest)?;
        self.proof
            .require_to_link(&request.headers, &proof.binding)
            .await?;
        let cursor = command.cursor.clone();
        match link_proven(&self.core, source.as_ref(), proof, target, cursor).await? {
            ProvenLink::Linked(linked) => {
                let rules = self.core.reports().rules()?;
                reply(&Linked::new(&linked.value, rules.standing_rule(), None))
            }
            ProvenLink::Unfinished(unfinished) => reply(&unfinished),
        }
    }

    /// The registered lead of the session the body names, or whether a launch may still become
    /// it.
    async fn registration(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let command: ClaudeCommand = request.decode()?;
        protocol(command.protocol_version)?;
        if command.target.is_some() {
            return Err(Error::InvalidRequest);
        }
        let context = command.context()?;
        if !self.present()?.accepts_home(&context.agent_home) {
            return Err(Error::Forbidden);
        }
        let registered = match self.verified_context(command).await {
            Ok((lead, _)) => Some(self.core.sessions().lead(lead.binding().clone()).await?),
            Err(Error::NotFound) => None,
            Err(error) => return Err(error),
        };
        let registration = registered.and_then(|value| value.value.as_ref().map(selection));
        let pending_launch = registration.is_none() && self.core.pending_launch(context).await?;
        reply(&Registration {
            protocol_version: 1,
            registration,
            pending_launch,
        })
    }

    /// The registered lead a hook's context names, its context and its binding, read from the
    /// store alone: no transcript is read. Fails with `NotFound` when the session leads no
    /// review, `PreconditionFailed` for another protocol version and `InvalidRequest` for a
    /// context that names a target or an invalid path.
    async fn registered_lead(
        &self,
        command: &ClaudeCommand,
    ) -> Result<(LeadTarget, HookContext, AgentBinding)> {
        if command.protocol_version != 1 {
            return Err(Error::PreconditionFailed);
        }
        if command.target.is_some() {
            return Err(Error::InvalidRequest);
        }
        let context = command.context()?;
        let binding = AgentBinding::new(
            AgentIdentity::new(
                context.provider.clone(),
                context.agent_home.clone(),
                context.session_id.clone(),
            ),
            context.cwd.clone(),
        );
        let registered = self
            .core
            .sessions()
            .lead(binding.clone())
            .await?
            .value
            .ok_or(Error::NotFound)?;
        Ok((registered, context, binding))
    }

    /// The registered lead a hook's context names and its transcript session, after Claude
    /// Code proves the session: from its transcript, or by where the transcript belongs while
    /// Claude Code has not written it. Fails as `registered_lead` does, with `NotFound` for a
    /// transcript of another conversation or folder, with `Forbidden` for a transcript outside
    /// the home's project folders or reached through a symlink, and with `Unavailable`
    /// without Claude Code.
    async fn verified_context(
        &self,
        command: ClaudeCommand,
    ) -> Result<(LeadTarget, TranscriptSession)> {
        let (registered, mut context, binding) = self.registered_lead(&command).await?;
        let mut history = self
            .core
            .transcripts()
            .session(
                Actor::agent_session(binding.identity().clone()),
                registered.run_id().clone(),
                registered.session_key().clone(),
            )
            .await?;
        if context.transcript.is_none() {
            context.transcript = history.value.source.clone();
        }
        let verified = self.present()?.prove(context).await?;
        if verified.binding != binding || verified.source.is_none() {
            return Err(Error::Forbidden);
        }
        history.value.source = verified.source;
        Ok((registered, history.value))
    }
}

/// The context the hidden command adds to every plugin request but the action calls, and the
/// body of the link and the registration, which may also name a target.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaudeCommand {
    protocol_version: u16,
    session_id: String,
    agent_home: PathBuf,
    cwd: PathBuf,
    transcript: Option<PathBuf>,
    target: Option<String>,
    cursor: Option<PageCursor>,
}

impl ClaudeCommand {
    fn context(&self) -> Result<HookContext> {
        Ok(HookContext {
            provider: DESCRIPTOR.provider_id()?,
            session_id: parse(&self.session_id)?,
            agent_home: absolute(self.agent_home.clone())?,
            cwd: absolute(self.cwd.clone())?,
            transcript: self.transcript.clone().map(absolute).transpose()?,
        })
    }
}

/// The registration reply.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    protocol_version: u16,
    registration: Option<ReviewSelection>,
    pending_launch: bool,
}

/// One of Claude Code's routes, answered over the state they share.
struct Handler {
    routes: Arc<SharedRoutes>,
    route: ClaudeRoute,
}

impl RouteHandler for Handler {
    fn handle(&self, request: RouteRequest) -> BoxFuture<'_, Result<Box<RawValue>>> {
        Box::pin(async move {
            let shared = &*self.routes;
            let core = shared.core.upgrade()?;
            let routes = &ClaudeRoutes {
                core,
                dispatcher: &shared.dispatcher,
                proof: &shared.proof,
                shutdown: &shared.shutdown,
                claude: shared.claude.upgrade(),
            };
            match self.route {
                ClaudeRoute::Link => routes.link(request).await,
                ClaudeRoute::Registration => routes.registration(request).await,
                ClaudeRoute::Heartbeat => presence::heartbeat(routes, request).await,
                ClaudeRoute::DeliveryCheck => delivery::check(routes, request).await,
                ClaudeRoute::Hook => delivery::hook(routes, request).await,
                ClaudeRoute::Question => questions::watch(routes, request).await,
                ClaudeRoute::QuestionFinished => questions::finish(routes, request).await,
                ClaudeRoute::Interrupt => interrupt::hold(routes, request).await,
                ClaudeRoute::Reviewing(tool) => tools::reviewing(routes, request, tool).await,
                ClaudeRoute::Managing => tools::managing(routes, request).await,
            }
        })
    }
}

/// Which of Claude Code's routes a handler answers.
#[derive(Clone, Copy)]
enum ClaudeRoute {
    Link,
    Registration,
    Heartbeat,
    DeliveryCheck,
    Hook,
    Question,
    QuestionFinished,
    Interrupt,
    Reviewing(Tool),
    Managing,
}

/// The path of the reviewing tool whose route segment is `segment`.
pub(crate) fn reviewing_path(segment: &str) -> String {
    format!("/tools/reviewing/{segment}")
}

/// The SHA-256 of the plugin's proof a request carries, which is what the store keeps; `None`
/// when it carries none. One proof of 32 bytes in lowercase hex, or `Unauthorized`.
pub(crate) fn session_proof(headers: &HeaderMap) -> Result<Option<[u8; 32]>> {
    match headers.get_all(PROOF_HEADER).iter().count() {
        0 => return Ok(None),
        1 => {}
        _ => return Err(Error::Unauthorized),
    }
    let proof = headers
        .get(PROOF_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|proof| lowercase_hex(proof, 64))
        .ok_or(Error::Unauthorized)?;
    let bytes: Vec<u8> = (0..32)
        .map(|index| u8::from_str_radix(&proof[index * 2..index * 2 + 2], 16))
        .collect::<Result<_, _>>()
        .map_err(|_| Error::Unauthorized)?;
    Ok(Some(Sha256::digest(bytes).into()))
}

/// Adds the plugin's `proof`, 32 bytes in lowercase hex, to a request's `headers`, marked
/// sensitive; `InvalidRequest` for any other text.
pub(crate) fn proof_headers(headers: &mut HeaderMap, proof: &str) -> Result<()> {
    if !lowercase_hex(proof, 64) {
        return Err(Error::InvalidRequest);
    }
    let mut value = HeaderValue::from_str(proof).map_err(|_| Error::Internal)?;
    value.set_sensitive(true);
    headers.insert(PROOF_HEADER, value);
    Ok(())
}

/// Claude Code's routes over `services`, with `claude` when this installation has Claude Code.
/// Without it the reviewing and managing tools and the hook's stop and compaction events
/// answer as with it, the link answers `Unavailable` once its protocol is checked, and every
/// other route once it read the session's lead.
pub(super) fn routes(services: RouteServices, claude: Weak<Claude>) -> Vec<Route> {
    let RouteServices {
        core,
        tools,
        store,
        shutdown,
    } = services;
    let routes = Arc::new(SharedRoutes {
        core,
        dispatcher: tools,
        proof: PluginProof::new(store),
        shutdown,
        claude,
    });
    let declared = [
        (LINK, SESSION_BODY_LIMIT, ClaudeRoute::Link),
        (REGISTRATION, SESSION_BODY_LIMIT, ClaudeRoute::Registration),
        (HEARTBEAT, SESSION_BODY_LIMIT, ClaudeRoute::Heartbeat),
        (
            DELIVERY_CHECK,
            SESSION_BODY_LIMIT,
            ClaudeRoute::DeliveryCheck,
        ),
        (HOOK, SESSION_BODY_LIMIT, ClaudeRoute::Hook),
        (QUESTION, QUESTION_BODY_LIMIT, ClaudeRoute::Question),
        (
            QUESTION_FINISHED,
            QUESTION_FINISHED_BODY_LIMIT,
            ClaudeRoute::QuestionFinished,
        ),
        (INTERRUPT, SESSION_BODY_LIMIT, ClaudeRoute::Interrupt),
        (MANAGING, MANAGING_BODY_LIMIT, ClaudeRoute::Managing),
    ];
    let reviewing = REVIEWING.iter().map(|(tool, path)| {
        (
            path.as_str(),
            MAX_TOOL_BODY_BYTES,
            ClaudeRoute::Reviewing(*tool),
        )
    });
    declared
        .into_iter()
        .chain(reviewing)
        .map(|(path, body_limit, route)| Route {
            method: Method::Post,
            path,
            body_limit,
            access: RouteAccess::Bridge,
            handler: Arc::new(Handler {
                routes: routes.clone(),
                route,
            }),
        })
        .collect()
}

/// The registration reply's review and run, which `lead` leads.
fn selection(lead: &LeadTarget) -> ReviewSelection {
    ReviewSelection::WithLead {
        review_id: lead.review_id().clone(),
        run_id: lead.run_id().clone(),
        lead_session_key: lead.session_key().clone(),
    }
}

fn absolute(path: PathBuf) -> Result<AbsolutePath> {
    AbsolutePath::from_canonical(path).map_err(|_| Error::InvalidRequest)
}

fn parse<T: std::str::FromStr>(value: &str) -> Result<T> {
    value.parse().map_err(|_| Error::InvalidRequest)
}
