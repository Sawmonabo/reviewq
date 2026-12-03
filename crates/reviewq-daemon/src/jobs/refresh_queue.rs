//! The queue's timed refresh: a refresh every poll interval or when one is asked for, after any
//! wait the Git host or issue tracker asked of ReviewQ.

use std::time::Duration;

use reviewq_core::Core;
use reviewq_store::events::Subscription;
use tokio::sync::watch;

/// Refreshes the queue every `interval`, or sooner when Settings are saved, until shutdown.
pub(super) async fn poll_source(
    core: Core,
    interval: Duration,
    mut settings_saved: Subscription,
    mut shutdown: watch::Receiver<bool>,
) {
    while !*shutdown.borrow_and_update() {
        tokio::select! {
            _ = shutdown.changed() => break,
            () = tokio::time::sleep(interval) => {},
            saved = settings_saved.changed() => if saved.is_err() { break; },
        }
        if !wait_out_pause(|| source_pause(&core), &mut settings_saved, &mut shutdown).await {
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
/// after each save of Settings: a new address can end the wait at once. `false` on shutdown.
async fn wait_out_pause<F: Future<Output = Option<Duration>>>(
    pause: impl Fn() -> F,
    settings_saved: &mut Subscription,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    while let Some(wait) = pause().await {
        tokio::select! {
            _ = shutdown.changed() => return false,
            () = tokio::time::sleep(wait) => {},
            saved = settings_saved.changed() => if saved.is_err() { return false; },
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
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use reviewq_store::Store;
    use reviewq_store::events::Topic;
    use reviewq_utils::fs::AbsolutePath;
    use tokio::sync::watch;

    /// A write that touches the subscribed topic while a long pause is in force, as a save of
    /// Settings does, ends the wait once the pause is gone.
    #[tokio::test]
    async fn a_save_ends_a_pause() {
        const SAVED: Topic = Topic::new("test.saved");
        let folder = tempfile::tempdir().unwrap();
        std::fs::set_permissions(folder.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = AbsolutePath::from_canonical(folder.path().join("store.sqlite3")).unwrap();
        let store = Store::open(path, Vec::new(), Duration::from_secs(5))
            .await
            .unwrap();
        let mut settings_saved = store.subscribe(&[SAVED]);
        let saved = Arc::new(AtomicBool::new(false));
        let (_stop, mut shutdown) = watch::channel(false);
        let pause = || {
            let saved = saved.clone();
            async move { (!saved.load(Ordering::SeqCst)).then_some(Duration::from_secs(86_400)) }
        };
        let save = {
            let saved = saved.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                saved.store(true, Ordering::SeqCst);
                store
                    .write(|tx| {
                        tx.touch(SAVED);
                        Ok::<_, reviewq_store::Error>(())
                    })
                    .await
            })
        };
        let waited = tokio::time::timeout(
            Duration::from_secs(2),
            super::wait_out_pause(pause, &mut settings_saved, &mut shutdown),
        )
        .await;
        assert_eq!(waited, Ok(true));
        save.await.unwrap().unwrap();
    }
}
