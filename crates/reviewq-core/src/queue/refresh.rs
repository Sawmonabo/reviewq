//! The queue refresh: its attempts and their states, the sync state the queue shows, and one
//! scan of the configured projects published in one write.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::{self as dto, QueueSync, RefreshState};
use reviewq_protocol::api::settings::ConnectionsState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{EventCursor, Revision, SafeCount};
use reviewq_protocol::reply::{ErrorBody, ErrorCode, Success};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use crate::access::{GITLAB, JIRA, provider_texts};
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::events::{Snapshot, snapshot};
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::issue_trackers::provider::ScopedSprint;
use crate::queue::Queue;
use crate::queue::history::ProjectHistoryStore;
use crate::queue::reviews::row_identity;
use crate::rows::parse;
use crate::settings::{self, ActiveSource, RuntimeSources};
use crate::workspace::WorkspaceStore;
use crate::{Core, Error};

pub(crate) use collect::scoped_issues;
pub use collect::{MatchedReview, ScopedIssue, ScopedMatch, SourceObservation};

mod collect;
mod publish;

/// Total compact records accepted in one atomic source publication.
pub const MAX_PUBLICATION_REVIEWS: usize = 4096;
/// How many attempts the table keeps, besides the newest finished and newest successful one of
/// the current settings, which the sync state reads.
const KEPT_ATTEMPTS: i64 = 512;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshAttempt {
    pub id: EventCursor,
    pub settings_revision: Revision,
}

pub struct RefreshAdmission {
    pub receipt: Snapshot<RefreshReceipt>,
    pub started: bool,
}

