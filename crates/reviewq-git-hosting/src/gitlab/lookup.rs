//! Finding one merge request: by its web address, by `group/project!iid`, or as the
//! authenticated account sees its head.

use std::borrow::Cow;

use percent_encoding::percent_decode_str;
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::provider::{
    AuthenticatedReviewHead, MergeRequestAddress, ReviewTarget, UnverifiedTrack,
};
use reviewq_core::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use super::client::{GitLab, METADATA_LIMIT, Project, gitlab_id, number, written_id};
use super::merge_requests::{MergeRequest, merge_request_state};

/// As many candidate tickets as tracking one merge request checks. Each is one read at Jira
/// in turn, and a title that names more is a release list, not the merge request's own work.
const TRACKED_KEYS: usize = 16;

enum Target<'a> {
    Web(Url),
    Project { path: &'a str, iid: MergeRequestIid },
    Ticket(String),
}

impl<'a> Target<'a> {
    fn parse(target: &'a str) -> Result<Self, Error> {
        if let Ok(url) = Url::parse(target) {
            if !url.username().is_empty()
                || url.password().is_some()
                || !matches!(url.scheme(), "http" | "https")
            {
                return Err(Error::InvalidRequest);
            }
            return Ok(Self::Web(url));
        }
        if let Some((project, iid)) = target.rsplit_once('!') {
            if !valid_path(project) {
                return Err(Error::InvalidRequest);
            }
            return Ok(Self::Project {
                path: project,
                iid: written_id(iid)?,
            });
        }
        let (prefix, number) = target.split_once('-').ok_or(Error::InvalidRequest)?;
        if prefix.is_empty()
            || prefix.len() > 40
            || number.is_empty()
            || number.len() > 19
            || !prefix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || !number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Self::Ticket(target.to_ascii_uppercase()))
    }
}

#[derive(Deserialize)]
struct MergeRequestHead {
    project_id: u64,
    iid: u64,
    sha: String,
    state: String,
}

impl GitLab {
    pub(super) async fn read_authenticated_review_head(
        &self,
        identity: MrIdentity,
    ) -> Result<AuthenticatedReviewHead, Error> {
        if identity.origin() != &self.identity {
            return Err(Error::NotFound);
        }
        let actor = self.observe_authenticated_actor().await?;
        if self
            .account
            .as_ref()
            .is_some_and(|expected| *expected != actor)
        {
            return Err(Error::Conflict);
        }
        let row: MergeRequestHead = self
            .merge_request_json(identity.project_id().as_str(), identity.iid())
            .await?;
        if row.project_id != number(identity.project_id().as_str())?
            || row.iid != number(identity.iid().as_str())?
        {
            return Err(Error::Conflict);
        }
        Ok(AuthenticatedReviewHead {
            identity,
            head_sha: row.sha.parse().map_err(|_| Error::Unavailable)?,
            state: merge_request_state(&row.state)?,
            authenticated_actor: actor,
        })
    }

    pub(super) async fn track_url(
        &self,
        projects: Vec<ConfiguredProject>,
        url: String,
    ) -> Result<UnverifiedTrack, Error> {
        if url.len() > 2_048 || url.trim() != url {
            return Err(Error::InvalidRequest);
        }
        let Target::Web(url) = Target::parse(&url)? else {
            return Err(Error::InvalidRequest);
        };
        let (path, iid) = self.web_address(&url)?;
        let projects = projects
            .into_iter()
            .filter(|item| item.origin == self.identity)
            .map(|item| item.project_id)
            .collect();
        let (id, row) = self.direct_row(projects, &path, &iid).await?;
        let candidate_tickets =
            self.candidate_keys(&row.title, &row.source_branch, TRACKED_KEYS)?;
        Ok(UnverifiedTrack {
            review: self
                .review(&id, &path, row)
                .await?
                .ok_or(Error::Unavailable)?,
            candidate_tickets,
        })
    }

    /// Checks and reads a `resolve` target without a provider call.
    pub(super) fn named(&self, target: &str) -> Result<ReviewTarget, Error> {
        if target.len() > 2_048 || target.is_empty() || target.trim() != target {
            return Err(Error::InvalidRequest);
        }
        let (path, iid) = match Target::parse(target)? {
            Target::Ticket(key) => {
                // Only a key Jira could issue: the stored history keeps no other, so a key
                // such as `ABC-0123` would be looked for among open merge requests alone.
                if !(self.is_key)(&key) {
                    return Err(Error::InvalidRequest);
                }
                let key = key.parse().map_err(|_| Error::InvalidRequest)?;
                return Ok(ReviewTarget::Ticket(key));
            }
            Target::Web(url) => {
                let (path, iid) = self.web_address(&url)?;
                (path.into_owned(), iid)
            }
            Target::Project { path, iid } => (path.to_owned(), iid),
        };
        Ok(ReviewTarget::MergeRequest(MergeRequestAddress {
            origin: self.identity.clone(),
            project_path: path,
            iid,
        }))
    }

