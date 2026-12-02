use futures_util::future::BoxFuture;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use reviewq_core::Error;
use reviewq_core::history::NativeHistoryWatch;
use tokio::sync::mpsc;

use super::locator::Source;

struct NativeFileWatch {
    _watcher: RecommendedWatcher,
    receiver: mpsc::Receiver<()>,
}

impl NativeHistoryWatch for NativeFileWatch {
    fn changed(&mut self) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move { Ok(self.receiver.recv().await.is_some()) })
    }
}

/// Watch exact verified file changes, including replacement in its parent.
pub(super) fn watch(source: Source) -> Result<Box<dyn NativeHistoryWatch>, Error> {
    let (publish, receiver) = mpsc::channel(1);
    let path = source.path;
    let filter = path.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
        let changed = match event {
            Ok(event) => {
                !matches!(event.kind, EventKind::Access(_))
                    && event.paths.iter().any(|path| path == &filter)
            }
            Err(_) => true,
        };
        if changed {
            let _ = publish.try_send(());
        }
    })
    .map_err(|_| Error::Unavailable)?;
    watcher
        .watch(
            path.parent().ok_or(Error::NotFound)?,
            RecursiveMode::NonRecursive,
        )
        .map_err(|_| Error::Unavailable)?;
    Ok(Box::new(NativeFileWatch {
        _watcher: watcher,
        receiver,
    }))
}
