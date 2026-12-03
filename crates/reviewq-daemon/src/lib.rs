//! The ReviewQ service: from what the command settled, it binds the loopback listeners, opens
//! core, builds the providers, serves until it is asked to stop, recovers unfinished work, runs
//! the background jobs and shuts down.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use reviewq_agents::{AGENT_PROVIDERS, Dispatcher, chosen_home, default_executable};
use reviewq_core::Core;
use reviewq_core::providers::Registries;
use reviewq_core::providers::agents::installer::InstallLock;
use reviewq_core::providers::agents::provider::AgentProvider;
use reviewq_core::providers::agents::registry::AgentRegistry;
use reviewq_core::providers::agents::services::{
    AgentRuntime, AgentServices, AgentStore, ToolDispatch,
};
use reviewq_core::providers::git_hosting::registry::GitHostingRegistry;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::HttpClient;
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistry;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::sessions::DELIVERY;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
use reviewq_platform::{folders, wsl};
use reviewq_protocol::api::system::SystemMode;
use reviewq_utils::fs::AbsolutePath;
use tokio::net::TcpListener;
use tokio::sync::{Notify, Semaphore, watch};

use diagrams::DrawingRenderer;
use endpoint::{RUNTIME, ServiceEndpoint, ServiceIdentity, data_dir_id, executable_file, publish};
use http::ApiState;
use http::desktop_channel::BrowserDesktop;
use installation::{AfterStart, Installation};
use runtime_settings::Settings;
use startup::StartupState;

pub mod agent_key;
mod diagrams;
pub mod endpoint;
pub mod http;
pub mod installation;
mod jobs;
pub mod runtime_settings;
mod startup;
mod system;

/// The store format number that the release record and `reviewq status` carry.
const STORE_FORMAT: i64 = 2;

/// Why the service could not start or stopped with an error: a sentence `reviewq` prints.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// What the command settled before the service binds its listeners.
pub struct Options {
    /// The canonical data directory, which holds the store and `service.json`.
    pub data_dir: PathBuf,
    /// The built web files.
    pub web: PathBuf,
    /// The previous release's web assets, which a tab it served may still ask for.
    pub retained_assets: Option<PathBuf>,
    /// The port both loopback listeners use; 0 lets the system choose.
    pub port: u16,
    /// The step a port-in-use message names.
    pub port_hint: String,
    pub validation: bool,
    /// `runtime.json`, read once before the listeners.
    pub settings: Settings,
    /// The WSL distribution `serve` names, which comes before the setting's.
    pub wsl_distribution: Option<String>,
    /// The SHA-256 verifier of the agent key, the bearer `/mcp` admits.
    pub agent_verifier: [u8; 32],
    /// The running executable's digest.
    pub build_digest: String,
    /// The installation this service runs in.
    pub installation: Arc<dyn Installation>,
}