pub struct RefreshReceipt {
    pub attempt: RefreshAttempt,
    pub state: RefreshState,
    pub finished_at_ms: Option<i64>,
    pub total_rows: Option<u64>,
    pub error: Option<SourceFailure>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceSync {
    pub active: bool,
    pub last_attempt_at_ms: Option<i64>,
    pub last_success_at_ms: Option<i64>,
    pub error: Option<SourceFailure>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceFailure {
    Unavailable,
    TooLarge,
    Interrupted,
    /// The refresh read as many pages of a project's history as one refresh reads. What it read
    /// is saved, and the next refresh goes on from there.
    CatchingUp,
    /// GitLab or Jira answered for a reason the queue names in that provider's sentence. A
    /// stored wait keeps no length: the background refresh waits it out.
    Source {
        provider: &'static str,
        kind: ProblemKind,
    },
}

impl SourceFailure {
    /// What a failed refresh records for `error`. The refresh names the service of each
    /// refusal with [`Error::refused_by`], so a plain refusal is not a source's.
    pub fn of(error: &Error) -> Self {
        match error {
            Error::PayloadTooLarge => Self::TooLarge,
            Error::Provider(problem) => match problem.kind {
                ProblemKind::Unfinished => Self::CatchingUp,
                ProblemKind::WrongAddress
                | ProblemKind::GatewayPage
                | ProblemKind::BotCheck
                | ProblemKind::RefusedPage
                | ProblemKind::Refused
                | ProblemKind::RateLimited => Self::Source {
                    provider: problem.provider,
                    kind: problem.kind,
                },
                ProblemKind::InvalidAddress
                | ProblemKind::Rejected
                | ProblemKind::Unusable
                | ProblemKind::NotConnected
                | ProblemKind::TooSlow
                | ProblemKind::TicketUnverified
                | ProblemKind::CatchingUp => Self::Unavailable,
            },
            _ => Self::Unavailable,
        }
    }

    /// The stored code and provider of each failure, in the schema's `CHECK` lists. A Settings
    /// address refusal never comes from a refresh, so it stores as `unavailable`, and so does a
    /// reason the provider named never gives.
    fn stored(self) -> (&'static str, Option<&'static str>) {
        use ProblemKind::{BotCheck, GatewayPage, RateLimited, Refused, RefusedPage, WrongAddress};
        let code = match self {
            Self::Unavailable => return ("unavailable", None),
            Self::TooLarge => return ("too_large", None),
            Self::Interrupted => return ("interrupted", None),
            Self::CatchingUp => return ("catching_up", None),
            Self::Source { provider, kind } => match (provider, kind) {
                ("gitlab" | "jira", Refused) => "refused",
                ("gitlab" | "jira", WrongAddress) => "wrong_address",
                ("jira", GatewayPage) => "gateway_page",
                ("gitlab" | "jira", BotCheck) => "bot_check",
                ("gitlab" | "jira", RefusedPage) => "refused_page",
                ("gitlab" | "jira", RateLimited) => "wait",
                _ => return ("unavailable", None),
            },
        };
        let Self::Source { provider, .. } = self else {
            return (code, None);
        };
        (code, Some(provider))
    }

    fn read(code: &str, provider: Option<&str>) -> Result<Self, Error> {
        use ProblemKind::{BotCheck, GatewayPage, RateLimited, Refused, RefusedPage, WrongAddress};
        let texts = match provider {
            None => {
                return match code {
                    "unavailable" => Ok(Self::Unavailable),
                    "too_large" => Ok(Self::TooLarge),
                    "interrupted" => Ok(Self::Interrupted),
                    "catching_up" => Ok(Self::CatchingUp),
                    _ => Err(Error::Internal),
                };
            }
            Some("gitlab") => &GITLAB,
            Some("jira") => &JIRA,
            Some(_) => return Err(Error::Internal),
        };
        let kind = match code {
            "refused" => Refused,
            "wrong_address" => WrongAddress,
            "gateway_page" => GatewayPage,
            "bot_check" => BotCheck,
            "refused_page" => RefusedPage,
            "wait" => RateLimited,
            _ => return Err(Error::Internal),
        };
        Ok(Self::Source {
            provider: texts.provider,
            kind,
        })
    }
}

pub trait SourceRefreshStore: Send + Sync + ProjectHistoryStore {
    fn refresh_sync(
        &self,
        actor: Actor,
        settings: Revision,
    ) -> BoxFuture<'_, Result<Snapshot<SourceSync>, Error>>;

    /// Starts a refresh under the current settings revision, or reports an active attempt.
    fn begin_refresh(
        &self,
        actor: Actor,
        revision: Revision,
    ) -> BoxFuture<'_, Result<RefreshAdmission, Error>>;

    fn refresh_receipt(
        &self,
        actor: Actor,
        id: EventCursor,
    ) -> BoxFuture<'_, Result<Snapshot<RefreshReceipt>, Error>>;

    /// Publishes a complete scan and its success together, or records a safe failure.
    fn finish_refresh(
        &self,
        attempt: RefreshAttempt,
        result: Result<SourceObservation, SourceFailure>,
    ) -> BoxFuture<'_, Result<(), Error>>;

    fn retained_reviews(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<MrIdentity>, Error>>;
    fn loaded_sprint_catalog(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<ScopedSprint>, Error>>;

    /// Marks an unfinished attempt after the previous service process has exited.
    fn recover_refresh(&self, actor: Actor) -> BoxFuture<'_, Result<(), Error>>;
}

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
            self.store()
                .write(move |tx| {
                    actor.require_operator()?;
                    if settings::revision(tx)? != revision {
                        return Err(Error::StaleRevision);
                    }
                    let current = tx
                        .query_row(
                            "SELECT id FROM queue_refresh_attempts
                             WHERE settings_revision=?1 AND state='running'",
                            [revision.as_sqlite_integer()],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?;
                    if let Some(id) = current {
                        return Ok(RefreshAdmission {
                            receipt: receipt(tx, cursor(id)?)?,
                            started: false,
                        });
                    }
                    start_refresh(tx, revision)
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
                        publish::prepare(db, result.as_ref().ok())?;
                        Ok(result)
                    },
                    move |tx, result| {
                        finish(tx, attempt, result)?;
                        publish::clear(tx)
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
                        retained.push(row_identity(row, 0)?);
                    }
                    Ok(retained)
                })
                .await
        })
    }

    fn loaded_sprint_catalog(
        &self,
        attempt: RefreshAttempt,
    ) -> BoxFuture<'_, Result<Vec<ScopedSprint>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| {
                    if settings::revision(db)? != attempt.settings_revision {
                        return Err(Error::StaleRevision);
                    }
                    let mut query = db.prepare_cached(
                        "SELECT board_id,sprint_id,label FROM loaded_sprints
                         ORDER BY board_id,sprint_id",
                    )?;
                    let mut rows = query.query([])?;
                    let mut sprints = Vec::new();
                    while let Some(row) = rows.next()? {
                        sprints.push(ScopedSprint {
                            board: row
                                .get::<_, i64>(0)?
                                .try_into()
                                .map_err(|_| Error::Internal)?,
                            id: row
                                .get::<_, i64>(1)?
                                .try_into()
                                .map_err(|_| Error::Internal)?,
                            label: row.get(2)?,
                            active: false,
                        });
                    }
                    Ok(sprints)
                })
                .await
        })
    }

    fn recover_refresh(&self, actor: Actor) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    actor.require_operator()?;
                    refresh_restart(tx)
                })
                .await
        })
    }
}

