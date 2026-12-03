//! What the command-line program learns from an agent's own environment, and how an agent's
//! steps outside the service reach it.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::ResourceId;

use crate::providers::agents::installer::InstallFailure;

/// What a command run inside an agent's session proves about it: the route that tells its
/// registered lead, the body that names the session there, and the tool call the command runs
/// inside.
pub struct TerminalClaim {
    /// The path under `/api/v1` the body is posted to, the agent's own constant.
    pub registration_route: &'static str,
    pub body: serde_json::Value,
    pub call: ResourceId,
    /// Printed when the route refuses.
    pub unregistered: &'static str,
}

/// The running service, as the command-line program reaches it for an agent.
pub trait DaemonClient: Send + Sync {
    /// One signed GET of a path under `/api/v1` that the agent declares, such as Codex's
    /// hooks route; the reply's bytes.
    fn control_get(&self, path: &'static str) -> BoxFuture<'_, Result<Vec<u8>, InstallFailure>>;
}
