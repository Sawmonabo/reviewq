//! Offering each due desktop notification: to an open browser page first, then to the Windows
//! sender or `notify-send`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use reviewq_core::Core;
use reviewq_core::Error;
use reviewq_core::notifications::{DESKTOP, DesktopClaim, DesktopFallback, DesktopReason};
use reviewq_platform::desktop::{DesktopOutcome, windows::WindowsDesktop};
use reviewq_platform::folders::find_executable;
use reviewq_utils::text::with_full_stop;

use crate::http::desktop_channel::{BrowserDesktop, BrowserOffer};

struct Desktop {
    store: Arc<Core>,
    browser: BrowserDesktop,
    fallback: Option<DesktopFallback>,
}

impl Desktop {
    /// Offers the claim to an open browser page first, and sends it to the desktop when no
    /// page shows it.
    async fn send(&self, claim: DesktopClaim) -> Result<DesktopOutcome, Error> {
        let offer = self.browser.offer(&claim).await;
        let current = if matches!(offer, BrowserOffer::Unavailable) {
            claim.clone()
        } else {
            let Some(current) = self
                .store
                .notifications()
                .refresh_desktop_claim(claim.clone())
                .await?
            else {
                return Ok(DesktopOutcome::NotStarted(
                    DesktopReason::NoLongerUnread.as_str(),
                ));
            };
            current
        };
        // A changed representative or member count requires fresh desktop text.
        if let BrowserOffer::Accepted(display) = offer
            && current.notification == claim.notification
            && current.event_count == claim.event_count
            && current.label == claim.label
            && let Some(result) = display.show().await
        {
            return Ok(result);
        }
        match &self.fallback {
            Some(fallback) => Ok(fallback.send(&current).await),
            None => Ok(DesktopOutcome::NotStarted(
                DesktopReason::ClientUnavailable.as_str(),
            )),
        }
    }
}

/// Picks the desktop sender and subscribes to desktop notification changes at once; the
/// returned loop offers each due notification until the scheduler stops it.
pub(super) fn prepare(
    store: Arc<Core>,
    address: SocketAddr,
    browser: BrowserDesktop,
    windows: Result<Option<WindowsDesktop>, crate::Error>,
) -> impl Future<Output = ()> + Send + 'static {
    let fallback = match windows {
        Ok(Some(windows)) => DesktopFallback::windows(address, windows),
        Ok(None) => {
            let executable = find_executable("notify-send")
                .unwrap_or_else(|| PathBuf::from("/usr/bin/notify-send"));
            DesktopFallback::linux(address, executable)
        }
        Err(error) => {
            eprintln!(
                "ReviewQ notification fallback unavailable. {}",
                with_full_stop(&error.to_string())
            );
            None
        }
    };
    let notifier = Desktop {
        store: store.clone(),
        browser,
        fallback,
    };
    let mut commits = store.subscribe(&[DESKTOP]);
    async move {
        loop {
            commits.mark_seen();
            let notifications = store.notifications();
            match notifications
                .dispatch_desktop(|claim| notifier.send(claim))
                .await
            {
                Ok(true) => continue,
                Ok(false) => {}
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            }
            let due = match notifications.next_desktop_due().await {
                Ok(due) => due,
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            tokio::select! {
                result = commits.changed() => if result.is_err() { break; },
                () = super::deliver_messages::wait_until_due(due) => {},
            }
        }
    }
}
