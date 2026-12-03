//! The service's HTTP side: the state every route reads, the router, its checks, its routes
//! and its error replies.

use std::path::PathBuf;
use std::sync::Arc;

use reviewq_agents::Dispatcher;
use reviewq_core::actor::Actor;
use reviewq_core::{Core, Error};
use reviewq_protocol::ids::numbers::EventCursor;
use tokio::sync::{Notify, Semaphore, watch};

use crate::diagrams;
use crate::startup::StartupState;
use crate::system::System;
use auth::Auth;
use desktop_channel::BrowserDesktop;

mod agent_callbacks;
pub(crate) mod auth;
pub(crate) mod desktop_channel;
mod error;
mod events;
mod extract;
pub mod listener;
mod mcp;
mod middleware;
pub(crate) mod reply;
pub(crate) mod router;
mod routes;

/// The stopped page's one installed marker, as the web build writes it. Only the installed
/// service turns the Start button on, by swapping it.
pub const INSTALLED_OFF: &str = "data-installed=\"off\"";
/// The one empty element of `index.html` that the provider lists are written into.
pub const PROVIDER_LISTS_ELEMENT: &str =
    r#"<script type="application/json" id="provider-lists"></script>"#;

/// What every route reads: core, the browser and control checks, the drawing service, the
/// desktop channel, the System page's controls and the service's own signals.
pub(crate) struct ApiState {
    /// The running core: it seals and opens page cursors.
    pub(crate) core: Core,
    /// Asks the queue's timed refresh to run now.
    pub(crate) refresh_wakeup: Arc<Notify>,
    pub(crate) drawings: diagrams::Cache,
    pub(crate) browser_desktop: Option<BrowserDesktop>,
    pub(crate) system: Option<Arc<System>>,
    pub(crate) stopped_page: PathBuf,
    pub(crate) commits: watch::Receiver<u64>,
    pub(crate) shutdown: watch::Receiver<bool>,
    pub(crate) startup: watch::Receiver<StartupState>,
    pub(crate) event_slots: Arc<Semaphore>,
    pub(crate) auth: Auth,
    /// The way in for agent tool calls, shared by `/mcp` and the agents' own tool routes.
    pub(crate) dispatcher: Arc<Dispatcher>,
}

impl ApiState {
    /// The newest event cursor the store has committed.
    fn committed(&self) -> Result<EventCursor, Error> {
        EventCursor::try_from(*self.commits.borrow()).map_err(|_| Error::Internal)
    }

    async fn head(&self) -> Result<EventCursor, Error> {
        let snapshot = self
            .core
            .settings()
            .workspace(Actor::local_operator())
            .await?;
        Ok(snapshot.cursor)
    }
}
