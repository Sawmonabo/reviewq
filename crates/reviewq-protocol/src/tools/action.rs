//! The action tool's text and the declaration it shares with the declare route.

use serde::{Deserialize, Serialize};

use crate::api::actions::Intent;
use crate::ids::{GitSha, ReportHash, ResourceId};

/// The description the model reads for `track_posting`.
pub const TRACK_POSTING_DESCRIPTION: &str = "Records that the user's latest message explicitly asked you to post the stated GitLab comments or approval, so ReviewQ can check what gets posted. Before you post, call it with operation declare and give intent (comments, approval, both, or cancel to withdraw the request), reviewedSha, the merge request's full head SHA, and for comments and both each comment's bodySha256, the SHA-256 of its exact text, with its discussionId unless it starts a new thread. Then post through your usual GitLab tools exactly what the user asked for and nothing more. With operation reconcile, ReviewQ checks GitLab for what was posted and returns the action's state. ReviewQ itself posts nothing.";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Declaration {
    pub intent: Intent,
    pub reviewed_sha: GitSha,
    #[serde(default)]
    pub comments: Vec<CommentTarget>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommentTarget {
    pub body_sha256: ReportHash,
    pub discussion_id: Option<ResourceId>,
}
