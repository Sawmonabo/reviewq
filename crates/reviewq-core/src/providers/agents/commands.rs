//! What the command-line program learns from an agent's own environment.

use reviewq_protocol::ids::ResourceId;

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
