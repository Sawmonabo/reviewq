//! Watching a transcript file for changes, including its replacement in its folder.

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use super::FileSource;
use crate::Error;

/// Changes to one proven transcript file.
pub struct FileWatch {
    _watcher: RecommendedWatcher,
    receiver: mpsc::Receiver<()>,
}

impl FileWatch {
    /// Waits for the next change; `false` once the watch has ended.
    pub async fn changed(&mut self) -> Result<bool, Error> {
        Ok(self.receiver.recv().await.is_some())
    }
}

/// Watch exact verified file changes, including replacement in its parent.
pub fn watch(source: FileSource) -> Result<FileWatch, Error> {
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
    Ok(FileWatch {
        _watcher: watcher,
        receiver,
    })
}
