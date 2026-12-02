use reviewq_platform::desktop::DesktopOutcome;
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::ids::{NotificationId, ReviewId, RunId, SessionKey};

use futures_util::future::BoxFuture;

use crate::Error;

#[derive(Clone)]
pub struct DesktopClaim {
    pub id: String,
    pub fence: u64,
    pub notification: NotificationId,
    pub review: ReviewId,
    pub run: Option<RunId>,
    pub session: Option<SessionKey>,
    pub kind: NotificationKind,
    pub label: String,
    pub event_count: u16,
}

impl DesktopClaim {
    pub fn body(&self) -> String {
        let label: String = self
            .label
            .chars()
            .filter(|ch| !ch.is_control())
            .take(120)
            .collect();
        if self.event_count > 1 {
            format!("{label}\n{} updates", self.event_count)
        } else {
            label
        }
    }
}

pub trait DesktopStore: Send + Sync {
    fn recover_desktop_claims(&self) -> BoxFuture<'_, Result<(), Error>>;
    fn claim_desktop(&self) -> BoxFuture<'_, Result<Option<DesktopClaim>, Error>>;
    fn refresh_desktop_claim(
        &self,
        claim: DesktopClaim,
    ) -> BoxFuture<'_, Result<Option<DesktopClaim>, Error>>;
    fn finish_desktop(
        &self,
        claim: DesktopClaim,
        result: DesktopOutcome,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn next_desktop_due(&self) -> BoxFuture<'_, Result<Option<i64>, Error>>;
}

pub trait DesktopNotifier: Send + Sync {
    fn notify<'a>(
        &'a self,
        claim: &'a DesktopClaim,
    ) -> BoxFuture<'a, Result<DesktopOutcome, Error>>;
}

pub async fn dispatch_desktop(
    store: &dyn DesktopStore,
    notifier: &dyn DesktopNotifier,
) -> Result<bool, Error> {
    let Some(claim) = store.claim_desktop().await? else {
        return Ok(false);
    };
    let Some(current) = store.refresh_desktop_claim(claim.clone()).await? else {
        store
            .finish_desktop(
                claim,
                DesktopOutcome::NotStarted("notification_no_longer_unread"),
            )
            .await?;
        return Ok(true);
    };
    let result = match notifier.notify(&current).await {
        Ok(result) => result,
        Err(_) => DesktopOutcome::Uncertain("notification_bridge_unknown"),
    };
    store.finish_desktop(current, result).await?;
    Ok(true)
}
