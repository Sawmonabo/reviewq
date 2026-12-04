//! Codex's routes under `/api/v1`: each path once, which the service mounts and the commands
//! post to. Its hooks ask at the end of every turn whether the turn may end, and after
//! compaction for the reminder; `reviewq link` links a conversation and `reviewq action` asks
//! for its lead; the installer asks whether the stop hook has ever reported. The stop check,
//! the reminder and the hooks read answer whether or not this installation has Codex.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use futures_util::future::BoxFuture;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{AgentSessions, HookApproval};
use reviewq_core::providers::agents::routes::{
    Method, Route, RouteAccess, RouteHandler, RouteRequest, reply,
};
use reviewq_core::providers::agents::services::{AgentStore, ReportCallbacks};
use reviewq_core::sessions::{HookSession, ProvenLink, link_proven};
use reviewq_core::{Error, Result, WeakCore};
use reviewq_protocol::api::queue::ReviewSelection;
use reviewq_protocol::ids::{AgentSessionId, PageCursor, ResourceId};
use reviewq_protocol::tools::calls::{CompactionReply, CompactionRequest, StopCheckRequest};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::link::{HooksNotice, Linked, protocol};
use crate::providers::codex::Codex;
use crate::providers::codex::descriptor::DESCRIPTOR;

/// Links the Codex conversation a person runs `reviewq link` in to a review.
pub(crate) const LINK: &str = "/agents/codex/link";
/// The registered lead of a Codex conversation, which `reviewq action` asks for.
pub(crate) const REGISTRATION: &str = "/agents/codex/registration";
/// Whether Codex's stop hook has reported on this installation; a signed control read the
/// installer makes.
pub(crate) const HOOKS: &str = "/agents/codex/hooks";
/// The longest reply of the hooks route.
pub(crate) const HOOKS_REPLY_LIMIT: usize = 8 * 1024;
/// Codex's `Stop` hook asks whether the conversation's turn may end.
pub(crate) const STOP_CHECK: &str = "/agents/codex/stop-check";
/// Codex's `SessionStart` hook after compaction asks for the reminder.
pub(crate) const REMINDER: &str = "/agents/codex/reminder";
/// Largest body of the link, registration, stop check and reminder.
const MAX_HOOK_BODY_BYTES: usize = 4 * 1024;

/// What Codex's routes share: core while it is open, whose review sources a link resolves its
/// target in, the conversations whose hooks reported, and Codex when this installation has it.
struct CodexRoutes {
    core: WeakCore,
    store: AgentStore,
    reported: ReportedThreads,
    /// Set once the stored report of the stop hook is known, so later stop requests read
    /// nothing for it. Nothing removes the stored report while the service runs.
    stop_hook_noted: AtomicBool,
    codex: Weak<Codex>,
}

impl CodexRoutes {
    /// Codex, when this installation has it; `Unavailable` otherwise.
    fn present(&self) -> Result<Arc<Codex>> {
        self.codex.upgrade().ok_or(Error::Unavailable)
    }

    /// Links the conversation the body names to its target, after Codex proves it. A target
    /// ticket whose lookup has not finished answers the cursor the same body goes on from.
    async fn link(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let command: LinkCommand = request.decode()?;
        protocol(command.protocol_version)?;
        let core = self.core.upgrade()?;
        let source = core.settings().reader().await?;
        let codex = self.present()?;
        let thread: AgentSessionId = command
            .thread_id
            .parse()
            .map_err(|_| Error::InvalidRequest)?;
        let proof = codex.prove(thread.clone()).await?;
        if !DESCRIPTOR.owns(proof.binding.identity().provider()) {
            return Err(Error::Forbidden);
        }
        let linked = link_proven(
            &core,
            source.as_ref(),
            proof,
            command.target,
            command.cursor,
        );
        match linked.await? {
            ProvenLink::Linked(linked) => {
                let notice = self.hooks_notice(&codex, thread).await;
                let rules = core.reports().rules()?;
                reply(&Linked::new(&linked.value, rules.standing_rule(), notice))
            }
            ProvenLink::Unfinished(unfinished) => reply(&unfinished),
        }
    }

    /// The registered lead of the conversation the body names, after Codex proves it.
    async fn registration(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let input: CodexAddress = request.decode()?;
        protocol(input.protocol_version)?;
        let codex = self.present()?;
        let proof = codex
            .prove(input.thread_id.parse().map_err(|_| Error::InvalidRequest)?)
            .await?;
        let registered = self.core.upgrade()?.sessions().lead(proof.binding).await?;
        let lead = registered.value.ok_or(Error::NotFound)?;
        reply(&selection(&lead))
    }

