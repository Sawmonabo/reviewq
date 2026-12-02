use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Core;
use crate::Error;
use crate::access::{GITLAB, JIRA};
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::providers::git_hosting::MrIdentity;
use crate::settings;
use crate::sources::{
    MAX_PUBLICATION_REVIEWS, RefreshAdmission, RefreshAttempt, RefreshReceipt, RefreshState,
    SourceFailure, SourceObservation, SourceRefreshStore, SourceSync,
};
use crate::sqlite::queue::identity;

mod history;
mod scope;

impl SourceRefreshStore for Core {
    fn refresh_sync(
        &self,
        actor: Actor,
        settings: Revision,
    ) -> BoxFuture<'_, Result<Snapshot<SourceSync>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .read(move |db| {
                    if settings::revision(db)? != settings {
                        return Err(Error::StaleRevision);
                    }
                    snapshot(db, read_sync(db, settings)?)
                })
                .await
        })
    }

    fn begin_refresh(
        &self,
        actor: Actor,
        revision: Revision,
    ) -> BoxFuture<'_, Result<RefreshAdmission, Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                actor.require_operator()?;
                if settings::revision(tx)? != revision {
                    return Err(Error::StaleRevision);
                }
                let current = tx.query_row(
                    "SELECT attempt FROM source_refresh WHERE settings_revision=?1 AND active=1",
                    [revision.as_sqlite_integer()],|row| row.get::<_,i64>(0),
                ).optional()?;
                if let Some(id) = current {
                    return Ok(RefreshAdmission { receipt: receipt(tx,cursor(id)?)?, started:false });
                }
                let now = unix_millis().ok_or(Error::Internal)?;
                tx.execute(
                    "UPDATE source_refresh_receipts SET state='superseded',finished_at_ms=?1
                     WHERE state='running'", [now],
                )?;
                let id = crate::events::record(tx, &[ResourceKey::QueueSync])?;
                tx.execute(
                    "INSERT INTO source_refresh(singleton,attempt,settings_revision,started_at_ms,active)
                     VALUES(1,?1,?2,?3,1)
                     ON CONFLICT(singleton) DO UPDATE SET
                         last_success_at_ms=CASE WHEN settings_revision=excluded.settings_revision
                             THEN last_success_at_ms ELSE NULL END,
                         error=CASE WHEN settings_revision=excluded.settings_revision
                             THEN error ELSE NULL END,
                         attempt=excluded.attempt,settings_revision=excluded.settings_revision,
                         started_at_ms=excluded.started_at_ms,active=1",
                    params![id.as_sqlite_integer(), revision.as_sqlite_integer(), now],
                )?;
                tx.execute(
                    "INSERT INTO source_refresh_receipts(id,settings_revision,state) VALUES (?1,?2,'running')",
                    params![id.as_sqlite_integer(),revision.as_sqlite_integer()],
                )?;
                tx.execute(
                    "DELETE FROM source_refresh_receipts WHERE id < coalesce(
                        (SELECT id FROM source_refresh_receipts ORDER BY id DESC LIMIT 1 OFFSET 511),0)",
                    [],
                )?;
                Ok(RefreshAdmission { receipt:receipt(tx,id)?, started:true })
            })
            .await
        })
    }

    fn refresh_receipt(
        &self,
        actor: Actor,
        id: EventCursor,
    ) -> BoxFuture<'_, Result<Snapshot<RefreshReceipt>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store().read(move |db| receipt(db, id)).await
        })
    }

    fn finish_refresh(
        &self,
        attempt: RefreshAttempt,
        result: Result<SourceObservation, SourceFailure>,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write_prepared(
                    move |db| {
                        scope::prepare(db, result.as_ref().ok())?;
                        Ok(result)
                    },
                    move |tx, result| {
                        finish(tx, attempt, result)?;
                        scope::clear(tx)
                    },
                )
                .await
        })
    }

    fn retained_reviews(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<MrIdentity>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    if settings::revision(db)? != attempt.settings_revision {
                        return Err(Error::StaleRevision);
                    }
                    let mut query = db.prepare_cached(
                        "SELECT origin,project_id,iid FROM reviews AS r
                     WHERE r.origin=(SELECT origin FROM connections WHERE kind='git_hosting')
                     AND r.state<>'merged'
                     AND EXISTS (SELECT 1 FROM retained_reviews WHERE review_id=r.review_id)
                     ORDER BY r.review_id LIMIT ?1",
                    )?;
                    let mut rows = query.query([MAX_PUBLICATION_REVIEWS as i64 + 1])?;
                    let mut retained = Vec::new();
                    while let Some(row) = rows.next()? {
                        if retained.len() >= MAX_PUBLICATION_REVIEWS {
                            return Err(Error::PayloadTooLarge);
                        }
                        retained.push(identity(row, 0)?);
                    }
                    Ok(retained)
                })
                .await
        })
    }

    fn loaded_sprint_catalog(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<crate::providers::issue_trackers::provider::ScopedSprint>, Error>>
    {
        Box::pin(async move {
            self.store().read(move |db|{
                if settings::revision(db)?!=attempt.settings_revision { return Err(Error::StaleRevision); }
                let mut query=db.prepare_cached("SELECT board_id,sprint_id,label FROM loaded_sprints ORDER BY board_id,sprint_id")?;
                let mut rows=query.query([])?;
                let mut sprints=Vec::new();
                while let Some(row)=rows.next()? {
                    sprints.push(crate::providers::issue_trackers::provider::ScopedSprint {
                        board:row.get::<_,i64>(0)?.try_into().map_err(|_|Error::Internal)?,
                        id:row.get::<_,i64>(1)?.try_into().map_err(|_|Error::Internal)?,
                        label:row.get(2)?,active:false,
                    });
                }
                Ok(sprints)
            }).await
        })
    }

    fn recover_refresh(&self, actor: Actor) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                actor.require_operator()?;
                let updated = tx.execute(
                    "UPDATE source_refresh SET active=0,error='interrupted' WHERE active=1",
                    [],
                )?;
                tx.execute(
                    "UPDATE source_refresh_receipts SET state='failed',error='interrupted',finished_at_ms=?1
                     WHERE state='running'",[unix_millis().ok_or(Error::Internal)?],
                )?;
                if updated != 0 {
                    crate::events::record(tx, &[ResourceKey::QueueSync])?;
                }
                Ok(())
            })
            .await
        })
    }
}