impl Queue<'_> {
    /// The sync state of the current settings, as the queue page shows it.
    pub async fn sync(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
    ) -> Result<Snapshot<QueueSync>, Error> {
        let active = sources.current().await?;
        let state = self.core.refresh_sync(actor, active.revision).await?;
        Ok(Snapshot {
            value: queue_sync(&active, state.value),
            cursor: state.cursor,
        })
    }

    /// Starts a refresh of the current settings unless one already runs, and answers the
    /// receipt of the running attempt.
    pub async fn refresh(&self, sources: &RuntimeSources) -> Result<dto::RefreshResponse, Error> {
        let context = sources.current().await?;
        if !context.collection_enabled || context.reader.is_none() {
            return Err(Error::Unavailable);
        }
        let core = self.core.clone();
        let receipt = tokio::spawn(async move {
            let actor = Actor::local_operator();
            let admission = core.begin_refresh(actor.clone(), context.revision).await?;
            if admission.started {
                if let Some(tickets) = &context.tickets {
                    tickets.invalidate_issue_details(None);
                }
                let attempt = admission.receipt.value.attempt;
                tokio::spawn(async move {
                    let _ = refresh_queue(&core, context, actor, attempt).await;
                });
            }
            Ok::<_, Error>(admission.receipt)
        })
        .await
        .map_err(|_| Error::Internal)??;
        project(receipt)
    }

    /// The receipt of one refresh attempt.
    pub async fn refresh_receipt(&self, id: EventCursor) -> Result<dto::RefreshResponse, Error> {
        project(
            self.core
                .refresh_receipt(Actor::local_operator(), id)
                .await?,
        )
    }
}

/// The sync state the queue page and the agent tools show, from the active settings and the
/// stored attempts.
pub fn queue_sync(active: &ActiveSource, sync: SourceSync) -> QueueSync {
    let error = sync.error.map(source_failure);
    QueueSync {
        mode: if active.collection_enabled {
            ConnectionsState::Connected
        } else if active.configured {
            ConnectionsState::Disconnected
        } else {
            ConnectionsState::Setup
        },
        active: sync.active,
        stale: active.configured
            && (!active.collection_enabled || sync.last_success_at_ms.is_none() || error.is_some()),
        last_attempt_at: sync
            .last_attempt_at_ms
            .and_then(Timestamp::from_unix_milliseconds),
        last_success_at: sync
            .last_success_at_ms
            .and_then(Timestamp::from_unix_milliseconds),
        error,
    }
}

/// Refreshes the compact queue from the currently configured projects.
pub async fn refresh_queue(
    store: &(impl WorkspaceStore + SourceRefreshStore + ?Sized),
    context: ActiveSource,
    actor: Actor,
    attempt: RefreshAttempt,
) -> Result<(), Error> {
    let result = async {
        let workspace = store.workspace_context(actor).await?.value;
        if workspace.revision != context.revision || context.revision != attempt.settings_revision {
            return Err(Error::StaleRevision);
        }
        let reader = context
            .reader
            .as_ref()
            .map(|connection| connection.reviews.as_ref())
            .ok_or(Error::Unavailable)?;
        match context.tickets {
            Some(jira) => {
                collect::collect(
                    store,
                    reader,
                    jira.as_ref(),
                    &context.scope,
                    workspace.projects,
                    attempt,
                )
                .await
            }
            None => scan(reader, workspace.projects)
                .await
                .map(SourceObservation::validation),
        }
    }
    .await;
    let observation = result.map_err(|error| SourceFailure::of(&error));
    if let Err(error) = store.finish_refresh(attempt, observation).await {
        let _ = store
            .finish_refresh(attempt, Err(SourceFailure::Unavailable))
            .await;
        return Err(error);
    }
    Ok(())
}