    /// Whether Codex's stop hook has ever reported on this installation.
    async fn hooks(&self) -> Result<Box<RawValue>> {
        let stop_hook_reported = self.store.read(|db| stop_hook_reported(db)).await?;
        reply(&HookReports { stop_hook_reported })
    }

    /// Notes that the conversation's hooks run and that the stop hook reported, then answers
    /// whether its turn may end.
    async fn stop_check(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let request: StopCheckRequest = request.decode()?;
        let thread = thread(&request.thread_id)?;
        self.reported.record(&thread);
        self.note_stop_hook().await?;
        let checked = self
            .core
            .upgrade()?
            .stop_check(
                HookSession::Thread(DESCRIPTOR.provider_id()?, thread),
                request.turn_id,
                request.stop_hook_active,
            )
            .await?;
        reply(&checked)
    }

    /// Notes that the conversation's hooks run, then answers with the reminder after
    /// compaction, empty when it leads no review. Codex shows a hook's text whole up to 10,000
    /// bytes, past which it saves the text to a file and shows a preview; the reminder's byte
    /// bound stays below it.
    async fn reminder(&self, request: RouteRequest) -> Result<Box<RawValue>> {
        let request: CompactionRequest = request.decode()?;
        let thread = thread(&request.thread_id)?;
        self.reported.record(&thread);
        let core = self.core.upgrade()?;
        let session = HookSession::Thread(DESCRIPTOR.provider_id()?, thread);
        let text = core.reminder(session).await?;
        reply(&CompactionReply {
            text: text.unwrap_or_default(),
        })
    }

    /// Stores that Codex's stop hook has reported, once. The first stop request after a start
    /// reads the row and writes it when it is missing; every later one touches nothing, so a
    /// stop request from a conversation that leads no run stays read-only.
    async fn note_stop_hook(&self) -> Result<()> {
        if self.stop_hook_noted.load(Ordering::Relaxed) {
            return Ok(());
        }
        if !self.store.read(|db| stop_hook_reported(db)).await? {
            self.store
                .write(|tx| {
                    tx.prepare_cached(
                        "INSERT INTO codex_stop_hook_reported(singleton) VALUES(1) ON CONFLICT DO NOTHING",
                    )?
                    .execute([])?;
                    Ok(())
                })
                .await?;
        }
        self.stop_hook_noted.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// What a link tells the person about ReviewQ's hooks in the conversation `thread`, after
    /// asking `codex` to trust them: `Pending` when Codex does not trust them. When it does,
    /// `Restart` only when ReviewQ has a reason to believe the conversation lacks them and no
    /// ReviewQ hook has reported from it: its daemon holds it without them even after a reload
    /// and a look after a pause, or the daemon cannot show it and Codex created it before
    /// ReviewQ last wrote that trust. Otherwise nothing, also whenever a time is unknown. A
    /// hook that reported shows the hooks run there, whatever a list says. Codex does not say
    /// when it opened a conversation, so one created before that write but opened again since
    /// in a Codex process of its own gets the notice until one of its hooks reports. Asks Codex
    /// nothing more when the hooks are not trusted, and in the common case one hook list.
    async fn hooks_notice(&self, codex: &Codex, thread: AgentSessionId) -> Option<HooksNotice> {
        let trusted = matches!(
            codex.approve_own_hooks().await,
            Ok(HookApproval::Approved(_) | HookApproval::AlreadyTrusted)
        );
        if !trusted {
            return Some(HooksNotice::Pending);
        }
        // A hook that reported from the conversation shows that the hooks run there, so the
        // daemon is not asked.
        if self.reported.contains(&thread) {
            return None;
        }
        restart_owed(codex.hooks_live(&thread).await).then_some(HooksNotice::Restart)
    }
}

/// The reply of `HOOKS`: whether Codex's stop hook has ever reported on this installation,
/// which the installer reads to say, until it has, that the hooks still await the user's trust.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HookReports {
    pub(crate) stop_hook_reported: bool,
}

/// What Codex's daemon shows of ReviewQ's hooks in one open conversation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LiveHooks {
    /// The daemon holds the conversation, and it runs each of ReviewQ's hooks.
    Running,
    /// The daemon holds the conversation, and it does not run them even after a reload and a
    /// look after a pause.
    NotRunning,
    /// The daemon cannot show it: it does not hold the conversation, cannot be reached or
    /// cannot list one conversation's hooks. `predates_trust` when the conversation was
    /// created before ReviewQ last wrote Codex's trust in its hooks, so it may have loaded
    /// them untrusted; false whenever either time is unknown.
    Unconfirmed { predates_trust: bool },
}

/// The body of `LINK`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkCommand {
    protocol_version: u16,
    thread_id: String,
    target: String,
    cursor: Option<PageCursor>,
}

