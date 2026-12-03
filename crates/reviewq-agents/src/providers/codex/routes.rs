//! Codex's routes under `/api/v1`: each path once, which the service mounts and the command
//! line posts to.

use serde::{Deserialize, Serialize};

/// Links the Codex conversation a person runs `reviewq link` in to a review.
pub const LINK: &str = "/native/codex/link";
/// The registered lead of a Codex conversation, which `reviewq action` asks for.
pub const REGISTRATION: &str = "/native/codex/registration";
/// Whether Codex's stop hook has reported on this installation; a signed control read the
/// installer makes.
pub const HOOKS: &str = "/control/codex-hooks";

/// The reply of `HOOKS`: whether Codex's stop hook has ever reported on this installation,
/// which the installer reads to say, until it has, that the hooks still await the user's trust.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HookReports {
    pub stop_hook_reported: bool,
}