fn finish(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    result: Result<SourceObservation, SourceFailure>,
) -> Result<(), Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    if settings::revision(tx)? != attempt.settings_revision {
        return supersede(tx, attempt, now);
    }
    let active = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM source_refresh WHERE attempt=?1 AND settings_revision=?2 AND active=1)",
        params![attempt.id.as_sqlite_integer(),attempt.settings_revision.as_sqlite_integer()],
        |row| row.get::<_,bool>(0),
    )?;
    if !active {
        return Ok(());
    }
    let (total, error) = match result {
        Ok(source) => match scope::publish(tx, attempt, source)? {
            Some(rows) => (Some(rows), None),
            None => return supersede(tx, attempt, now),
        },
        Err(error) => (None, Some(failure_label(error))),
    };
    tx.execute(
        "UPDATE source_refresh SET active=0,error=?2,
         last_success_at_ms=CASE WHEN ?2 IS NULL THEN ?3 ELSE last_success_at_ms END
         WHERE attempt=?1",
        params![attempt.id.as_sqlite_integer(), error, now],
    )?;
    let terminal = if error.is_some() {
        "failed"
    } else {
        "succeeded"
    };
    let written = tx.execute(
        "UPDATE source_refresh_receipts SET state=?2,finished_at_ms=?3,total_rows=?4,error=?5
         WHERE id=?1 AND settings_revision=?6 AND state='running'",
        params![
            attempt.id.as_sqlite_integer(),
            terminal,
            now,
            total,
            error,
            attempt.settings_revision.as_sqlite_integer()
        ],
    )?;
    if written != 1 {
        return Err(Error::Internal);
    }
    crate::events::record(tx, &[ResourceKey::QueueSync])?;
    Ok(())
}

fn supersede(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    now: i64,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE source_refresh_receipts SET state='superseded',finished_at_ms=?2 WHERE id=?1 AND state='running'",
        params![attempt.id.as_sqlite_integer(),now],
    )?;
    if changed != 0 {
        tx.execute(
            "UPDATE source_refresh SET active=0 WHERE attempt=?1",
            [attempt.id.as_sqlite_integer()],
        )?;
        crate::events::record(tx, &[ResourceKey::QueueSync])?;
    }
    Ok(())
}

