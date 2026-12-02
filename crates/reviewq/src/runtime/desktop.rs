use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_core::Core;
use reviewq_core::Error;
use reviewq_core::notifications::{
    DESKTOP, DesktopClaim, DesktopNotifier, DesktopStore, dispatch_desktop,
};
use reviewq_platform::desktop::{DesktopOutcome, windows::WindowsDesktop};
use reviewq_platform::folders::find_executable;
use reviewq_providers::{LinuxDesktopNotifier, WindowsDesktopNotifier};
use reviewq_transport::{BrowserDesktop, BrowserOffer};
use tokio::task::JoinHandle;

struct Desktop {
    store: Arc<Core>,
    browser: BrowserDesktop,
    native: Option<Box<dyn DesktopNotifier>>,
}

pub(super) fn start(
    store: Arc<Core>,
    address: SocketAddr,
    browser: BrowserDesktop,
    windows: Result<Option<WindowsDesktop>, super::Failure>,
) -> JoinHandle<()> {
    let native: Option<Box<dyn DesktopNotifier>> = match windows {
        Ok(Some(windows)) => WindowsDesktopNotifier::new(address, windows)
            .map(|sender| Box::new(sender) as Box<dyn DesktopNotifier>),
        Ok(None) => {
            let executable = find_executable("notify-send")
                .unwrap_or_else(|| PathBuf::from("/usr/bin/notify-send"));
            LinuxDesktopNotifier::new(address, executable)
                .map(|sender| Box::new(sender) as Box<dyn DesktopNotifier>)
        }
        Err(error) => {
            eprintln!("ReviewQ native notification fallback unavailable ({error}).");
            None
        }
    };
    let notifier = Desktop {
        store: store.clone(),
        browser,
        native,
    };
    let mut commits = store.subscribe(&[DESKTOP]);
    tokio::spawn(async move {
        loop {
            commits.mark_seen();
            match dispatch_desktop(store.as_ref(), &notifier).await {
                Ok(true) => continue,
                Ok(false) => {}
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            }
            let due = match store.next_desktop_due().await {
                Ok(due) => due,
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            tokio::select! {
                result = commits.changed() => if result.is_err() { break; },
                () = super::wait_until_due(due) => {},
            }
        }
    })
}

impl DesktopNotifier for Desktop {
    fn notify<'a>(
        &'a self,
        claim: &'a DesktopClaim,
    ) -> BoxFuture<'a, Result<DesktopOutcome, Error>> {
        Box::pin(async move {
            let offer = self.browser.offer(claim).await;
            let refreshed;
            let current = if matches!(offer, BrowserOffer::Unavailable) {
                claim
            } else {
                let Some(current) = self.store.refresh_desktop_claim(claim.clone()).await? else {
                    return Ok(DesktopOutcome::NotStarted("notification_no_longer_unread"));
                };
                refreshed = current;
                &refreshed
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
            match &self.native {
                Some(native) => native.notify(current).await,
                None => Ok(DesktopOutcome::NotStarted("desktop_client_unavailable")),
            }
        })
    }
}
