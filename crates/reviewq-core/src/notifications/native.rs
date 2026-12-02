use futures_util::future::BoxFuture;
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::ids::SessionKey;

use crate::Error;
use crate::providers::agents::provider::{Attention, AttentionPoll, TrackedSession};
use crate::transcripts::TranscriptSession;

pub struct NativeOccurrence {
    pub kind: NotificationKind,
    pub native_ref: String,
    pub at_ms: Option<i64>,
    pub desktop_episode: Option<String>,
}

pub trait NativeAttentionStore: Send + Sync {
    fn tracked_native(
        &self,
        after: Option<SessionKey>,
    ) -> BoxFuture<'_, Result<Vec<TrackedSession>, Error>>;
    fn record_native_attention(
        &self,
        target: TranscriptSession,
        observed: Attention,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub async fn poll_native_attention(
    store: &dyn NativeAttentionStore,
    native: &dyn AttentionPoll,
    after: Option<SessionKey>,
) -> Result<Option<SessionKey>, Error> {
    let rows = store.tracked_native(after).await?;
    let next = rows
        .last()
        .map(|row| row.session.target.session_key().clone());
    for row in rows {
        let session = row.session.clone();
        if let Ok(Some(observed)) = native.observe_attention(row).await
            && let Err(error) = store.record_native_attention(session, observed).await
            && !matches!(error, Error::NotFound | Error::StaleRevision)
        {
            return Err(error);
        }
    }
    Ok(next)
}