/// The sync state of `revision`'s refreshes, from its attempts: the newest one's start and
/// whether it runs, the newest success, and the error of the newest that finished.
pub(crate) fn read_sync(connection: &Connection, revision: Revision) -> Result<SourceSync, Error> {
    let state = connection
        .prepare_cached(
            "SELECT newest.started_at_ms, newest.state='running',
               (SELECT finished_at_ms FROM queue_refresh_attempts
                WHERE settings_revision=?1 AND state='succeeded' ORDER BY id DESC LIMIT 1),
               finished.error, finished.error_provider
             FROM (SELECT started_at_ms, state FROM queue_refresh_attempts
                   WHERE settings_revision=?1 ORDER BY id DESC LIMIT 1) AS newest
             LEFT JOIN (SELECT error, error_provider FROM queue_refresh_attempts
                        WHERE settings_revision=?1 AND state IN ('succeeded','failed')
                        ORDER BY id DESC LIMIT 1) AS finished ON true",
        )?
        .query_row([revision.as_sqlite_integer()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })
        .optional()?;
    let Some((attempt, active, last_success_at_ms, error, provider)) = state else {
        return Ok(SourceSync::default());
    };
    let error = error
        .as_deref()
        .map(|code| SourceFailure::read(code, provider.as_deref()))
        .transpose()?;
    Ok(SourceSync {
        active,
        last_attempt_at_ms: Some(attempt),
        last_success_at_ms,
        error,
    })
}

/// Fails every running attempt as interrupted: the process that ran it has exited.
fn refresh_restart(tx: &mut WriteTransaction<'_>) -> Result<(), Error> {
    let updated = tx.execute(
        "UPDATE queue_refresh_attempts SET state='failed',error='interrupted',finished_at_ms=?1
         WHERE state='running'",
        [unix_millis().ok_or(Error::Internal)?],
    )?;
    if updated != 0 {
        crate::events::record(tx, &[ResourceKey::QueueSync])?;
    }
    Ok(())
}

/// Starts an attempt under `revision`: every older running one is superseded, and the table
/// keeps the newest attempts and the two the sync state reads.
fn start_refresh(
    tx: &mut WriteTransaction<'_>,
    revision: Revision,
) -> Result<RefreshAdmission, Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    tx.execute(
        "UPDATE queue_refresh_attempts SET state='superseded',finished_at_ms=?1
         WHERE state='running'",
        [now],
    )?;
    let id = crate::events::record(tx, &[ResourceKey::QueueSync])?;
    tx.execute(
        "INSERT INTO queue_refresh_attempts(id,settings_revision,state,started_at_ms)
         VALUES (?1,?2,'running',?3)",
        params![id.as_sqlite_integer(), revision.as_sqlite_integer(), now],
    )?;
    tx.execute(
        "DELETE FROM queue_refresh_attempts WHERE id < coalesce(
             (SELECT id FROM queue_refresh_attempts ORDER BY id DESC LIMIT 1 OFFSET ?2),0)
           AND id IS NOT (SELECT id FROM queue_refresh_attempts
               WHERE settings_revision=?1 AND state='succeeded' ORDER BY id DESC LIMIT 1)
           AND id IS NOT (SELECT id FROM queue_refresh_attempts
               WHERE settings_revision=?1 AND state IN ('succeeded','failed')
               ORDER BY id DESC LIMIT 1)",
        params![revision.as_sqlite_integer(), KEPT_ATTEMPTS - 1],
    )?;
    Ok(RefreshAdmission {
        receipt: receipt(tx, id)?,
        started: true,
    })
}

fn finish(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    result: Result<SourceObservation, SourceFailure>,
) -> Result<(), Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    if settings::revision(tx)? != attempt.settings_revision {
        return supersede_refresh(tx, attempt, now);
    }
    let active = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue_refresh_attempts
         WHERE id=?1 AND settings_revision=?2 AND state='running')",
        params![
            attempt.id.as_sqlite_integer(),
            attempt.settings_revision.as_sqlite_integer()
        ],
        |row| row.get::<_, bool>(0),
    )?;
    if !active {
        return Ok(());
    }
    let (total, error) = match result {
        Ok(source) => match publish::publish(tx, attempt, source)? {
            Some(rows) => (Some(rows), None),
            None => return supersede_refresh(tx, attempt, now),
        },
        Err(error) => (None, Some(error.stored())),
    };
    let terminal = if error.is_some() {
        RefreshState::Failed
    } else {
        RefreshState::Succeeded
    };
    let (error, provider) = error.unzip();
    let written = tx.execute(
        "UPDATE queue_refresh_attempts
         SET state=?2,finished_at_ms=?3,total_rows=?4,error=?5,error_provider=?6
         WHERE id=?1 AND settings_revision=?7 AND state='running'",
        params![
            attempt.id.as_sqlite_integer(),
            terminal.as_str(),
            now,
            total,
            error,
            provider.flatten(),
            attempt.settings_revision.as_sqlite_integer()
        ],
    )?;
    if written != 1 {
        return Err(Error::Internal);
    }
    crate::events::record(tx, &[ResourceKey::QueueSync])?;
    Ok(())
}

