//! What a Git hosting provider builds a web link for.

use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::MergeRequestIid;

/// A project, merge request, note, commit or file under a project's path.
#[derive(Clone, Copy, Debug)]
pub enum LinkTarget<'a> {
    Project {
        path: &'a str,
    },
    MergeRequest {
        path: &'a str,
        iid: &'a MergeRequestIid,
    },
    Note {
        path: &'a str,
        iid: &'a MergeRequestIid,
        note: &'a str,
    },
    Commit {
        path: &'a str,
        sha: &'a GitSha,
    },
    File {
        path: &'a str,
        sha: &'a GitSha,
        file: &'a str,
        line: Option<u32>,
    },
}
