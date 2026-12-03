//! The Git hosting kind of provider: the verified origin and the merge request identity under
//! it, and the contract a Git hosting provider implements.

use reviewq_protocol::ids::InvalidId;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};

pub mod descriptor;
pub mod diffs;
pub mod discussions;
pub mod links;
pub mod provider;
pub mod registry;
pub mod reviews;
pub mod services;
pub mod update_seek;

/// Longest origin text, as long as the longest ID.
const MAX_ID_BYTES: usize = 512;

/// An HTTP(S) origin canonicalized and verified by the Git hosting provider.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct GitHostingOrigin(Box<str>);

impl GitHostingOrigin {
    /// Accepts the serialization of a verified canonical URL origin.
    ///
    /// The provider proves the URL grammar, hostname normalization, port and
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

/// The verified merge request identity, independent of titles, paths and ReviewQ IDs.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct MrIdentity {
    origin: GitHostingOrigin,
    project_id: ProjectId,
    iid: MergeRequestIid,
}

impl MrIdentity {
    pub fn new(origin: GitHostingOrigin, project_id: ProjectId, iid: MergeRequestIid) -> Self {
        Self {
            origin,
            project_id,
            iid,
        }
    }

    pub fn origin(&self) -> &GitHostingOrigin {
        &self.origin
    }

    pub fn project_id(&self) -> &ProjectId {
        &self.project_id
    }

    pub fn iid(&self) -> &MergeRequestIid {
        &self.iid
    }

    /// The origin, the project ID and the IID, moved out.
    pub fn into_parts(self) -> (GitHostingOrigin, ProjectId, MergeRequestIid) {
        (self.origin, self.project_id, self.iid)
    }
}