    pub(super) async fn read_address(
        &self,
        projects: Vec<ConfiguredProject>,
        address: MergeRequestAddress,
    ) -> Result<ReviewSource, Error> {
        if address.origin != self.identity {
            return Err(Error::NotFound);
        }
        let projects = projects
            .into_iter()
            .filter(|project| project.origin == self.identity)
            .map(|project| project.project_id)
            .collect();
        let path = address.project_path;
        let (id, row) = self.direct_row(projects, &path, &address.iid).await?;
        self.review(&id, &path, row)
            .await?
            .ok_or(Error::Unavailable)
    }

    /// Reads the merge request at exactly `path` in one call. `NotFound` unless `path` is the
    /// project's current full path and the project is one of `projects`.
    async fn direct_row(
        &self,
        projects: Vec<ProjectId>,
        path: &str,
        iid: &MergeRequestIid,
    ) -> Result<(ProjectId, MergeRequest), Error> {
        if projects.is_empty() || !valid_path(path) {
            return Err(Error::NotFound);
        }
        let row = match self.merge_request_at(path, iid).await {
            Ok(row) => row,
            Err(Error::NotFound) => return Err(Error::NotFound),
            Err(error) => {
                // A project that is unreadable, renamed or not configured stays not found, as
                // when its project was read first; only then does the failure stand.
                let project = self.project_by_path(path).await?;
                let id: ProjectId = gitlab_id(project.id)?;
                if project.path_with_namespace != path || !projects.contains(&id) {
                    return Err(Error::NotFound);
                }
                return Err(error);
            }
        };
        let id: ProjectId = gitlab_id(row.project_id)?;
        if !projects.contains(&id) || project_path(&row)? != path {
            return Err(Error::NotFound);
        }
        Ok((id, row))
    }

    pub(super) async fn project_by_path(&self, path: &str) -> Result<Project, Error> {
        let mut url = self.url("api/v4/projects/")?;
        url.path_segments_mut()
            .map_err(|_| Error::Internal)?
            .pop_if_empty()
            .push(path);
        self.project_metadata(url).await
    }

    pub(super) async fn merge_request(
        &self,
        project: &ProjectId,
        iid: &MergeRequestIid,
    ) -> Result<MergeRequest, Error> {
        let row = self.merge_request_at(project.as_str(), iid).await?;
        if row.project_id != number(project.as_str())? {
            return Err(Error::Conflict);
        }
        Ok(row)
    }

    /// Reads a merge request by its project's numeric ID or full path.
    async fn merge_request_at(
        &self,
        project: &str,
        iid: &MergeRequestIid,
    ) -> Result<MergeRequest, Error> {
        let row: MergeRequest = self.merge_request_json(project, iid).await?;
        if row.iid != number(iid.as_str())? {
            return Err(Error::Conflict);
        }
        Ok(row)
    }

    async fn merge_request_json<T: DeserializeOwned>(
        &self,
        project: &str,
        iid: &MergeRequestIid,
    ) -> Result<T, Error> {
        self.get_json(self.mr_url(project, iid, &[])?, METADATA_LIMIT)
            .await
    }

    fn web_address<'a>(&self, url: &'a Url) -> Result<(Cow<'a, str>, MergeRequestIid), Error> {
        if url.origin() != self.origin.origin() {
            return Err(Error::NotFound);
        }
        let (path, iid) = url
            .path()
            .strip_prefix('/')
            .and_then(|raw| raw.rsplit_once("/-/merge_requests/"))
            .ok_or(Error::InvalidRequest)?;
        let path = percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| Error::InvalidRequest)?;
        Ok((path, written_id(iid)?))
    }
}

impl GitLab {
    /// The current full path of the row's project: its `references.full`, or the project's
    /// own path when GitLab left that out.
    pub(super) async fn row_path(
        &self,
        id: &ProjectId,
        row: &MergeRequest,
    ) -> Result<String, Error> {
        match project_path(row) {
            Ok(path) => Ok(path),
            Err(_) => Ok(self.project(id).await?.path_with_namespace),
        }
    }
}

/// The current full path of the row's project, from its `references.full`
/// (`group/project!iid`).
pub(super) fn project_path(row: &MergeRequest) -> Result<String, Error> {
    let full = &row.references.as_ref().ok_or(Error::Unavailable)?.full;
    match Target::parse(full) {
        Ok(Target::Project { path, iid }) if number(iid.as_str()) == Ok(row.iid) => {
            Ok(path.to_owned())
        }
        _ => Err(Error::Unavailable),
    }
}

pub(super) fn valid_path(path: &str) -> bool {
    path.len() <= 512
        && path.contains('/')
        && path.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.chars().any(char::is_control)
        })
}

pub(super) fn key_boundaries(value: &str, start: usize, end: usize) -> bool {
    !value[..start]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
        && !value[end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric)
}
