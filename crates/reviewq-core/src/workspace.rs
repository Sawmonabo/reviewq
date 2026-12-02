//! Current project membership.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;

use crate::Error;
use crate::access::Actor;
use crate::events::Snapshot;
use crate::git_hosting::GitLabOrigin;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ConfiguredProject {
    pub origin: GitLabOrigin,
    pub project_id: ProjectId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceConfig {
    pub projects: Vec<ConfiguredProject>,
}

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

    /// Replaces the configured projects under one settings revision.
    fn replace_workspace(
        &self,
        actor: Actor,
        expected: Revision,
        input: WorkspaceConfig,
    ) -> BoxFuture<'_, Result<Snapshot<WorkspaceContext>, Error>>;
}
