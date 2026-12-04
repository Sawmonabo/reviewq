//! One open GitLab connection: its origin, token, lease and account, and the reads every part of
//! the GitLab folder shares.

use std::io::Write;
use std::path::PathBuf;
use std::str::{self, FromStr};
use std::sync::Arc;

use reviewq_core::Error;
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::error::ProblemKind;
use reviewq_core::providers::connections::Identity;
use reviewq_core::providers::git_hosting::GitHostingOrigin;
use reviewq_core::providers::git_hosting::reviews::ConfiguredProject;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::http::{HeaderMap, HeaderName, HeaderValue, HttpClient, Request};
use reviewq_core::providers::paging::next_link;
use reviewq_core::providers::{origin, safe_label};
use reviewq_core::settings::ConnectionLease;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId, UserId};
use reviewq_utils::text::bounded_line;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use super::problems;

pub(super) const METADATA_LIMIT: usize = 1024 * 1024;
/// The longest project path ReviewQ keeps.
const MAX_PROJECT_PATH_BYTES: usize = 512;
/// The digits of the largest `u64`.
const DECIMAL_DIGITS: usize = 20;

/// A GitLab client pinned to one configured, verified transport origin.
pub(super) struct GitLab {
    pub(super) origin: Url,
    pub(super) identity: GitHostingOrigin,
    pub(super) http: Arc<HttpClient>,
    headers: HeaderMap,
    /// Where kept rows too large for memory are spooled.
    pub(super) scratch_dir: PathBuf,
    pub(super) discussions: Arc<DiscussionCache>,
    pub(super) lease: Option<ConnectionLease>,
    pub(super) account: Option<UserId>,
    /// The registered issue tracker's key check.
    pub(super) is_key: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

impl GitLab {
    /// Opens a connection to the saved `origin` with `token`, under the rule the origin was
    /// saved with.
    pub(super) fn open(
        origin_text: &str,
        token: &str,
        services: &GitHostingServices,
    ) -> Result<Self, Error> {
        let origin = origin(origin_text, services.validation)?;
        let identity = GitHostingOrigin::from_canonical(&origin.origin().ascii_serialization())
            .map_err(|_| Error::InvalidRequest)?;
        let mut value = HeaderValue::from_str(token).map_err(|_| Error::InvalidRequest)?;
        value.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(HeaderName::from_static("private-token"), value);
        Ok(Self {
            origin,
            identity,
            http: services.http.clone(),
            headers,
            scratch_dir: services.scratch_dir.clone(),
            discussions: Arc::default(),
            lease: None,
            account: None,
            is_key: services.is_key.clone(),
        })
    }

    pub(super) fn configured_project(&self, project_id: ProjectId) -> ConfiguredProject {
        ConfiguredProject {
            origin: self.identity.clone(),
            project_id,
        }
    }

    pub(super) async fn project(&self, project_id: &ProjectId) -> Result<Project, Error> {
        // A text that is not this host's number never reaches a path.
        let id = number(project_id.as_str())?;
        let url = self.url(&format!("api/v4/projects/{project_id}"))?;
        let project = self.project_metadata(url).await?;
        if id != project.id {
            return Err(Error::Conflict);
        }
        Ok(project)
    }

    pub(super) async fn project_metadata(&self, url: Url) -> Result<Project, Error> {
        let project: Project = self.get_json(url, METADATA_LIMIT).await?;
        if !bounded_line(&project.path_with_namespace, MAX_PROJECT_PATH_BYTES) {
            return Err(Error::Unavailable);
        }
        Ok(project)
    }

    /// The account the token belongs to, with its username as the label.
    pub(super) async fn current_user(&self) -> Result<Identity, Error> {
        let user = self.user(METADATA_LIMIT).await?;
        if !valid_id(user.id) {
            return Err(Error::Unavailable);
        }
        let label = safe_label(user.username.as_deref().ok_or(Error::Unavailable)?, 512)?;
        Ok(Identity {
            id: user.id.to_string(),
            label,
        })
    }

    /// The user the token belongs to, read up to `limit` bytes.
    pub(super) async fn user(&self, limit: usize) -> Result<User, Error> {
        self.get_json(self.url("api/v4/user")?, limit).await
    }

    pub(super) fn url(&self, path: &str) -> Result<Url, Error> {
        self.origin.join(path).map_err(|_| Error::Internal)
    }

    /// `api/v4/projects/{project}/merge_requests/{iid}`, then each of `leaf`, where `project` is
    /// the project's ID or full path. Each part is one path segment. An `iid` that is not this
    /// host's number is `NotFound` before it reaches the path.
    pub(super) fn mr_url(
        &self,
        project: &str,
        iid: &MergeRequestIid,
        leaf: &[&str],
    ) -> Result<Url, Error> {
        number(iid.as_str())?;
        let mut url = self.url("api/v4/projects/")?;
        url.path_segments_mut()
            .map_err(|_| Error::Internal)?
            .pop_if_empty()
            .push(project)
            .extend(["merge_requests", iid.as_str()])
            .extend(leaf);
        Ok(url)
    }

    pub(super) async fn get(&self, url: Url, max: usize) -> Result<(HeaderMap, Vec<u8>), Error> {
        if url.origin() != self.origin.origin() {
            return Err(Error::Forbidden);
        }
        self.http.bounded(self.request(url), max).await
    }

