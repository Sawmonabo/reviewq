//! Records an outcome that is already known, so that no caller's deadline, dropped
//! connection or absent client can lose it.

use std::future::Future;
use std::time::Duration;

use crate::access::AppError;

/// The first pause before trying a busy store again; each later pause doubles, up to
/// `LAST_PAUSE`.
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const LAST_PAUSE: Duration = Duration::from_secs(2);

/// Runs `write` in a task of its own, which nothing its caller does can cancel, and tries it
/// again while the store answers `Busy`, until the store takes it or answers anything else.
/// Only the runtime's shutdown ends the task early. The returned future gives the store's
/// answer; the caller may wait for it or leave, and the write goes on either way.
pub fn until_recorded<T, F>(
    mut write: impl FnMut() -> F + Send + 'static,
) -> impl Future<Output = Result<T, AppError>> + Send
where
    T: Send + 'static,
    F: Future<Output = Result<T, AppError>> + Send + 'static,
{
    let task = tokio::spawn(async move {
        let mut pause = FIRST_PAUSE;
        loop {
            match write().await {
                Err(AppError::Busy) => {
                    tokio::time::sleep(pause).await;
                    pause = (pause * 2).min(LAST_PAUSE);
                }
                answered => return answered,
            }
        }
    });
    async move { task.await.unwrap_or(Err(AppError::Unavailable)) }
}