/// Serves until a stop signal, a Quit or the installer stops the service, then shuts down.
pub async fn run(options: Options) -> Result<(), Error> {
    let Options {
        data_dir,
        web,
        retained_assets,
        port,
        port_hint,
        validation,
        settings,
        wsl_distribution,
        agent_verifier,
        build_digest,
        installation,
    } = options;
    let (v4, v6) = http::listener::listeners(port, &port_hint)?;
    let browser = v4.local_addr()?;
    let native = v6
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()?
        .unwrap_or(browser);
    let mut cursor_key = [0_u8; 32];
    getrandom::fill(&mut cursor_key).map_err(|_| reviewq_core::Error::Internal)?;
    let distribution = if validation {
        None
    } else {
        wsl_distribution
            .or(settings.wsl_distribution.clone())
            .filter(|value| !value.is_empty())
            .or_else(wsl::distribution)
    };
    // Only the installed service has the context of the agents' install steps.
    let installed = installation.mode() == SystemMode::Installed;
    let (shutdown, wait) = watch::channel(false);
    // What each agent finds here, in the list's order: its program and home folder, neither in
    // a validation run.
    let found = AGENT_PROVIDERS
        .iter()
        .map(|agent| {
            let descriptor = agent.descriptor;
            AgentRuntime {
                command: default_executable(
                    descriptor.id,
                    settings.command(descriptor.command_config_key),
                    validation,
                ),
                home: (!validation)
                    .then(|| chosen_home(&descriptor.home))
                    .flatten()
                    .filter(|home| home.is_dir()),
                wsl_distribution: distribution.clone(),
                installed: installation.agent_context(descriptor, None),
                shutdown: wait.clone(),
            }
        })
        .collect::<Vec<_>>();
    // Sends need an agent set up here.
    let sends_allowed = !validation
        && AGENT_PROVIDERS
            .iter()
            .zip(&found)
            .any(|(agent, runtime)| (agent.present)(runtime));
    // Each agent's program for its repair after the start, when its home folder is there too.
    let repair_commands = found
        .iter()
        .map(|runtime| runtime.command.clone().filter(|_| runtime.home.is_some()))
        .collect::<Vec<_>>();
    let store = Arc::new(
        Core::open(reviewq_core::Options {
            database: AbsolutePath::from_canonical(data_dir.join("reviewq.sqlite3"))?,
            cursor_key,
            sends_allowed,
            validation,
            stopping: wait.clone(),
        })
        .await?,
    );
    let identity = store.store().identity();
    let store_id = identity.store_id.to_string();
    installation.check_store(&store_id, STORE_FORMAT)?;
    let endpoint = ServiceEndpoint::new(
        browser,
        native,
        ServiceIdentity {
            build_digest,
            executable_file: executable_file()?,
            profile_id: data_dir_id(&data_dir),
            store_id: store_id.clone(),
            store_application_id: identity.application_id,
            store_schema: STORE_FORMAT,
        },
    )?;
    let network = Arc::new(HttpClient::new()?);
    let issue_trackers = IssueTrackerRegistry::new(
        ISSUE_TRACKER_PROVIDERS,
        &IssueTrackerServices {
            http: network.clone(),
            validation,
        },
    )?;
    let is_key: Arc<dyn Fn(&str) -> bool + Send + Sync> = match issue_trackers.iter().next() {
        Some(tracker) => {
            let tracker = tracker.clone();
            Arc::new(move |text| tracker.is_key(text))
        }
        None => Arc::new(|_| false),
    };
    let git_hosting = GitHostingRegistry::new(
        GIT_HOSTING_PROVIDERS,
        &GitHostingServices {
            http: network,
            scratch_dir: data_dir.clone(),
            validation,
            is_key,
        },
    )?;
    // One dispatcher for every agent tool call: `/mcp` and an agent's managing route share its
    // places.
    let dispatcher = Arc::new(Dispatcher::new(Core::clone(&store), endpoint.browser()));
    let tools: Weak<dyn ToolDispatch> = Arc::<Dispatcher>::downgrade(&dispatcher);
    // The registry holds every listed agent, in the list's order, each built from what it
    // found here; an agent this installation lacks is registered absent. No agent keeps core
    // or the dispatcher alive.
    let agents = AgentRegistry::new(
        AGENT_PROVIDERS
            .iter()
            .zip(found)
            .map(|(agent, runtime)| {
                (agent.build)(AgentServices {
                    core: store.downgrade(),
                    tools: tools.clone(),
                    store: AgentStore::new(&store),
                    runtime,
                })
            })
            .collect::<Result<_, _>>()?,
    )?;
    store.install_providers(Registries::new(agents, git_hosting, issue_trackers)?)?;
    // The provider names every text an agent reads from a tool gives, built once and held by
    // core; the dispatcher makes the validators and the MCP tool list from them.
    store.install_tool_names(store.providers()?.tool_names()?)?;
    dispatcher.prepare(store.tool_names()?)?;
    // One send loop for each agent ReviewQ sends to itself, while sends are allowed and the
    // agent has its program.
    let senders = store
        .providers()?
        .agents()
        .iter()
        .filter(|agent| {
            sends_allowed && agent.provider.has_program() && agent.provider.direct_send().is_some()
        })
        .map(|agent| agent.provider.descriptor().id.parse::<HostProvider>())
        .collect::<Result<Vec<_>, _>>()?;
    // Each agent ReviewQ trusts the hooks of, when it has its program.
    let hook_trusts = store
        .providers()?
        .agents()
        .iter()
        .filter(|agent| agent.provider.has_program() && agent.provider.hook_trust().is_some())
        .map(|agent| Arc::clone(&agent.provider))
        .collect::<Vec<_>>();
    let (activate, startup) = watch::channel(StartupState::Verifying);
    let browser_desktop =
        (!validation && settings.desktop_notifications).then(BrowserDesktop::default);
    let windows = installation.windows_sender();
    let chromium = settings
        .chromium_command
        .as_deref()
        .and_then(folders::find_executable);
    let drawing_renderer = {
        let (web, data_dir) = (web.clone(), data_dir.clone());
        tokio::task::spawn_blocking(move || diagrams::Chromium::open(chromium, web, data_dir))
            .await
            .ok()
            .flatten()
            .map(|browser| Arc::new(browser) as Arc<dyn DrawingRenderer>)
    };
    let state = Arc::new(ApiState {
        core: Core::clone(&store),
        refresh_wakeup: Notify::new(),
        drawings: diagrams::Cache::new(drawing_renderer, wait.clone()),
        browser_desktop: browser_desktop.clone(),
        system: Some(Arc::new(system::System::new(
            &data_dir,
            installation.clone(),
            shutdown.clone(),
        ))),
        stopped_page: web.join("stopped.html"),
        commits: store.store().watch_events(),
        shutdown: wait.clone(),
        startup: startup.clone(),
        event_slots: Arc::new(Semaphore::new(32)),
        auth: http::auth::Auth::new(endpoint.clone())?,
        dispatcher,
    });
    tokio::spawn(jobs::resume_launches::resume_saved_launches(
        state.clone(),
        startup.clone(),
    ));
    if !validation {
        tokio::spawn(jobs::refresh_queue::poll_source(
            state.clone(),
            Duration::from_secs(settings.poll_seconds),
            startup,
        ));
    }
    let router = http::router::router(state, &web, retained_assets.as_deref(), agent_verifier)?;
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    installation.publish_bridge(&endpoint)?;
    publish(&data_dir, &endpoint)?;
    let stop_signal = shutdown.clone();
    let stop = tokio::spawn(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        stop_signal.send_replace(true);
    });
    let mut listeners = tokio::task::JoinSet::new();
    listeners.spawn(http::listener::serve(v4, router.clone(), wait.clone()));
    if let Some(v6) = v6 {
        listeners.spawn(http::listener::serve(v6, router, wait.clone()));
    }
    let start = startup::recover(
        &store,
        installation.as_ref(),
        &store_id,
        browser_desktop.is_some(),
        &activate,
        &wait,
    )
    .await;
    let mut workers = Vec::new();
    if matches!(&start, Ok(true)) {
        for agent in senders {
            workers.push(tokio::spawn(jobs::deliver_messages::dispatch_deliveries(
                (*store).clone(),
                agent,
                store.subscribe(&[DELIVERY]),
            )));
        }
        workers.push(tokio::spawn(jobs::workflow::run(
            store.clone(),
            validation,
            wait.clone(),
        )));
        if let Some(desktop) = browser_desktop {
            workers.push(jobs::desktop_notifications::start(
                store.clone(),
                browser,
                desktop,
                windows,
            ));
        }
        if installed {
            workers.push(tokio::spawn(installation.repair_start_socket()));
            let lock: Arc<dyn InstallLock> = Arc::new(AfterStart(installation.clone()));
            for (agent, command) in AGENT_PROVIDERS.iter().zip(repair_commands) {
                if let Some(mut cx) = installation.agent_context(agent.descriptor, command) {
                    cx.mcp_url = Some(endpoint.mcp_url());
                    workers.push(tokio::spawn(
                        agent.installer.repair_after_start(cx, lock.clone()),
                    ));
                }
            }
            for agent in hook_trusts {
                workers.push(tokio::spawn(check_hooks(agent, installation.clone())));
            }
        }
        startup::operational(&activate);
        println!("ReviewQ http://{browser}/");
    } else {
        shutdown.send_replace(true);
    }
    while listeners.join_next().await.is_some() {}
    stop.abort();
    for worker in workers {
        worker.abort();
        let _ = worker.await;
    }
    fs::remove_file(data_dir.join(RUNTIME))?;
    store.close().await?;
    installation.clear_bridge(&endpoint)?;
    start.map(|_| ())
}

/// Trusts ReviewQ's hooks in `agent` again when an update of the agent or a moved entry left
/// them untrusted. A running install trusts them itself and says so, so this waits for it.
async fn check_hooks(agent: Arc<dyn AgentProvider>, installation: Arc<dyn Installation>) {
    installation.wait_unlocked().await;
    if let Some(trust) = agent.hook_trust() {
        let _ = trust.approve_hooks().await;
    }
}
