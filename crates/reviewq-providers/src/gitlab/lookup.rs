use std::borrow::Cow;
use std::collections::HashSet;

use percent_encoding::percent_decode_str;
use reviewq_app::access::AppError;
use reviewq_app::queue::{MergeRequestState, ReviewSource};
use reviewq_app::sources::{
    AuthenticatedReviewHead, MergeRequestAddress, ReviewTarget, UnverifiedTrack,
};
use reviewq_app::workspace::ConfiguredProject;
use reviewq_domain::identity::{MergeRequestIid, MrIdentity, ProjectId, TicketKey};
use serde::Deserialize;
use url::Url;

use super::{
    GitLab, MAX_PROVIDER_PAGES, METADATA_LIMIT, MergeRequest, Project, merge_request_state,
};

/// As many candidate tickets as tracking one merge request checks. Each is one read at Jira
/// in turn, and a title that names more is a release list, not the merge request's own work.
const TRACKED_KEYS: usize = 16;

enum Target<'a> {
    Web(Url),
    Project { path: &'a str, iid: MergeRequestIid },
    Ticket(String),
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
    ) -> Result<AuthenticatedReviewHead, AppError> {
        if identity.origin() != &self.identity {
            return Err(AppError::NotFound);
        }
        let actor = self.observe_authenticated_actor().await?;
        if self.account.is_some_and(|expected| expected != actor) {
            return Err(AppError::Conflict);
        }
        let payload = self
            .merge_request_payload(&identity.project_id().to_string(), identity.iid())
            .await?;
        let row: MergeRequestHead =
            serde_json::from_slice(&payload).map_err(|_| AppError::Unavailable)?;
        if row.project_id != identity.project_id().get() || row.iid != identity.iid().get() {
            return Err(AppError::Conflict);
        }
        Ok(AuthenticatedReviewHead {
            identity,
            head_sha: row.sha.parse().map_err(|_| AppError::Unavailable)?,
            state: merge_request_state(&row.state)?,
            authenticated_actor: actor,
        })
    }

    pub(super) async fn track_url(
        &self,
        projects: Vec<ConfiguredProject>,
        url: String,
    ) -> Result<UnverifiedTrack, AppError> {
        if url.len() > 2_048 || url.trim() != url {
            return Err(AppError::InvalidRequest);
        }
        let Target::Web(url) = Target::parse(&url)? else {
            return Err(AppError::InvalidRequest);
        };
        let (path, iid) = self.web_address(&url)?;
        let projects = projects
            .into_iter()
            .filter(|item| item.origin == self.identity)
            .map(|item| item.project_id)
            .collect();
        let (id, row) = self.direct_row(projects, &path, iid).await?;
        let candidate_tickets =
            super::tickets::candidate_keys(&row.title, &row.source_branch, TRACKED_KEYS)?;
        Ok(UnverifiedTrack {
            review: self.review(id, &path, row)?,
            candidate_tickets,
        })
    }

    /// Checks and reads a `resolve` target without a provider call.
    pub(super) fn named(&self, target: &str) -> Result<ReviewTarget, AppError> {
        if target.len() > 2_048 || target.is_empty() || target.trim() != target {
            return Err(AppError::InvalidRequest);
        }
        let (path, iid) = match Target::parse(target)? {
            Target::Ticket(key) => {
                // Only a key Jira could issue: the stored history keeps no other, so a key
                // such as `ABC-0123` would otherwise be found by search alone.
                if !crate::jira::valid_issue_key(&key) {
                    return Err(AppError::InvalidRequest);
                }
                let key = key.parse().map_err(|_| AppError::InvalidRequest)?;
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
    ) -> Result<ReviewSource, AppError> {
        if address.origin != self.identity {
            return Err(AppError::NotFound);
        }
        let projects = projects
            .into_iter()
            .filter(|project| project.origin == self.identity)
            .map(|project| project.project_id)
            .collect();
        let path = address.project_path;
        let (id, row) = self.direct_row(projects, &path, address.iid).await?;
        self.review(id, &path, row)
    }

    /// Up to `limit` of the closed and merged merge requests GitLab's own search finds for
    /// `key`, in GitLab's default order of newest created first, kept when the title or
    /// source branch names it exactly. One call answers for a project of any size, but the
    /// search reads titles and descriptions only: a merge request that names the ticket in
    /// its branch alone is not among them.
    pub(super) async fn searched_history(
        &self,
        project: ConfiguredProject,
        key: TicketKey,
        limit: usize,
    ) -> Result<Vec<ReviewSource>, AppError> {
        if project.origin != self.identity {
            return Err(AppError::InvalidRequest);
        }
        let id = project.project_id;
        let path = self.project(id).await?.path_with_namespace;
        let mut seen = HashSet::new();
        let mut found = Vec::new();
        // The search matches text, so a short key also finds every longer key it begins.
        // Past the page limit the newest matches answer, rather than no answer at all.
        for page in 1..=MAX_PROVIDER_PAGES {
            let (rows, more) = self
                .merge_request_page(id, page, "all", None, None, Some(key.as_str()))
                .await?;
            for row in rows {
                // A merge request created while the search pages shifts one along and is
                // read twice.
                if !seen.insert(row.iid)
                    || !super::tickets::names_key(&row.title, &row.source_branch, &key)
                    || merge_request_state(&row.state)? == MergeRequestState::Open
                {
                    continue;
                }
                found.push(self.review(id, &path, row)?);
                if found.len() >= limit {
                    return Ok(found);
                }
            }
            if !more {
                break;
            }
        }
        Ok(found)
    }

    /// Reads the merge request at exactly `path` in one call. `NotFound` unless `path` is the
    /// project's current full path and the project is one of `projects`.
    async fn direct_row(
        &self,
        projects: Vec<ProjectId>,
        path: &str,
        iid: MergeRequestIid,
    ) -> Result<(ProjectId, MergeRequest), AppError> {
        if projects.is_empty() || !valid_path(path) {
            return Err(AppError::NotFound);
        }
        let row = match self.merge_request_at(path, iid).await {
            Ok(row) => row,
            Err(AppError::NotFound) => return Err(AppError::NotFound),
            Err(error) => {
                // A project that is unreadable, renamed or not configured stays not found, as
                // when its project was read first; only then does the failure stand.
                let project = self.project_by_path(path).await?;
                let id = ProjectId::try_from(project.id).map_err(|_| AppError::Unavailable)?;
                if project.path_with_namespace != path || !projects.contains(&id) {
                    return Err(AppError::NotFound);
                }
                return Err(error);
            }
        };
        let id = ProjectId::try_from(row.project_id).map_err(|_| AppError::Unavailable)?;
        if !projects.contains(&id) || project_path(&row)? != path {
            return Err(AppError::NotFound);
        }
        Ok((id, row))
    }

    pub(super) async fn project_by_path(&self, path: &str) -> Result<Project, AppError> {
        let mut url = self.url("api/v4/projects/")?;
        url.path_segments_mut()
            .map_err(|_| AppError::Internal)?
            .pop_if_empty()
            .push(path);
        self.project_metadata(url).await
    }

    pub(super) async fn merge_request(
        &self,
        project: ProjectId,
        iid: MergeRequestIid,
    ) -> Result<MergeRequest, AppError> {
        let row = self.merge_request_at(&project.to_string(), iid).await?;
        if row.project_id != project.get() {
            return Err(AppError::Conflict);
        }
        Ok(row)
    }

    /// Reads a merge request by its project's numeric ID or full path.
    async fn merge_request_at(
        &self,
        project: &str,
        iid: MergeRequestIid,
    ) -> Result<MergeRequest, AppError> {
        let bytes = self.merge_request_payload(project, iid).await?;
        let row: MergeRequest =
            serde_json::from_slice(&bytes).map_err(|_| AppError::Unavailable)?;
        if row.iid != iid.get() {
            return Err(AppError::Conflict);
        }
        Ok(row)
    }

    async fn merge_request_payload(
        &self,
        project: &str,
        iid: MergeRequestIid,
    ) -> Result<Vec<u8>, AppError> {
        let mut url = self.url("api/v4/projects/")?;
        url.path_segments_mut()
            .map_err(|_| AppError::Internal)?
            .pop_if_empty()
            .push(project)
            .extend(["merge_requests", &iid.to_string()]);
        self.get(url, METADATA_LIMIT).await.map(|(_, bytes)| bytes)
    }

    fn web_address<'a>(&self, url: &'a Url) -> Result<(Cow<'a, str>, MergeRequestIid), AppError> {
        if url.origin() != self.origin.origin() {
            return Err(AppError::NotFound);
        }
        let (path, iid) = url
            .path()
            .strip_prefix('/')
            .and_then(|raw| raw.rsplit_once("/-/merge_requests/"))
            .ok_or(AppError::InvalidRequest)?;
        let path = percent_decode_str(path)
            .decode_utf8()
            .map_err(|_| AppError::InvalidRequest)?;
        Ok((path, iid.parse().map_err(|_| AppError::InvalidRequest)?))
    }
}

