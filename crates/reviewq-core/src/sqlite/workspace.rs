//! Transaction-local scope checks and the configured projects.

use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::Core;
use crate::Error;
use crate::access::{Actor, ActorScope};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::git_hosting::{GitLabOrigin, MrIdentity};
use crate::hosts::identity::{HostProvider, NativeIdentity};
use crate::workspace::{ConfiguredProject, WorkspaceConfig, WorkspaceContext, WorkspaceStore};

pub(crate) enum ReadScope {
    Local,
    /// The agent tools: every configured project, never a retained review of one that is not.
    Agent,
    Review(ReviewId),
}

pub(crate) fn operator(actor: &Actor) -> Result<(), Error> {
    if !matches!(actor.scope(), ActorScope::LocalOperator) {
        return Err(Error::Forbidden);
    }
    Ok(())
}

pub(crate) fn scope(connection: &Connection, actor: &Actor) -> Result<ReadScope, Error> {
    match actor.scope() {
        ActorScope::LocalOperator => Ok(ReadScope::Local),
        ActorScope::Agent => Ok(ReadScope::Agent),
        ActorScope::NativeSession(native) => {
            native_review(connection, native).map(ReadScope::Review)
        }
    }
}

fn native_review(connection: &Connection, native: &NativeIdentity) -> Result<ReviewId, Error> {
    let review = connection
        .query_row(
            "SELECT runs.review_id FROM sessions JOIN runs USING(run_id)
         WHERE provider=?1 AND profile=?2 AND native_id=?3",
            params![
                provider_label(native.provider()),
                native.profile().as_path().as_os_str().as_bytes(),
                native.native_id().as_str()
            ],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    review.parse().map_err(|_| Error::Internal)
}

pub(crate) fn configured(connection: &Connection, identity: &MrIdentity) -> Result<bool, Error> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM configured_projects WHERE origin=?1 AND project_id=?2",
            params![
                identity.origin().as_str(),
                identity.project_id().as_sqlite_integer()
            ],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

pub(crate) fn allow_review(
    connection: &Connection,
    scope: ReadScope,
    id: &ReviewId,
    source: &MrIdentity,
) -> Result<(), Error> {
    let retained = || {
        Ok::<_, Error>(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM retained_reviews WHERE review_id=?1)",
            [id.as_str()],
            |row| row.get::<_, bool>(0),
        )?)
    };
    let discovered = || {
        Ok::<_, Error>(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_discoveries WHERE review_id=?1)",
            [id.as_str()],
            |row| row.get::<_, bool>(0),
        )?)
    };
    let allowed = match scope {
        ReadScope::Local => retained()? || (configured(connection, source)? && discovered()?),
        ReadScope::Agent => configured(connection, source)? && (retained()? || discovered()?),
        ReadScope::Review(own) => &own == id,
    };
    if !allowed {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub(crate) fn actor_key(actor: &Actor) -> [u8; 32] {
    let mut digest = Sha256::new();
    match actor.scope() {
        ActorScope::LocalOperator => digest.update(b"operator"),
        ActorScope::Agent => digest.update(b"agent"),
        ActorScope::NativeSession(native) => {
            digest.update(b"native");
            update_framed(&mut digest, provider_label(native.provider()).as_bytes());
            update_framed(
                &mut digest,
                native.profile().as_path().as_os_str().as_bytes(),
            );
            update_framed(&mut digest, native.native_id().as_str().as_bytes());
        }
    }
    digest.finalize().into()
}

pub(crate) fn provider_label(provider: HostProvider) -> &'static str {
    match provider {
        HostProvider::Codex => "codex",
        HostProvider::Claude => "claude",
    }
}

pub(crate) fn settings_revision(connection: &Connection) -> Result<Revision, Error> {
    revision_column(
        connection,
        "SELECT settings_revision FROM service_state WHERE singleton=1",
    )
}

pub(crate) fn queue_revision(connection: &Connection) -> Result<Revision, Error> {
    revision_column(
        connection,
        "SELECT queue_revision FROM service_state WHERE singleton=1",
    )
}

fn revision_column(connection: &Connection, sql: &str) -> Result<Revision, Error> {
    let value = connection.query_row(sql, [], |row| row.get::<_, i64>(0))?;
    Revision::try_from(value).map_err(|_| Error::Internal)
}

pub(crate) fn advance_queue(connection: &Connection) -> Result<(), Error> {
    let next = queue_revision(connection)?
        .checked_add(1)
        .ok_or(Error::Internal)?;
    connection.execute(
        "UPDATE service_state SET queue_revision=?1 WHERE singleton=1",
        [next.as_sqlite_integer()],
    )?;
    Ok(())
}

impl WorkspaceStore for Core {
    fn workspace_context(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<WorkspaceContext>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    if matches!(scope(tx, &actor)?, ReadScope::Review(_)) {
                        return Err(Error::Forbidden);
                    }
                    snapshot(tx, context(tx)?)
                })
                .await
        })
    }

    fn replace_workspace(
        &self,
        actor: Actor,
        expected: Revision,
        input: WorkspaceConfig,
    ) -> BoxFuture<'_, Result<Snapshot<WorkspaceContext>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    operator(&actor)?;
                    if settings_revision(tx)? != expected {
                        return Err(Error::Conflict);
                    }
                    replace(tx, input)?;
                    let next = expected.checked_add(1).ok_or(Error::Internal)?;
                    tx.execute(
                        "UPDATE service_state SET settings_revision=?1 WHERE singleton=1",
                        [next.as_sqlite_integer()],
                    )?;
                    advance_queue(tx)?;
                    crate::events::record(tx, &[ResourceKey::Settings, ResourceKey::Queue])?;
                    snapshot(tx, context(tx)?)
                })
                .await
        })
    }
}

fn context(connection: &Connection) -> Result<WorkspaceContext, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT origin, project_id FROM configured_projects ORDER BY origin, project_id",
    )?;
    let mut rows = statement.query([])?;
    let mut projects = Vec::new();
    while let Some(row) = rows.next()? {
        let origin =
            GitLabOrigin::from_canonical(row.get_ref(0)?.as_str().map_err(|_| Error::Internal)?)
                .map_err(|_| Error::Internal)?;
        let project_id = ProjectId::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?;
        projects.push(ConfiguredProject { origin, project_id });
    }
    Ok(WorkspaceContext {
        revision: settings_revision(connection)?,
        projects,
    })
}

fn replace(connection: &Connection, input: WorkspaceConfig) -> Result<(), Error> {
    let projects: HashSet<_> = input.projects.iter().collect();
    if projects.len() != input.projects.len() {
        return Err(Error::InvalidRequest);
    }
    connection.execute("DELETE FROM configured_projects", [])?;
    for project in &input.projects {
        connection.execute(
            "INSERT INTO configured_projects(origin, project_id) VALUES(?1, ?2)",
            params![
                project.origin.as_str(),
                project.project_id.as_sqlite_integer()
            ],
        )?;
    }
    Ok(())
}
