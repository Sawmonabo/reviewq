//! The verified Git hosting origin and the merge request identity under it.

use reviewq_protocol::ids::InvalidId;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};

/// Longest origin text, as long as the longest ID.
const MAX_ID_BYTES: usize = 512;

/// An HTTP(S) origin canonicalized and verified by the GitLab adapter.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct GitLabOrigin(Box<str>);

impl GitLabOrigin {
    /// Accepts the serialization of a verified canonical URL origin.
    ///
    /// The adapter proves the URL grammar, hostname normalization, port and
    /// authority before calling this constructor. This checks the boundary
    /// representation without an independent URL parser.
    pub fn from_canonical(value: &str) -> Result<Self, InvalidId> {
        let authority = value
            .strip_prefix("https://")
            .or_else(|| value.strip_prefix("http://"))
            .ok_or(InvalidId)?;
        if authority.is_empty()
            || value.len() > MAX_ID_BYTES
            || !authority.bytes().all(|byte| byte.is_ascii_graphic())
            || authority.contains(['/', '?', '#', '@', '\\'])
        {
            return Err(InvalidId);
        }
        Ok(Self(value.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The verified GitLab identity independent of titles, paths and ReviewQ IDs.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct MrIdentity {
    origin: GitLabOrigin,
    project_id: ProjectId,
    iid: MergeRequestIid,
}

impl MrIdentity {
    pub fn new(origin: GitLabOrigin, project_id: ProjectId, iid: MergeRequestIid) -> Self {
        Self {
            origin,
            project_id,
            iid,
        }
    }

    pub fn origin(&self) -> &GitLabOrigin {
        &self.origin
    }

    pub fn project_id(&self) -> ProjectId {
        self.project_id
    }

    pub fn iid(&self) -> MergeRequestIid {
        self.iid
    }
}
