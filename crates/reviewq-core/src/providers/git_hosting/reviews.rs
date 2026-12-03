//! What a Git hosting connection's review listing finds: merge requests, their authors, and the
//! projects they are read from.

use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{ProjectId, UserId};

use super::{GitHostingOrigin, MrIdentity};

/// Current provider evidence used to create the compact registered review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewSource {
    pub identity: MrIdentity,
    pub project_path: String,
    pub title: String,
    pub head_sha: GitSha,
    pub state: MergeRequestState,
    pub updated_at_ms: i64,
    pub author: Option<ReviewAuthor>,
    pub draft: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewAuthor {
    pub id: UserId,
    pub username: String,
}

/// A project of the workspace on the Git host it was verified on.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ConfiguredProject {
    pub origin: GitHostingOrigin,
    pub project_id: ProjectId,
}
