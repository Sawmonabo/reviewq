//! Each review's discussion epoch: the journal cursor of its newest discussion change, and the
//! last observation of its discussions. A row lasts as long as the journal holds the change it
//! names, so an epoch older than the journal's window reads as none, as a pruned journal row did.

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_store::WriteTransaction;
use rusqlite::{Connection, OptionalExtension, params};

use super::reviews::{allow_review, scope};
use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::changes::{DiscussionEpoch, DiscussionEpochStore, DiscussionInvalidation};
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
                        let identity = super::identity(tx, &review)?;
                        allow_review(tx, scope(tx, &Actor::local_operator())?, &review, &identity)?;
                        let denied = if change == DiscussionInvalidation::Changed {
                            current.denied
                        } else {
                            denied
                        };
                        let at = crate::events::record(
                            tx,
                            &[ResourceKey::Discussions(Some(review.clone()))],
                        )?;
                        tx.execute(
                            "INSERT INTO discussion_epochs(review_id,cursor,denied_settings)
                             VALUES (?1,?2,?3)
                             ON CONFLICT(review_id) DO UPDATE SET
                               cursor=excluded.cursor,denied_settings=excluded.denied_settings",
                            params![
                                review.as_str(),
                                at.as_sqlite_integer(),
                                denied.then_some(settings.as_sqlite_integer())
                            ],
                        )?;
                        prune(tx)?;
                    }
                    Ok(())
                })
                .await
        })
    }
}

/// Records that `review`'s discussions were observed under `settings` at `observed_at` with
/// `fingerprint`, unless the last observation under the same settings is as new or saw the
/// same discussions. A recorded observation is a discussion change, not denied.
pub(crate) fn record_discussions(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    settings: Revision,
    observed_at: i64,
    fingerprint: [u8; 32],
) -> Result<(), Error> {
    let floor = floor(tx)?;
    let prior: Option<(i64, i64, Vec<u8>)> = tx
        .prepare_cached(
            "SELECT observed_settings,observed_at_ms,fingerprint FROM discussion_epochs
             WHERE review_id=?1 AND observed_cursor>?2",
        )?
        .query_row(params![review.as_str(), floor], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    if let Some((prior_settings, prior_at, prior_fingerprint)) = prior
        && prior_settings == settings.as_sqlite_integer()
        && (prior_at >= observed_at || prior_fingerprint == fingerprint)
    {
        return Ok(());
    }
    let at = crate::events::record(tx, &[ResourceKey::Discussions(Some(review.clone()))])?;
    tx.execute(
        "INSERT INTO discussion_epochs(review_id,cursor,denied_settings,observed_cursor,
           observed_settings,observed_at_ms,fingerprint)
         VALUES (?1,?2,NULL,?2,?3,?4,?5)
         ON CONFLICT(review_id) DO UPDATE SET
           cursor=excluded.cursor,denied_settings=NULL,observed_cursor=excluded.observed_cursor,
           observed_settings=excluded.observed_settings,observed_at_ms=excluded.observed_at_ms,
           fingerprint=excluded.fingerprint",
        params![
            review.as_str(),
            at.as_sqlite_integer(),
            settings.as_sqlite_integer(),
            observed_at,
            fingerprint.as_slice()
        ],
    )?;
    prune(tx)
}

fn epoch(db: &Connection, review: &ReviewId, settings: Revision) -> Result<DiscussionEpoch, Error> {
    if settings != settings::revision(db)? {
        return Err(Error::StaleRevision);
    }
    let latest: Option<(i64, Option<i64>)> = db
        .prepare_cached(
            "SELECT cursor,denied_settings FROM discussion_epochs
             WHERE review_id=?1 AND cursor>?2",
        )?
        .query_row(params![review.as_str(), floor(db)?], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let (cursor, denied) = latest.unwrap_or_default();
    Ok(DiscussionEpoch {
        cursor: EventCursor::try_from(cursor).map_err(|_| Error::Internal)?,
        denied: denied == Some(settings.as_sqlite_integer()),
    })
}

/// Removes the rows whose changes the journal no longer holds.
fn prune(db: &Connection) -> Result<(), Error> {
    db.prepare_cached(
        "DELETE FROM discussion_epochs WHERE cursor<=?1 AND coalesce(observed_cursor,0)<=?1",
    )?
    .execute([floor(db)?])?;
    Ok(())
}

/// The journal's floor: a cursor at or below it names a row the journal no longer holds.
fn floor(db: &Connection) -> Result<i64, Error> {
    i64::try_from(reviewq_store::events::floor(db)?).map_err(|_| Error::Internal)
}
