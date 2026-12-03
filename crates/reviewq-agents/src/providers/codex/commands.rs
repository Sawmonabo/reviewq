//! What Codex's commands read and print: the session a command runs in, the help of
//! `reviewq link`, and the two notices about ReviewQ's hooks.

use reviewq_core::providers::agents::commands::TerminalClaim;
use reviewq_protocol::ids::{AgentSessionId, ResourceId};

use crate::providers::codex::routes::REGISTRATION;

/// The help line of `reviewq link`, as printed: a command's help line ends without a full
/// stop.
pub const LINK_ABOUT: &str =
    "Link the current Codex terminal to an exact review without opening a browser";

/// Shown by `reviewq link` when Codex does not trust ReviewQ's hooks and could not be made
/// to, and by the installer when it could not make Codex trust them while no Codex `Stop`
/// hook has reported on this installation.
pub const HOOKS_PENDING: &str = "The ReviewQ hooks have not run in Codex yet: open /hooks in Codex to review and trust them. Until then ReviewQ still saves a review's findings and sections, the lead can still submit it, and a review that is not submitted still shows as unfinished; only the end-of-turn reminder and the reminder after compaction are missing.";

/// Shown by `reviewq link` when Codex trusts ReviewQ's hooks but ReviewQ has a reason to
/// believe the linked conversation does not run them and no hook has reported from it:
/// Codex's daemon holds it without them even after a reload, or it was created before ReviewQ
/// last wrote that trust and the daemon cannot show it. A Codex conversation loads its hooks when
/// Codex opens it, and ReviewQ reloads them only in the conversations the daemon holds.
pub const HOOKS_RESTART: &str = "ReviewQ's hooks may not run in this Codex conversation yet. Codex loads a conversation's hooks when it opens the conversation, and this one may have been opened before they were approved; it runs them once Codex opens it again, for example after Codex restarts. Until then it misses the end-of-turn reminder and the reminder after compaction.";

/// The Codex conversation and tool call this process runs inside, from `CODEX_THREAD_ID` and
/// `CODEX_TOOL_CALL_ID`, read in that order.
pub(crate) fn current_session() -> Result<TerminalClaim, &'static str> {
    let thread: AgentSessionId = std::env::var("CODEX_THREAD_ID")
        .ok()
        .and_then(|id| id.parse().ok())
        .ok_or("Run this command from the registered Codex conversation.")?;
    let call = std::env::var("CODEX_TOOL_CALL_ID")
        .ok()
        .and_then(|id| ResourceId::new(&id).ok())
        .ok_or("Run this command inside the original Codex tool call.")?;
    Ok(TerminalClaim {
        registration_route: REGISTRATION,
        body: serde_json::json!({"protocolVersion":1,"threadId":thread.as_str()}),
        call,
        unregistered: "This Codex conversation has no verified ReviewQ lead. Use reviewq link with the review target.",
    })
}
