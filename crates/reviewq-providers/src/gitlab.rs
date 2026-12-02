use std::sync::Arc;

use futures_util::future::BoxFuture;
use reqwest::header;
use reviewq_core::Error;
use reviewq_core::access::GITLAB;
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::providers::git_hosting::provider::{
    AuthenticatedReviewHead, MergeRequestAddress, ReviewListing, ReviewTarget, UnverifiedTrack,
    WorkflowSnapshot,
};
use reviewq_core::providers::git_hosting::reviews::{
    ConfiguredProject, ReviewAuthor, ReviewSource,
};
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::providers::git_hosting::{GitHostingOrigin, MrIdentity};
use reviewq_core::providers::http::{HttpClient, Request};
use reviewq_core::settings::workspace::CheckoutBinding;
use reviewq_core::settings::{SourceLease, read_checkout};
use reviewq_core::sources::MatchedReview;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use reviewq_protocol::ids::{GitSha, TicketKey};
use serde::Deserialize;
use url::{Host, Url};

mod changes;
mod checkout;
mod lookup;
mod reviewers;
mod settings;
#[cfg(test)]
mod tests;
mod tickets;

const METADATA_LIMIT: usize = 1024 * 1024;
const MERGE_REQUEST_PAGE_BYTES: usize = 8 * 1024 * 1024;
/// As many merge requests as the refresh without Jira reads of one project.
const MAX_LISTED_REVIEWS: usize = 4_000;
/// The page sizes a list is read in, largest first. A page past the body limit, as several
/// merge requests with descriptions near GitLab's 1 MB limit make, is read again smaller; one
/// merge request always fits.
const PAGE_SIZES: [u32; 3] = [100, 20, 1];

/// A GitLab client pinned to one configured, verified transport origin.
#[derive(Clone)]
pub struct GitLab {
    origin: Url,
    identity: GitHostingOrigin,
    http: Arc<HttpClient>,
    headers: header::HeaderMap,
    patches: changes::Leases,
    discussions: Arc<DiscussionCache>,
    lease: Option<SourceLease>,
    account: Option<u64>,
}

impl ReviewListing for GitLab {
    fn verify_launch_checkout(
        &self,
        project: ConfiguredProject,
        checkout: CheckoutBinding,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            // Git not answering in time is told apart from GitLab not answering.
            let (observed, remote) =
                read_checkout(&checkout.root)
                    .await
                    .map_err(|error| match error {
                        Error::Unavailable => Error::GitUnanswered,
                        error => error,
                    })?;
            if observed != checkout {
                return Err(Error::Conflict);
            }
            self.verify_checkout_remote(project, remote).await?;
            Ok(())
        })
    }
    fn review(&self, identity: MrIdentity) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        Box::pin(async move {
            if identity.origin() != &self.identity {
                return Err(Error::NotFound);
            }
            let mr = self
                .merge_request(identity.project_id(), identity.iid())
                .await?;
            let path = lookup::project_path(&mr)?;
            self.review(identity.project_id(), &path, mr)
        })
    }

    fn workflow_snapshot(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<WorkflowSnapshot, Error>> {
        Box::pin(self.read_workflow_snapshot(identity))
    }

    fn authenticated_review_head(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<'_, Result<AuthenticatedReviewHead, Error>> {
        Box::pin(self.read_authenticated_review_head(identity))
    }

    fn discovery_evidence(
        &self,
        identity: MrIdentity,
    ) -> BoxFuture<
        '_,
        Result<reviewq_core::providers::git_hosting::provider::DiscoveryEvidence, Error>,
    > {
        Box::pin(self.read_discovery_evidence(identity))
    }

    fn trackable_review(
        &self,
        projects: Vec<ConfiguredProject>,
        canonical_url: String,
    ) -> BoxFuture<'_, Result<UnverifiedTrack, Error>> {
        Box::pin(self.track_url(projects, canonical_url))
    }

    fn reviews(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Vec<ReviewSource>, Error>> {
        Box::pin(async move {
            if project.origin != self.identity {
                return Err(Error::NotFound);
            }
            self.list_reviews(project.project_id).await
        })
    }

    /// GitLab lists a merge request it is merging apart from the others, so one that moves
    /// between the two lists while they are read is in neither.
    fn ticket_reviews(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> BoxFuture<'_, Result<reviewq_core::providers::git_hosting::provider::OpenListing, Error>>
    {
        Box::pin(self.match_open_reviews(project, keys))
    }

    fn project_history_page(
        &self,
        project: ConfiguredProject,
        seek: UpdateSeek,
    ) -> BoxFuture<
        '_,
        Result<reviewq_core::providers::git_hosting::provider::ProjectHistoryPage, Error>,
    > {
        Box::pin(self.history_page(project, seek))
    }

    fn project_latest_update(
        &self,
        project: ConfiguredProject,
    ) -> BoxFuture<'_, Result<Option<i64>, Error>> {
        Box::pin(async move {
            if project.origin != self.identity {
                return Err(Error::InvalidRequest);
            }
            let page = self
                .merge_request_page(project.project_id, 1, 1, "all", Listing::Updated)
                .await?;
            page.rows
                .first()
                .map(MergeRequest::updated_at_ms)
                .transpose()
        })
    }

    fn verify_history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<reviewq_core::providers::git_hosting::provider::HistoryCandidate>,
    ) -> BoxFuture<'_, Result<Vec<MatchedReview>, Error>> {
        Box::pin(self.history_candidates(project, candidates))
    }

    fn resolve(
        &self,
        projects: Vec<ConfiguredProject>,
        address: MergeRequestAddress,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>> {
        Box::pin(self.read_address(projects, address))
    }

    fn named(&self, target: &str) -> Result<ReviewTarget, Error> {
        self.named(target)
    }

    fn rate_pause(&self) -> std::time::Duration {
        self.http.paused_for(&self.origin)
    }
}

