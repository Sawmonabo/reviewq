//! What the command-line program learns from an agent's own environment, and how an agent's
//! steps outside the service reach it.

use std::time::Duration;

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
    /// The signed status check, then one POST of the request's body to its path under
    /// `/api/v1`, with the bridge credential and, when given, the session proof. Fails when the
    /// service is not this installation's ready service or either request fails; a refusal is
    /// a reply with its status.
    fn post(&self, request: DaemonRequest) -> BoxFuture<'_, Result<DaemonReply, InstallFailure>>;

    /// One signed GET of a path under `/api/v1` that the agent declares, such as Codex's
    /// hooks route; the reply's bytes.
    fn control_get(&self, path: &'static str) -> BoxFuture<'_, Result<Vec<u8>, InstallFailure>>;

    /// The dashboard's address, for a link's URL.
    fn browser_address(&self) -> Result<String, InstallFailure>;
}

/// One POST an agent's command makes.
pub struct DaemonRequest {
    /// The route's path under `/api/v1`, a constant of the folder that declares it.
    pub path: String,
    pub body: Vec<u8>,
    /// The session proof the agent's plugin carries, sent in its header.
    pub proof: Option<String>,
    /// The longest reply read.
    pub reply_limit: usize,
    /// How long each request may take, the status check's included.
    pub per_try: RequestLimit,
}

/// How long one request of a command may take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestLimit {
    /// The client's own limit.
    Client,
    /// This long.
    Within(Duration),
    /// No limit: the wait around the call bounds it, and a held question has none.
    Unbounded,
}

/// The service's answer to a `DaemonRequest`.
pub struct DaemonReply {
    pub status: u16,
    pub body: Vec<u8>,
}
