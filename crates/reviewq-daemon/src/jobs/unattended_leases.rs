//! Settling the hand-overs whose plugin is gone, for the agents that fetch their messages.

use std::time::Duration;

use reviewq_core::Core;
use reviewq_core::sessions::settle_unattended;
use reviewq_protocol::ids::ProviderId;
use tokio::sync::watch;

use super::deliver_messages::wait_until_due;

/// The longest wait between two passes. A plugin seen live at one pass may be gone at the
/// next, and no commit says so.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

/// Part 4 of the arrival rule for `agent`: settles its hand-overs whose plugin is gone at the
/// paced reads' pace, and looks again at least every `LONGEST_WAIT`, until shutdown.
pub(super) async fn settle_leases(
    core: Core,
    agent: ProviderId,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let due = settle_unattended(&core, &agent).await.ok().flatten();
        tokio::select! {
            () = wait_until_due(due) => {}
            () = tokio::time::sleep(LONGEST_WAIT) => {}
            result = shutdown.changed() => if result.is_err() || *shutdown.borrow() { break; },
        }
    }
}
