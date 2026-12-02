use std::net::SocketAddr;
use std::path::PathBuf;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::notifications::{DesktopClaim, DesktopNotifier};
use reviewq_platform::desktop::{DesktopOutcome, notify_send};
use url::Url;

mod windows;
pub use windows::WindowsDesktopNotifier;

/// Linux desktop delivery via the installed notification client.
pub struct LinuxDesktopNotifier {
    browser: SocketAddr,
    executable: PathBuf,
}

impl LinuxDesktopNotifier {
    pub fn new(browser: SocketAddr, executable: PathBuf) -> Option<Self> {
        if !browser.ip().is_loopback() || !executable.is_absolute() {
            return None;
        }
        Some(Self {
            browser,
            executable,
        })
    }
}

impl DesktopNotifier for LinuxDesktopNotifier {
    fn notify<'a>(
        &'a self,
        claim: &'a DesktopClaim,
    ) -> BoxFuture<'a, Result<DesktopOutcome, Error>> {
        Box::pin(async move {
            let message = Message::new(self.browser, claim);
            Ok(notify_send(&self.executable, &message.body, &message.url).await)
        })
    }
}

struct Message {
    url: Url,
    body: String,
}

impl Message {
    fn new(browser: SocketAddr, claim: &DesktopClaim) -> Self {
        let mut url =
            Url::parse(&format!("http://{browser}/")).expect("a loopback address is a valid URI");
        let id = claim.notification.as_str();
        url.query_pairs_mut()
            .append_pair("view", "notifications")
            .append_pair("notificationId", id);
        url.set_fragment(Some(&format!("notification-{id}")));
        Self {
            url,
            body: claim.body(),
        }
    }
}