/// The current full path of the row's project, from its `references.full`
/// (`group/project!iid`).
pub(super) fn project_path(row: &MergeRequest) -> Result<String, AppError> {
    let full = &row.references.as_ref().ok_or(AppError::Unavailable)?.full;
    match Target::parse(full) {
        Ok(Target::Project { path, iid }) if iid.get() == row.iid => Ok(path.to_owned()),
        _ => Err(AppError::Unavailable),
    }
}

impl<'a> Target<'a> {
    fn parse(target: &'a str) -> Result<Self, AppError> {
        if let Ok(url) = Url::parse(target) {
            if !url.username().is_empty()
                || url.password().is_some()
                || !matches!(url.scheme(), "http" | "https")
            {
                return Err(AppError::InvalidRequest);
            }
            return Ok(Self::Web(url));
        }
        if let Some((project, iid)) = target.rsplit_once('!') {
            if !valid_path(project) {
                return Err(AppError::InvalidRequest);
            }
            return Ok(Self::Project {
                path: project,
                iid: iid.parse().map_err(|_| AppError::InvalidRequest)?,
            });
        }
        let (prefix, number) = target.split_once('-').ok_or(AppError::InvalidRequest)?;
        if prefix.is_empty()
            || prefix.len() > 40
            || number.is_empty()
            || number.len() > 19
            || !prefix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            || !number.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(AppError::InvalidRequest);
        }
        Ok(Self::Ticket(target.to_ascii_uppercase()))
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
