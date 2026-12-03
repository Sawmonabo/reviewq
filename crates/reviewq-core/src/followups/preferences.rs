//! Saving the automatic follow-up preferences: whether follow-ups run by themselves and how
//! many may run at once, against the revision the user saw, answered again from its receipt
//! when sent twice.

use std::ops::RangeInclusive;

use reviewq_protocol::api::followups::PreferencesRequest;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_store::WriteTransaction;
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::views::preferences;
use super::{Followups, Preferences};
use crate::Error;
use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::receipts::{record_receipt, verify_replay};
use crate::rows::stored;

/// The replay operation of a preferences save.
const SET_PREFERENCES: &str = "followup_preferences";
/// The automatic follow-ups that may run at once.
const CONCURRENCY: RangeInclusive<u8> = 1..=8;

impl Followups<'_> {
    /// Saves the automatic follow-up preferences for the local operator.
    pub async fn save_preferences(
        &self,
        actor: Actor,
        input: PreferencesRequest,
    ) -> Result<Snapshot<Preferences>, Error> {
        actor.require_operator()?;
        if input.auto_review_concurrency.is_none() && input.automatic.is_none()
            || input
                .auto_review_concurrency
                .is_some_and(|value| !CONCURRENCY.contains(&value))
        {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .write(move |tx| save_preferences(tx, actor, input))
            .await
    }
}

fn save_preferences(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    input: PreferencesRequest,
) -> Result<Snapshot<Preferences>, Error> {
    let db = &**tx;
    let key = actor.key();
    let submission = &input.submission_id;
    let mut digest = Sha256::new();
    digest.update(input.expected_revision.get().to_be_bytes());
    digest.update([
        input.automatic.map_or(0, |value| if value { 2 } else { 1 }),
        input.auto_review_concurrency.unwrap_or(0),
    ]);
    let digest = digest.finalize().into();
    if verify_replay(db, &key, SET_PREFERENCES, submission, &digest)? {
        let result = db.query_row(
            "SELECT automatic, active_limit, generation FROM followup_command_receipts
             WHERE actor_key=?1 AND operation=?2 AND submission_id=?3",
            params![key.as_slice(), SET_PREFERENCES, submission.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        return snapshot(
            db,
            Preferences {
                automatic: result.0,
                concurrency: result.1,
                revision: stored::<Revision, i64>(result.2)?,
            },
        );
    }
    let mut current = preferences(db)?;
    if current.revision != input.expected_revision {
        return Err(Error::StaleRevision);
    }
    current.revision = current.revision.checked_add(1).ok_or(Error::Internal)?;
    current.automatic = input.automatic.unwrap_or(current.automatic);
    current.concurrency = input.auto_review_concurrency.unwrap_or(current.concurrency);
    db.execute(
        "INSERT INTO followup_preferences(singleton, revision, automatic, active_limit) VALUES(1,?1,?2,?3)
         ON CONFLICT(singleton) DO UPDATE SET revision=excluded.revision,
             automatic=excluded.automatic, active_limit=excluded.active_limit",
        params![current.revision.as_sqlite_integer(), current.automatic, current.concurrency],
    )?;
    record_receipt(tx, &actor, SET_PREFERENCES, submission, &digest)?;
    db.execute(
        "INSERT INTO followup_command_receipts(actor_key, operation, submission_id, generation, automatic, active_limit)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        params![key.as_slice(), SET_PREFERENCES, submission.as_str(),
            current.revision.as_sqlite_integer(), current.automatic, current.concurrency],
    )?;
    crate::events::record(tx, &[ResourceKey::Settings, ResourceKey::Followup(None)])?;
    snapshot(tx, current)
}