fn supersede_refresh(
    tx: &mut WriteTransaction<'_>,
    attempt: RefreshAttempt,
    now: i64,
) -> Result<(), Error> {
    let changed = tx.execute(
        "UPDATE queue_refresh_attempts SET state='superseded',finished_at_ms=?2
         WHERE id=?1 AND state='running'",
        params![attempt.id.as_sqlite_integer(), now],
    )?;
    if changed != 0 {
        crate::events::record(tx, &[ResourceKey::QueueSync])?;
    }
    Ok(())
}

fn receipt(db: &Connection, id: EventCursor) -> Result<Snapshot<RefreshReceipt>, Error> {
    let value = db
        .query_row(
            "SELECT settings_revision,state,finished_at_ms,total_rows,error,error_provider
             FROM queue_refresh_attempts WHERE id=?1",
            [id.as_sqlite_integer()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let (settings_revision, state, finished_at_ms, total_rows, error, provider) = value;
    snapshot(
        db,
        RefreshReceipt {
            attempt: RefreshAttempt {
                id,
                settings_revision: Revision::try_from(settings_revision)
                    .map_err(|_| Error::Internal)?,
            },
            state: parse(&state)?,
            finished_at_ms,
            total_rows: total_rows
                .map(|count| count.try_into().map_err(|_| Error::Internal))
                .transpose()?,
            error: error
                .as_deref()
                .map(|code| SourceFailure::read(code, provider.as_deref()))
                .transpose()?,
        },
    )
}

fn cursor(value: i64) -> Result<EventCursor, Error> {
    EventCursor::try_from(value).map_err(|_| Error::Internal)
}

async fn scan(
    source: &dyn ReviewListing,
    projects: Vec<ConfiguredProject>,
) -> Result<Vec<ReviewSource>, Error> {
    let mut reviews = Vec::new();
    for project in projects {
        let records = source
            .reviews(project)
            .await
            .map_err(|error| error.refused_by(&GITLAB))?;
        if records.len() > MAX_PUBLICATION_REVIEWS - reviews.len() {
            return Err(Error::PayloadTooLarge);
        }
        reviews.extend(records);
    }
    Ok(reviews)
}

fn project(stored: Snapshot<RefreshReceipt>) -> Result<dto::RefreshResponse, Error> {
    let value = stored.value;
    Ok(Success {
        data: dto::RefreshReceipt {
            refresh_id: value.attempt.id,
            settings_revision: value.attempt.settings_revision,
            state: value.state,
            finished_at: value
                .finished_at_ms
                .map(|time| Timestamp::from_unix_milliseconds(time).ok_or(Error::Internal))
                .transpose()?,
            total_rows: value
                .total_rows
                .map(|rows| SafeCount::new(rows).ok_or(Error::Internal))
                .transpose()?,
            error: value.error.map(source_failure),
        },
        cursor: stored.cursor,
    })
}

/// The queue's sentence for the failure a refresh recorded.
fn source_failure(failure: SourceFailure) -> ErrorBody {
    if let SourceFailure::Source { provider, kind } = failure
        && let Some(texts) = provider_texts(provider)
    {
        return ErrorBody::from(&Error::Provider(texts.problem(kind, None)));
    }
    let (code, message, retryable) = match failure {
        SourceFailure::Unavailable | SourceFailure::Source { .. } => (
            ErrorCode::Unavailable,
            "Could not reach the configured review source. Test the connections in Settings to see why.",
            true,
        ),
        SourceFailure::TooLarge => (
            ErrorCode::PayloadTooLarge,
            "The review source exceeded the refresh limit.",
            false,
        ),
        SourceFailure::Interrupted => (
            ErrorCode::Unavailable,
            "The previous refresh was interrupted.",
            true,
        ),
        SourceFailure::CatchingUp => {
            return ErrorBody::from(&Error::Provider(
                GITLAB.problem(ProblemKind::CatchingUp, None),
            ));
        }
    };
    ErrorBody {
        code,
        message: message.into(),
        retryable,
    }
}