/// The order GitLab lists merge requests in.
#[derive(Clone, Copy)]
enum Listing {
    /// GitLab's own, newest created first.
    Created,
    /// Oldest update first, from a time inclusive when given, read as
    /// [`reviewq_core::providers::git_hosting::update_seek::UpdateSeek`] says.
    UpdatedFrom(Option<i64>),
    /// Newest update first.
    Updated,
}

/// One page of a merge request list.
struct MergeRequestPage {
    rows: Vec<MergeRequest>,
    more: bool,
    /// GitLab's clock when it answered, from the `Date` header, when it sent a valid one.
    answered_at_ms: Option<i64>,
    /// [`UpdateSeek::smaller`] as this read left it, before the rows of this page are counted.
    smaller: Option<(u32, u32)>,
}

#[derive(Deserialize)]
struct Project {
    id: u64,
    path_with_namespace: String,
}

#[derive(Deserialize)]
struct MergeRequest {
    id: Option<u64>,
    project_id: u64,
    iid: u64,
    #[serde(deserialize_with = "kept_title")]
    title: String,
    sha: Option<String>,
    state: String,
    updated_at: String,
    #[serde(deserialize_with = "kept_branch")]
    source_branch: String,
    author: Option<Author>,
    #[serde(default)]
    draft: bool,
    diff_refs: Option<changes::DiffRefs>,
    changes_count: Option<serde_json::Value>,
    references: Option<References>,
}

/// GitLab sets no limit on a branch pushed with git, so a merge request's text is kept up to
/// these many bytes rather than refused, and its ticket keys are read from the kept text
/// alone. GitLab refuses a title over 255 characters, so the title cut is only a guard.
const TITLE_BYTES: usize = 4096;
const BRANCH_BYTES: usize = 1024;

fn kept_title<'de, D: serde::Deserializer<'de>>(text: D) -> Result<String, D::Error> {
    String::deserialize(text).map(|text| kept(text, TITLE_BYTES))
}

fn kept_branch<'de, D: serde::Deserializer<'de>>(text: D) -> Result<String, D::Error> {
    String::deserialize(text).map(|text| kept(text, BRANCH_BYTES))
}

