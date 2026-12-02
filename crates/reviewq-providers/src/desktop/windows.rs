use std::net::SocketAddr;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::notifications::{DesktopClaim, DesktopNotifier};
use reviewq_platform::desktop::DesktopOutcome;
use reviewq_platform::desktop::windows::{WindowsDesktop, tag};

use super::Message;

pub struct WindowsDesktopNotifier {
    browser: SocketAddr,
    sender: WindowsDesktop,
}

impl WindowsDesktopNotifier {
    pub fn new(browser: SocketAddr, sender: WindowsDesktop) -> Option<Self> {
        browser
            .ip()
            .is_loopback()
            .then_some(Self { browser, sender })
    }
}

impl DesktopNotifier for WindowsDesktopNotifier {
    fn notify<'a>(
        &'a self,
        claim: &'a DesktopClaim,
    ) -> BoxFuture<'a, Result<DesktopOutcome, Error>> {
        Box::pin(async move {
            let message = Message::new(self.browser, claim);
            Ok(self
                .sender
                .send(
                    message.url.as_str(),
                    "ReviewQ",
                    &message.body,
                    &tag(claim.review.as_str()),
                )
                .await)
        })
    }
}
