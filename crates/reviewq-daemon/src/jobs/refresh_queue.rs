//! The queue's timed refresh: once the service is operational, a refresh every poll interval
//! or when one is asked for, after any wait the Git host or issue tracker asked of ReviewQ.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Notify, watch};

use crate::http::ApiState;
use crate::startup::StartupState;

impl ApiState {
    /// The longer wait GitLab or Jira still asks of ReviewQ, or `None` when neither does.
    async fn source_pause(&self) -> Option<Duration> {
        let source = self.core.settings().connections().await.ok()?;
        let gitlab = source
            .reader
            .as_ref()
            .map(|connection| connection.reviews.rate_pause());
        let jira = source.tickets.as_ref().map(|tickets| tickets.rate_pause());
        gitlab
            .into_iter()
            .chain(jira)
            .max()
            .filter(|wait| !wait.is_zero())
    }
}

pub(crate) async fn poll_source(
    entry: Arc<ApiState>,
    interval: Duration,
    mut startup: watch::Receiver<StartupState>,
) {
    let mut shutdown = entry.shutdown.clone();
    tokio::select! {
        _ = shutdown.wait_for(|stop| *stop) => return,
        result = startup.wait_for(|state| *state == StartupState::Operational) => {
            if result.is_err() { return; }
        },
    }
    while !*shutdown.borrow_and_update() {
        tokio::select! {
            _ = shutdown.changed() => break,
            () = tokio::time::sleep(interval) => {},
            () = entry.refresh_wakeup.notified() => {},
        }
        if !wait_out_pause(
            || entry.source_pause(),
            &entry.refresh_wakeup,
            &mut shutdown,
        )
        .await
        {
            break;
        }
        let queue = entry.core.queue();
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = queue.refresh() => {},
        }
    }
}

/// Waits while `pause` reports a wait GitLab or Jira asked for, so a rate-limited service is
/// not asked again before then. It checks again after each wait and after each `wakeup`, which
/// saving Settings sends: a new address can end the wait at once. `false` on shutdown.
async fn wait_out_pause<F: Future<Output = Option<Duration>>>(
    pause: impl Fn() -> F,
    wakeup: &Notify,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    while let Some(wait) = pause().await {
        tokio::select! {
            _ = shutdown.changed() => return false,
            () = tokio::time::sleep(wait) => {},
            () = wakeup.notified() => {},
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use tokio::sync::{Notify, watch};

    /// Saving Settings while a long pause is in force ends the wait once the pause is gone.
    #[tokio::test]
    async fn settings_wakeup_ends_a_pause() {
        let saved = Arc::new(AtomicBool::new(false));
        let wakeup = Arc::new(Notify::new());
        let (_stop, mut shutdown) = watch::channel(false);
        let pause = || {
            let saved = saved.clone();
            async move { (!saved.load(Ordering::SeqCst)).then_some(Duration::from_secs(86_400)) }
        };
        let save = {
            let (saved, wakeup) = (saved.clone(), wakeup.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                saved.store(true, Ordering::SeqCst);
                wakeup.notify_one();
            })
        };
        let waited = tokio::time::timeout(
            Duration::from_secs(2),
            super::wait_out_pause(pause, &wakeup, &mut shutdown),
        )
        .await;
        assert_eq!(waited, Ok(true));
        save.await.unwrap();
    }
}