    /// `get`, with the body read as JSON; `Unavailable` when it is not `T`.
    pub(super) async fn get_json<T: DeserializeOwned>(
        &self,
        url: Url,
        max: usize,
    ) -> Result<T, Error> {
        let (_, body) = self.get(url, max).await?;
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    /// `url`'s list page, read through the streamed decoder with no byte cap, with its
    /// headers: `T` keeps only the fields ReviewQ uses.
    pub(super) async fn get_page<T: DeserializeOwned + Send + 'static>(
        &self,
        url: Url,
    ) -> Result<(HeaderMap, T), Error> {
        if url.origin() != self.origin.origin() {
            return Err(Error::Forbidden);
        }
        self.http
            .decoded(self.request(url), |body| {
                serde_json::from_reader(body).map_err(|_| Error::Unavailable)
            })
            .await
    }

    /// Where GitLab's list goes on after the page `url` asked for, as the answer's `headers`
    /// say: the one end rule every GitLab list reader calls. `None` only when GitLab sends
    /// neither a non-empty `x-next-page` nor a `Link` naming a next page, which is where a list
    /// ends; an empty page that says there is more is followed. A link's query is applied to
    /// `url`, because `get` refuses another origin.
    pub(super) fn next_piece(&self, url: &Url, headers: &HeaderMap) -> Option<NextPiece> {
        let numbered = headers
            .get("x-next-page")
            .is_some_and(|value| !value.is_empty());
        let link = next_link(headers);
        if !numbered && link.is_none() {
            return None;
        }
        let page = url
            .query_pairs()
            .find(|(name, _)| name == "page")
            .and_then(|(_, value)| value.parse::<u32>().ok())
            .unwrap_or(1);
        let link = link
            .and_then(|link| {
                let query = self.origin.join(link).ok()?.query()?.to_owned();
                let mut next = url.clone();
                next.set_query(Some(&query));
                Some(next)
            })
            .filter(|next| next.query() != url.query());
        Some(NextPiece {
            page: page.saturating_add(1),
            link,
        })
    }

    /// A GET of `url` with the token and the settings lease. GitLab's answers carry the retry
    /// and rate-limit headers the shared client reads.
    /// [GitLab](https://docs.gitlab.com/administration/settings/user_and_ip_rate_limits/)
    pub(super) fn request(&self, url: Url) -> Request<'_> {
        Request {
            texts: &problems::TEXTS,
            url,
            headers: self.headers.clone(),
            lease: self.lease.as_ref(),
            gateway: None,
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Project {
    pub(super) id: u64,
    pub(super) path_with_namespace: String,
}

#[derive(Deserialize)]
pub(super) struct Author {
    pub(super) id: u64,
    pub(super) username: String,
}

/// A GitLab user as its user, approval and reviewer replies send one. A reader that needs
/// `username` or `name` answers `Unavailable` without it.
#[derive(Deserialize)]
pub(super) struct User {
    pub(super) id: u64,
    pub(super) username: Option<String>,
    pub(super) name: Option<String>,
    pub(super) public_email: Option<String>,
}

/// Where a GitLab list goes on, when it does.
pub(super) struct NextPiece {
    /// The page after the one read, for a list paged by number.
    pub(super) page: u32,
    /// The page the `Link` header names next, on ReviewQ's own origin, unless it names the
    /// request just read.
    pub(super) link: Option<Url>,
}

/// Whether `error` is GitLab refusing a request itself, as it refuses an offset past its
/// limit: any client error other than 401, 403 and 429.
pub(super) fn refused(error: &Error) -> bool {
    matches!(error, Error::NotFound)
        || matches!(
            error.kind(),
            Some(ProblemKind::Rejected | ProblemKind::WrongAddress)
        )
}

/// Whether GitLab's numeric ID is one ReviewQ keeps: 1 to `i64::MAX`.
pub(super) fn valid_id(id: u64) -> bool {
    (1..=i64::MAX as u64).contains(&id)
}

/// GitLab's numeric ID `id` as the text ID ReviewQ keeps, or `Unavailable` when GitLab sent a
/// number ReviewQ does not keep. The decimal is written on the stack, so the ID's own text is
/// the one allocation.
pub(super) fn gitlab_id<T: FromStr>(id: u64) -> Result<T, Error> {
    if !valid_id(id) {
        return Err(Error::Unavailable);
    }
    let mut digits = [0_u8; DECIMAL_DIGITS];
    let mut rest = &mut digits[..];
    write!(rest, "{id}").map_err(|_| Error::Internal)?;
    let written = DECIMAL_DIGITS - rest.len();
    str::from_utf8(&digits[..written])
        .map_err(|_| Error::Internal)?
        .parse()
        .map_err(|_| Error::Unavailable)
}

/// `text` as an ID when it is written as GitLab writes its IDs, or `InvalidRequest`.
pub(super) fn written_id<T: FromStr>(text: &str) -> Result<T, Error> {
    number(text).map_err(|_| Error::InvalidRequest)?;
    text.parse().map_err(|_| Error::InvalidRequest)
}

/// The number GitLab writes as the ID text `id`, or `NotFound` when `id` is not written as
/// GitLab writes its IDs.
pub(super) fn number(id: &str) -> Result<u64, Error> {
    id.parse::<u64>()
        .ok()
        .filter(|number| valid_id(*number) && !id.starts_with(['0', '+']))
        .ok_or(Error::NotFound)
}

/// The text GitLab's IDs are written in: the decimal of a number ReviewQ keeps.
pub(super) fn canonical_number(text: &str) -> Option<String> {
    text.parse::<u64>()
        .ok()
        .filter(|number| valid_id(*number))
        .map(|number| number.to_string())
}