fn receipt(db: &Connection, id: EventCursor) -> Result<Snapshot<RefreshReceipt>, Error> {
    let value = db.query_row(
        "SELECT settings_revision,state,finished_at_ms,total_rows,error FROM source_refresh_receipts WHERE id=?1",
        [id.as_sqlite_integer()],|row| Ok((row.get::<_,i64>(0)?,row.get::<_,String>(1)?,
            row.get::<_,Option<i64>>(2)?,row.get::<_,Option<i64>>(3)?,row.get::<_,Option<String>>(4)?)),
    ).optional()?.ok_or(Error::NotFound)?;
    let state = match value.1.as_str() {
        "running" => RefreshState::Running,
        "succeeded" => RefreshState::Succeeded,
        "failed" => RefreshState::Failed,
        "superseded" => RefreshState::Superseded,
        _ => return Err(Error::Internal),
    };
    snapshot(
        db,
        RefreshReceipt {
            attempt: RefreshAttempt {
                id,
                settings_revision: Revision::try_from(value.0).map_err(|_| Error::Internal)?,
            },
            state,
            finished_at_ms: value.2,
            total_rows: value
                .3
                .map(|count| count.try_into().map_err(|_| Error::Internal))
                .transpose()?,
            error: value.4.as_deref().map(parse_failure).transpose()?,
        },
    )
}

fn cursor(value: i64) -> Result<EventCursor, Error> {
    EventCursor::try_from(value).map_err(|_| Error::Internal)
}

pub(crate) fn read_sync(connection: &Connection, revision: Revision) -> Result<SourceSync, Error> {
    let state = connection
        .query_row(
            "SELECT started_at_ms,last_success_at_ms,active,error FROM source_refresh
             WHERE settings_revision=?1",
            [revision.as_sqlite_integer()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            },
        )
        .optional()?;
    let Some((attempt, last_success_at_ms, active, error)) = state else {
        return Ok(SourceSync::default());
    };
    let error = error.as_deref().map(parse_failure).transpose()?;
    Ok(SourceSync {
        active,
        last_attempt_at_ms: Some(attempt),
        last_success_at_ms,
        error,
    })
}

/// The stored label of each failure, in the schema's `CHECK` lists. A Settings address
/// refusal never comes from a refresh, so it stores as `unavailable`.
fn failure_label(error: SourceFailure) -> &'static str {
    use ProblemKind::{BotCheck, GatewayPage, RateLimited, Refused, RefusedPage, WrongAddress};
    match error {
        SourceFailure::Unavailable => "unavailable",
        SourceFailure::TooLarge => "too_large",
        SourceFailure::Interrupted => "interrupted",
        SourceFailure::CatchingUp => "catching_up",
        SourceFailure::Source { provider, kind } => match (provider, kind) {
            ("gitlab", Refused) => "gitlab_refused",
            ("jira", Refused) => "jira_refused",
            ("gitlab", WrongAddress) => "gitlab_wrong_address",
            ("jira", WrongAddress) => "jira_wrong_address",
            ("jira", GatewayPage) => "jira_gateway_page",
            ("gitlab", BotCheck) => "gitlab_bot_check",
            ("jira", BotCheck) => "jira_bot_check",
            ("gitlab", RefusedPage) => "gitlab_refused_page",
            ("jira", RefusedPage) => "jira_refused_page",
            ("gitlab", RateLimited) => "gitlab_wait",
            ("jira", RateLimited) => "jira_wait",
            _ => "unavailable",
        },
    }
}

fn parse_failure(value: &str) -> Result<SourceFailure, Error> {
    use ProblemKind::{BotCheck, GatewayPage, RateLimited, Refused, RefusedPage, WrongAddress};
    let (texts, kind) = match value {
        "unavailable" => return Ok(SourceFailure::Unavailable),
        "too_large" => return Ok(SourceFailure::TooLarge),
        "interrupted" => return Ok(SourceFailure::Interrupted),
        "catching_up" => return Ok(SourceFailure::CatchingUp),
        "gitlab_refused" => (&GITLAB, Refused),
        "jira_refused" => (&JIRA, Refused),
        "gitlab_wrong_address" => (&GITLAB, WrongAddress),
        "jira_wrong_address" => (&JIRA, WrongAddress),
        "jira_gateway_page" => (&JIRA, GatewayPage),
        "gitlab_bot_check" => (&GITLAB, BotCheck),
        "jira_bot_check" => (&JIRA, BotCheck),
        "gitlab_refused_page" => (&GITLAB, RefusedPage),
        "jira_refused_page" => (&JIRA, RefusedPage),
        "gitlab_wait" => (&GITLAB, RateLimited),
        "jira_wait" => (&JIRA, RateLimited),
        _ => return Err(Error::Internal),
    };
    Ok(SourceFailure::Source {
        provider: texts.provider,
        kind,
    })
}
