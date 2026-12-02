//! Current project membership.

use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::ProjectId;

use crate::access::{Actor, AppFuture};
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
    fn workspace_context(&self, actor: Actor) -> AppFuture<'_, Snapshot<WorkspaceContext>>;

    /// Replaces the configured projects under one settings revision.
    fn replace_workspace(
        &self,
        actor: Actor,
        expected: Revision,
        input: WorkspaceConfig,
    ) -> AppFuture<'_, Snapshot<WorkspaceContext>>;
}