/// `text` cut to at most `limit` bytes at a character boundary. When the cut splits a word,
/// the digits it ends in go too, so `ABC-123` cut after `ABC-12` names no ticket rather than
/// the wrong one.
fn kept(mut text: String, limit: usize) -> String {
    if text.len() > limit {
        let end = text.floor_char_boundary(limit);
        let split = text[end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
        text.truncate(end);
        if split {
            let whole = text.trim_end_matches(|c: char| c.is_ascii_digit()).len();
            text.truncate(whole);
        }
    }
    text
}

#[derive(Deserialize)]
struct References {
    full: String,
}

impl MergeRequest {
    fn updated_at_ms(&self) -> Result<i64, Error> {
        self.updated_at
            .parse::<jiff::Timestamp>()
            .map(|at| at.as_millisecond())
            .map_err(|_| Error::Unavailable)
    }

    fn head_sha(&self) -> Result<GitSha, Error> {
        self.sha
            .as_deref()
            .ok_or(Error::Unavailable)?
            .parse()
            .map_err(|_| Error::Unavailable)
    }
}

#[derive(Deserialize)]
struct Author {
    id: u64,
    username: String,
}

impl GitLab {
    /// Allows HTTP only on numeric loopback without credentials.
    pub fn new(
        origin: &str,
        token: Option<&str>,
        profile: PathBuf,
        http: Arc<HttpClient>,
    ) -> Result<Self, Error> {
        Self::authenticated(origin, token, profile, http, false)
    }

    pub(crate) fn authenticated(
        origin: &str,
        token: Option<&str>,
        profile: PathBuf,
        http: Arc<HttpClient>,
        fixture: bool,
    ) -> Result<Self, Error> {
        let origin = Url::parse(origin).map_err(|_| Error::InvalidRequest)?;
        let local = match origin.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if origin.path() != "/"
            || origin.query().is_some()
            || origin.fragment().is_some()
            || !origin.username().is_empty()
            || origin.password().is_some()
            || (origin.scheme() != "https"
                && !(origin.scheme() == "http" && local && (token.is_none() || fixture)))
        {
            return Err(Error::InvalidRequest);
        }
        let identity = GitHostingOrigin::from_canonical(&origin.origin().ascii_serialization())
            .map_err(|_| Error::InvalidRequest)?;
        let mut headers = header::HeaderMap::new();
        if let Some(token) = token {
            let mut value =
                header::HeaderValue::from_str(token).map_err(|_| Error::InvalidRequest)?;
            value.set_sensitive(true);
            headers.insert(header::HeaderName::from_static("private-token"), value);
        }
        Ok(Self {
            origin,
            identity,
            http,
            headers,
            patches: changes::Leases::new(profile),
            discussions: Arc::default(),
            lease: None,
            account: None,
        })
    }

    pub fn configured_project(&self, project_id: ProjectId) -> ConfiguredProject {
        ConfiguredProject {
            origin: self.identity.clone(),
            project_id,
        }
    }

    pub(crate) fn with_lease(mut self, lease: SourceLease) -> Self {
        self.lease = Some(lease);
        self
    }

    pub(crate) fn with_account(mut self, actor: u64) -> Self {
        self.account = Some(actor);
        self
    }

    /// Keeps `discussions` as the observation of this connection's discussion reads.
    pub(crate) fn with_discussions(mut self, discussions: Arc<DiscussionCache>) -> Self {
        self.discussions = discussions;
        self
    }

    /// Reads verified metadata for the configured project before store observation.
    pub async fn list_reviews(&self, project_id: ProjectId) -> Result<Vec<ReviewSource>, Error> {
        let project = self.project(project_id).await?;
        let mut reviews = Vec::new();
        let mut smaller = None;
        loop {
            let skip = u32::try_from(reviews.len()).map_err(|_| Error::PayloadTooLarge)?;
            let page = self
                .merge_request_rows(project_id, "all", Listing::Created, skip, smaller)
                .await?;
            let read = u32::try_from(page.rows.len()).unwrap_or(u32::MAX);
            smaller = page
                .smaller
                .map(|(size, left)| (size, left.saturating_sub(read)));
            for row in page.rows {
                reviews.push(self.review(project_id, &project.path_with_namespace, row)?);
            }
            if !page.more {
                return Ok(reviews);
            }
            if reviews.len() >= MAX_LISTED_REVIEWS {
                return Err(Error::PayloadTooLarge);
            }
        }
    }

    /// The page `seek` points at of the merge requests of `project` listed as `state`, oldest
    /// update first, and where the read after it starts, as [`UpdateSeek`] says: in counted
    /// mode it also reads the one row before the page, after the page.
    async fn seek_rows(
        &self,
        project: ProjectId,
        state: &str,
        seek: UpdateSeek,
    ) -> Result<(MergeRequestPage, UpdateSeek), Error> {
        let order = Listing::UpdatedFrom(seek.since());
        let page = self
            .merge_request_rows(project, state, order, seek.skip(), seek.smaller())
            .await?;
        let at_boundary = match seek.boundary() {
            Some((offset, _)) => self
                .merge_request_page(project, offset + 1, 1, state, order)
                .await?
                .rows
                .first()
                .map(|row| merge_request_iid(row.iid))
                .transpose()?,
            None => None,
        };
        let rows = page
            .rows
            .iter()
            .map(|row| Ok((row.updated_at_ms()?, merge_request_iid(row.iid)?)))
            .collect::<Result<Vec<_>, Error>>()?;
        let next = seek.next(rows, at_boundary, page.smaller)?;
        let more = page.more || seek.moved(at_boundary);
        Ok((MergeRequestPage { more, ..page }, next))
    }

    /// The merge requests of `project` listed as `state` in `order`, after the first `skip`.
    /// It reads the largest of [`PAGE_SIZES`] that `skip` is a whole number of pages of, and a
    /// smaller one when that page is past the body limit, so every reader of a list, the
    /// refresh's included, gets past a page of very large merge requests. `smaller` keeps the
    /// smaller size only until the read has passed the rows the page too large would have held,
    /// and then goes up one size, so one very large merge request slows only the rows around
    /// it: it costs one page of 100 refused, at most one of 20, and 20 rows read one at a time,
    /// and the read is back at pages of 100 within 100 rows. Where every page of 100 is too
    /// large, each 100 rows cost one refused page and about six of 20; where every page of 20
    /// is too large too, each row costs about three requests, as a one-row page from just
    /// before the last update read holds that row again.
    async fn merge_request_rows(
        &self,
        project: ProjectId,
        state: &str,
        order: Listing,
        skip: u32,
        smaller: Option<(u32, u32)>,
    ) -> Result<MergeRequestPage, Error> {
        let mut smaller = match smaller {
            // Past what the page too large held: one size up, for the rest of what a page of
            // that size would hold from where the smaller one was refused.
            Some((size, 0)) => PAGE_SIZES
                .iter()
                .position(|known| *known == size)
                .and_then(|index| index.checked_sub(1))
                .map(|index| (PAGE_SIZES[index], PAGE_SIZES[index] - size)),
            kept => kept,
        };
        let below = smaller.map_or(u32::MAX, |(size, _)| size);
        let mut sizes = PAGE_SIZES
            .into_iter()
            .filter(|size| *size < below && skip.is_multiple_of(*size))
            .peekable();
        while let Some(size) = sizes.next() {
            match self
                .merge_request_page(project, skip / size + 1, size, state, order)
                .await
            {
                Err(Error::PayloadTooLarge) if sizes.peek().is_some() => {
                    smaller = Some((size, size));
                }
                read => return read.map(|page| MergeRequestPage { smaller, ..page }),
            }
        }
        Err(Error::PayloadTooLarge)
    }

    async fn merge_request_page(
        &self,
        project: ProjectId,
        page: u32,
        size: u32,
        state: &str,
        order: Listing,
    ) -> Result<MergeRequestPage, Error> {
        let mut url = self.url(&format!("api/v4/projects/{project}/merge_requests"))?;
        url.query_pairs_mut()
            .append_pair("page", &page.to_string())
            .append_pair("per_page", &size.to_string())
            .append_pair("scope", "all")
            .append_pair("state", state);
        if let Listing::Updated = order {
            url.query_pairs_mut()
                .append_pair("order_by", "updated_at")
                .append_pair("sort", "desc");
        }
        if let Listing::UpdatedFrom(since) = order {
            url.query_pairs_mut()
                .append_pair("order_by", "updated_at")
                .append_pair("sort", "asc");
            if let Some(since) = since {
                let time =
                    jiff::Timestamp::from_millisecond(since).map_err(|_| Error::InvalidRequest)?;
                url.query_pairs_mut()
                    .append_pair("updated_after", &time.to_string());
            }
        }
        let response = self.http.get(self.request(url)).await?;
        let more = next_page(response.headers(), page)?.is_some();
        let answered_at_ms = response
            .headers()
            .get(header::DATE)
            .and_then(|value| httpdate::parse_http_date(value.to_str().ok()?).ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_millis()).ok());
        let body = response
            .bounded_reader(
                &self.patches.profile,
                METADATA_LIMIT,
                MERGE_REQUEST_PAGE_BYTES,
            )
            .await?;
        let rows: Vec<MergeRequest> =
            tokio::task::spawn_blocking(move || serde_json::from_reader(body))
                .await
                .map_err(|_| Error::Unavailable)?
                .map_err(|_| Error::Unavailable)?;
        if let Some(lease) = &self.lease {
            lease.check().await?;
        }
        if rows.len() > size as usize || rows.iter().any(|row| row.project_id != project.get()) {
            return Err(Error::Unavailable);
        }
        if more && rows.is_empty() {
            return Err(Error::Unavailable);
        }
        Ok(MergeRequestPage {
            rows,
            more,
            answered_at_ms,
            smaller: None,
        })
    }

    async fn project(&self, project_id: ProjectId) -> Result<Project, Error> {
        let url = self.url(&format!("api/v4/projects/{project_id}"))?;
        let project = self.project_metadata(url).await?;
        if project.id != project_id.get() {
            return Err(Error::Conflict);
        }
        Ok(project)
    }

    async fn project_metadata(&self, url: Url) -> Result<Project, Error> {
        let (_, bytes) = self.get(url, METADATA_LIMIT).await?;
        let project: Project = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if project.path_with_namespace.is_empty()
            || project.path_with_namespace.len() > 512
            || project.path_with_namespace.chars().any(char::is_control)
        {
            return Err(Error::Unavailable);
        }
        Ok(project)
    }

    fn review(
        &self,
        project_id: ProjectId,
        project_path: &str,
        row: MergeRequest,
    ) -> Result<ReviewSource, Error> {
        if row.project_id != project_id.get() {
            return Err(Error::Conflict);
        }
        let head_sha = row.head_sha()?;
        let state = merge_request_state(&row.state)?;
        let updated_at_ms = row.updated_at_ms()?;
        Ok(ReviewSource {
            identity: MrIdentity::new(
                self.identity.clone(),
                project_id,
                row.iid.try_into().map_err(|_| Error::Unavailable)?,
            ),
            project_path: project_path.into(),
            title: row.title,
            author: row
                .author
                .map(|author| {
                    if !(1..=i64::MAX as u64).contains(&author.id) {
                        return Err(Error::Unavailable);
                    }
                    Ok(ReviewAuthor {
                        id: author.id,
                        username: reviewq_core::providers::safe_label(&author.username, 256)?,
                    })
                })
                .transpose()?,
            draft: row.draft,
            head_sha,
            state,
            updated_at_ms,
        })
    }

    fn url(&self, path: &str) -> Result<Url, Error> {
        self.origin.join(path).map_err(|_| Error::Internal)
    }

    async fn get(&self, url: Url, max: usize) -> Result<(header::HeaderMap, Vec<u8>), Error> {
        if url.origin() != self.origin.origin() {
            return Err(Error::Forbidden);
        }
        self.http.bounded(self.request(url), max).await
    }

    /// A GET of `url` with the token and the settings lease. GitLab's answers carry the retry
    /// and rate-limit headers the shared client reads.
    /// [GitLab](https://docs.gitlab.com/administration/settings/user_and_ip_rate_limits/)
    fn request(&self, url: Url) -> Request<'_> {
        Request {
            texts: &GITLAB,
            url,
            headers: self.headers.clone(),
            lease: self.lease.as_ref(),
            gateway: None,
        }
    }
}

fn next_page(headers: &header::HeaderMap, page: u32) -> Result<Option<u32>, Error> {
    let Some(value) = headers.get("x-next-page").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let next: u32 = value
        .to_str()
        .ok()
        .and_then(|raw| raw.parse().ok())
        .ok_or(Error::Unavailable)?;
    if page.checked_add(1) != Some(next) {
        return Err(Error::Unavailable);
    }
    Ok(Some(next))
}

/// A merge request's IID as GitLab sent it; `Unavailable` outside the IIDs ReviewQ keeps.
fn merge_request_iid(iid: u64) -> Result<MergeRequestIid, Error> {
    MergeRequestIid::try_from(iid).map_err(|_| Error::Unavailable)
}

fn merge_request_state(state: &str) -> Result<MergeRequestState, Error> {
    match state {
        // GitLab locks a merge request for the moment it is being merged; until it is
        // merged it is still open.
        "opened" | "locked" => Ok(MergeRequestState::Open),
        "closed" => Ok(MergeRequestState::Closed),
        "merged" => Ok(MergeRequestState::Merged),
        _ => Err(Error::Unavailable),
    }
}
use std::path::PathBuf;
