//! The background jobs. One scheduler starts each of them once start-up made the service
//! operational, and at shutdown stops them all and waits for each to end, before core closes.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::Core;
use reviewq_core::providers::agents::installer::InstallLock;
use reviewq_core::providers::agents::provider::AgentProvider;
use reviewq_core::sessions::DELIVERY;
use reviewq_platform::desktop::windows::WindowsDesktop;
use reviewq_protocol::ids::ProviderId;
use reviewq_store::events::Subscription;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::Error;
use crate::http::desktop_channel::BrowserDesktop;
use crate::installation::{AfterStart, Installation};

mod deliver_messages;
mod desktop_notifications;
mod refresh_queue;
mod resume_launches;
mod unattended_leases;
mod workflow;

/// What start-up settled for the jobs.
pub(crate) struct JobContext {
    /// A validation run: the workflow tick only settles.
    pub(crate) validation: bool,
    /// How often the queue refreshes; `None` when it never refreshes on a timer.
    pub(crate) poll_interval: Option<Duration>,
    /// Wakes the queue's refresh when Settings are saved. Subscribed before the service
    /// listens, so a save made before the jobs start still wakes it.
    pub(crate) settings_saved: Subscription,
    pub(crate) shutdown: watch::Receiver<bool>,
    /// The agents ReviewQ delivers messages to itself, each with its own loop.
    pub(crate) senders: Vec<ProviderId>,
    /// The agents that fetch their messages, each with its own pass over the hand-overs whose
    /// plugin is gone.
    pub(crate) fetchers: Vec<ProviderId>,
    /// Desktop notifications, when they are on.
    pub(crate) desktop: Option<DesktopSenders>,
    /// The installed service's repairs after its start.
    pub(crate) repairs: Option<Repairs>,
}

/// Where a due desktop notification goes: an open browser page first, then the Windows sender
/// or `notify-send`, whose links point at the browser address.
pub(crate) struct DesktopSenders {
    pub(crate) browser: SocketAddr,
    pub(crate) page: BrowserDesktop,
    pub(crate) windows: Result<Option<WindowsDesktop>, Error>,
}

/// What the installed service puts back after it starts.
pub(crate) struct Repairs {
    pub(crate) installation: Arc<dyn Installation>,
    /// The address each agent's repair writes for ReviewQ's MCP server.
    pub(crate) mcp_url: String,
    /// Each listed agent's program, in the list's order, when its home folder is there too.
    pub(crate) commands: Vec<Option<PathBuf>>,
    /// The agents whose hooks ReviewQ trusts, each with its program.
    pub(crate) hook_trusts: Vec<Arc<dyn AgentProvider>>,
}

/// Every running job.
pub(crate) struct Scheduler {
    running: JoinSet<()>,
}

impl Scheduler {
    /// Starts the jobs `context` calls for: the resume of launches saved in line, the settling
    /// task, the queue's timed refresh, one delivery loop per sending agent, one pass per
    /// fetching agent, the workflow tick, desktop notifications, then the installed service's
    /// repairs. Called once the service is operational.
    pub(crate) fn start(core: &Arc<Core>, context: JobContext) -> Self {
        let JobContext {
            validation,
            poll_interval,
            settings_saved,
            shutdown,
            senders,
            fetchers,
            desktop,
            repairs,
        } = context;
        let mut running = JoinSet::new();
        running.spawn(resume_launches::resume_saved_launches(Core::clone(core)));
        running.spawn(reviewq_core::settling::run(
            Core::clone(core),
            shutdown.clone(),
        ));
        if let Some(interval) = poll_interval {
            running.spawn(refresh_queue::poll_source(
                Core::clone(core),
                interval,
                settings_saved,
                shutdown.clone(),
            ));
        }
        for agent in senders {
            running.spawn(deliver_messages::dispatch_deliveries(
                Core::clone(core),
                agent,
                core.subscribe(&[DELIVERY]),
            ));
        }
        for agent in fetchers {
            running.spawn(unattended_leases::settle_leases(
                Core::clone(core),
                agent,
                shutdown.clone(),
            ));
        }
        running.spawn(workflow::run(Arc::clone(core), validation, shutdown));
        if let Some(desktop) = desktop {
            running.spawn(desktop_notifications::prepare(
                Arc::clone(core),
                desktop.browser,
                desktop.page,
                desktop.windows,
            ));
        }
        if let Some(repairs) = repairs {
            let installation = repairs.installation;
            running.spawn(installation.repair_start_socket());
            let lock: Arc<dyn InstallLock> = Arc::new(AfterStart(installation.clone()));
            for (agent, command) in AGENT_PROVIDERS.iter().zip(repairs.commands) {
                if let Some(mut cx) = installation.agent_context(agent.descriptor, command) {
                    cx.mcp_url = Some(repairs.mcp_url.clone());
                    running.spawn(agent.installer.repair_after_start(cx, lock.clone()));
                }
            }
            for agent in repairs.hook_trusts {
                running.spawn(check_hooks(agent, installation.clone()));
            }
        }
        Self { running }
    }

    /// Stops every job and waits until each has ended.
    pub(crate) async fn stop(mut self) {
        self.running.shutdown().await;
    }
}

/// Trusts ReviewQ's hooks in `agent` again when an update of the agent or a moved entry left
/// them untrusted. A running install trusts them itself and says so, so this waits for it.
async fn check_hooks(agent: Arc<dyn AgentProvider>, installation: Arc<dyn Installation>) {
    installation.wait_unlocked().await;
    if let Some(trust) = agent.hook_trust() {
        let _ = trust.approve_hooks().await;
    }
}