/// The body of `REGISTRATION`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexAddress {
    protocol_version: u16,
    thread_id: String,
}

/// The Codex conversations a ReviewQ hook has reported from since the service started, so a
/// link can tell that a conversation the daemon cannot show, such as one Codex runs in its own
/// process, runs the hooks. Kept in memory: after a restart a conversation counts again from
/// its next hook. Past `LIMIT` conversations the record starts over, which can bring back a
/// notice only for a conversation created before the hooks were last trusted.
#[derive(Default)]
struct ReportedThreads(Mutex<HashSet<AgentSessionId>>);

impl ReportedThreads {
    const LIMIT: usize = 4096;

    /// Notes that a ReviewQ hook ran in `thread`.
    fn record(&self, thread: &AgentSessionId) {
        if let Ok(mut threads) = self.0.lock()
            && !threads.contains(thread)
        {
            if threads.len() >= Self::LIMIT {
                threads.clear();
            }
            threads.insert(thread.clone());
        }
    }

    fn contains(&self, thread: &AgentSessionId) -> bool {
        self.0.lock().is_ok_and(|threads| threads.contains(thread))
    }
}

/// One of Codex's routes, answered over the state they share.
struct Handler {
    routes: Arc<CodexRoutes>,
    route: CodexRoute,
}

impl RouteHandler for Handler {
    fn handle(&self, request: RouteRequest) -> BoxFuture<'_, Result<Box<RawValue>>> {
        Box::pin(async move {
            match self.route {
                CodexRoute::Link => self.routes.link(request).await,
                CodexRoute::Registration => self.routes.registration(request).await,
                CodexRoute::Hooks => self.routes.hooks().await,
                CodexRoute::StopCheck => self.routes.stop_check(request).await,
                CodexRoute::Reminder => self.routes.reminder(request).await,
            }
        })
    }
}

#[derive(Clone, Copy)]
enum CodexRoute {
    Link,
    Registration,
    Hooks,
    StopCheck,
    Reminder,
}

/// Codex's five routes over `core` and `store`. `codex` is Codex when this installation has
/// it: without it the link and the registration answer `Unavailable` once the body passes its
/// checks and the sources are read, and the other three answer as with it.
pub(super) fn routes(core: WeakCore, store: AgentStore, codex: Weak<Codex>) -> Vec<Route> {
    let routes = Arc::new(CodexRoutes {
        core,
        store,
        reported: ReportedThreads::default(),
        stop_hook_noted: AtomicBool::new(false),
        codex,
    });
    [
        (
            Method::Post,
            LINK,
            MAX_HOOK_BODY_BYTES,
            RouteAccess::Bridge,
            CodexRoute::Link,
        ),
        (
            Method::Post,
            REGISTRATION,
            MAX_HOOK_BODY_BYTES,
            RouteAccess::Bridge,
            CodexRoute::Registration,
        ),
        (
            Method::Get,
            HOOKS,
            0,
            RouteAccess::Control {
                reply_limit: HOOKS_REPLY_LIMIT,
            },
            CodexRoute::Hooks,
        ),
        (
            Method::Post,
            STOP_CHECK,
            MAX_HOOK_BODY_BYTES,
            RouteAccess::Bridge,
            CodexRoute::StopCheck,
        ),
        (
            Method::Post,
            REMINDER,
            MAX_HOOK_BODY_BYTES,
            RouteAccess::Bridge,
            CodexRoute::Reminder,
        ),
    ]
    .into_iter()
    .map(|(method, path, body_limit, access, route)| Route {
        method,
        path,
        body_limit,
        access,
        handler: Arc::new(Handler {
            routes: routes.clone(),
            route,
        }),
    })
    .collect()
}

/// Whether trusted hooks call for the restart notice in a conversation the daemon showed as
/// `shown`, from which no hook has reported.
fn restart_owed(shown: LiveHooks) -> bool {
    match shown {
        LiveHooks::NotRunning => true,
        LiveHooks::Unconfirmed { predates_trust } => predates_trust,
        LiveHooks::Running => false,
    }
}

/// Whether Codex's stop hook has ever reported on this installation.
fn stop_hook_reported(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM codex_stop_hook_reported)")?
        .query_row([], |row| row.get(0))?)
}

/// The conversation a hook names.
fn thread(id: &ResourceId) -> Result<AgentSessionId> {
    id.as_str().parse().map_err(|_| Error::InvalidRequest)
}

/// The registration reply: the review and run `lead` leads.
fn selection(lead: &LeadTarget) -> ReviewSelection {
    ReviewSelection::WithLead {
        review_id: lead.review_id().clone(),
        run_id: lead.run_id().clone(),
        lead_session_key: lead.session_key().clone(),
    }
}
