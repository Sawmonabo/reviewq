//! The queue's timed refresh: a refresh every poll interval or when one is asked for, after any
//! wait the Git host or issue tracker asked of ReviewQ.

use std::sync::Arc;
use std::time::Duration;

use reviewq_core::Core;
use tokio::sync::{Notify, watch};

/// Refreshes the queue every `interval`, or sooner when `wakeup` asks, until shutdown.
pub(super) async fn poll_source(
    core: Core,
    interval: Duration,
    wakeup: Arc<Notify>,
    mut shutdown: watch::Receiver<bool>,
) {
    while !*shutdown.borrow_and_update() {
        tokio::select! {
            _ = shutdown.changed() => break,
            () = tokio::time::sleep(interval) => {},
            () = wakeup.notified() => {},
        }
        if !wait_out_pause(|| source_pause(&core), &wakeup, &mut shutdown).await {
            break;
        }
        let queue = core.queue();
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = queue.refresh() => {},
        }
    }
}

/// Waits while `pause` reports a wait the Git host or issue tracker asked for, so a
/// rate-limited service is not asked again before then. It checks again after each wait and
/// after each `wakeup`, which saving Settings sends: a new address can end the wait at once.
/// `false` on shutdown.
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

/// The longer wait the Git host or issue tracker still asks of ReviewQ, or `None` when neither
/// does.
async fn source_pause(core: &Core) -> Option<Duration> {
    let source = core.settings().connections().await.ok()?;
    let git_hosting = source
        .reader
        .as_ref()
        .map(|connection| connection.reviews.rate_pause());
    let issue_tracker = source.tickets.as_ref().map(|tickets| tickets.rate_pause());
    git_hosting
        .into_iter()
        .chain(issue_tracker)
        .max()
        .filter(|wait| !wait.is_zero())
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
