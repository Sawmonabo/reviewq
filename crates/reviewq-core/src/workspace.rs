//! Current project membership.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;
use rusqlite::Connection;

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::git_hosting::GitHostingOrigin;
use crate::providers::git_hosting::reviews::ConfiguredProject;
use crate::{Core, Error, queue, settings};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceContext {
    pub revision: Revision,
    pub projects: Vec<ConfiguredProject>,
}

pub trait WorkspaceStore: Send + Sync {
    fn workspace_context(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<WorkspaceContext>, Error>>;
}

impl WorkspaceStore for Core {
    fn workspace_context(
        &self,
        actor: Actor,
    ) -> BoxFuture<'_, Result<Snapshot<WorkspaceContext>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |tx| {
                    if matches!(queue::scope(tx, &actor)?, queue::ReadScope::Review(_)) {
                        return Err(Error::Forbidden);
                    }
                    snapshot(tx, context(tx)?)
                })
                .await
        })
    }
}

fn context(connection: &Connection) -> Result<WorkspaceContext, Error> {
    let mut statement = connection.prepare_cached(
        "SELECT origin, project_id FROM settings_projects ORDER BY origin, project_id",
    )?;
    let mut rows = statement.query([])?;
    let mut projects = Vec::new();
    while let Some(row) = rows.next()? {
        let origin = GitHostingOrigin::from_canonical(
            row.get_ref(0)?.as_str().map_err(|_| Error::Internal)?,
        )
        .map_err(|_| Error::Internal)?;
        let project_id = ProjectId::try_from(row.get::<_, i64>(1)?).map_err(|_| Error::Internal)?;
        projects.push(ConfiguredProject { origin, project_id });
    }
    Ok(WorkspaceContext {
        revision: settings::revision(connection)?,
        projects,
    })
}
