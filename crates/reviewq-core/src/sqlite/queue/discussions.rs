use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, OptionalExtension};

use super::{allow_review, identity_for_review, scope};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::changes::{DiscussionEpoch, DiscussionEpochStore, DiscussionInvalidation};
use crate::events::DiscussionObservation;
use crate::settings;

impl DiscussionEpochStore for Core {
    fn discussion_epoch(
        &self,
        review: ReviewId,
        settings: Revision,
    ) -> BoxFuture<'_, Result<DiscussionEpoch, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| epoch(db, &review, settings))
                .await
        })
    }

    fn invalidate_discussions(
        &self,
        review: ReviewId,
        settings: Revision,
        expected: EventCursor,
        change: DiscussionInvalidation,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    let current = epoch(tx, &review, settings)?;
                    let denied = change == DiscussionInvalidation::Denied;
                    if current.cursor == expected
                        && (change == DiscussionInvalidation::Changed || denied != current.denied)
                    {
                        let identity = identity_for_review(tx, &review)?;
                        allow_review(tx, scope(tx, &Actor::local_operator())?, &review, &identity)?;
                        let denied = if change == DiscussionInvalidation::Changed {
                            current.denied
                        } else {
                            denied
                        };
                        crate::events::record_observation(
                            tx,
                            &[ResourceKey::Discussions(Some(review))],
                            None,
                            denied.then_some(settings.get()),
                        )?;
                    }
                    Ok(())
                })
                .await
        })
    }
}

fn epoch(db: &Connection, review: &ReviewId, settings: Revision) -> Result<DiscussionEpoch, Error> {
    if settings != settings::revision(db)? {
        return Err(Error::StaleRevision);
    }
    // Discussion invalidations own their journal row. The bounded replay window doubles as
    // the committed fence for the short-lived provider projection.
    let latest: Option<(i64, Option<i64>)> = db
        .prepare_cached(
            "SELECT cursor,json_extract(resources,'$.discussion_denied_at') FROM events
         WHERE json_extract(resources,'$.keys[0].kind')='discussions'
         AND json_extract(resources,'$.keys[0].id')=?1 ORDER BY cursor DESC LIMIT 1",
        )?
        .query_row([review.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (cursor, denied) = latest.unwrap_or_default();
    Ok(DiscussionEpoch {
        cursor: EventCursor::try_from(cursor).map_err(|_| Error::Internal)?,
        denied: denied == Some(settings.as_sqlite_integer()),
    })
}

pub(crate) fn record(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    settings: Revision,
    observed_at: i64,
    fingerprint: [u8; 32],
) -> Result<(), Error> {
    let latest: Option<String> = tx
        .prepare_cached(
            "SELECT json_extract(resources,'$.discussion') FROM events
         WHERE json_extract(resources,'$.keys[0].kind')='discussions'
           AND json_extract(resources,'$.keys[0].id')=?1
           AND json_type(resources,'$.discussion')='object'
         ORDER BY cursor DESC LIMIT 1",
        )?
        .query_row([review.as_str()], |row| row.get(0))
        .optional()?;
    if let Some(latest) = latest {
        let prior: DiscussionObservation =
            serde_json::from_str(&latest).map_err(|_| Error::Internal)?;
        if prior.settings == settings.get()
            && (prior.observed_at >= observed_at || prior.fingerprint == fingerprint)
        {
            return Ok(());
        }
    }
    crate::events::record_observation(
        tx,
        &[ResourceKey::Discussions(Some(review.clone()))],
        Some(DiscussionObservation {
            settings: settings.get(),
            observed_at,
            fingerprint,
        }),
        None,
    )?;
    Ok(())
}
