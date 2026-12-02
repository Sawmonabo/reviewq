//! GitLab's merge request lists and their paging, and the merge request row with its kept-text
//! limits.

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::reviews::{ReviewAuthor, ReviewSource};
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::providers::safe_label;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use serde::Deserialize;

use super::client::{Author, GitLab, METADATA_LIMIT, next_page, valid_id};
use super::diffs::DiffRefs;

#[cfg(test)]
mod tests;

const MERGE_REQUEST_PAGE_BYTES: usize = 8 * 1024 * 1024;
/// As many merge requests as the refresh without Jira reads of one project.
const MAX_LISTED_REVIEWS: usize = 4_000;
/// The page sizes a list is read in, largest first. A page past the body limit, as several
/// merge requests with descriptions near GitLab's 1 MB limit make, is read again smaller; one
/// merge request always fits.
const PAGE_SIZES: [u32; 3] = [100, 20, 1];
/// GitLab sets no limit on a branch pushed with git, so a merge request's text is kept up to
/// these many bytes rather than refused, and its ticket keys are read from the kept text
/// alone. GitLab refuses a title over 255 characters, so the title cut is only a guard.
const TITLE_BYTES: usize = 4096;
const BRANCH_BYTES: usize = 1024;

/// The order GitLab lists merge requests in.
#[derive(Clone, Copy)]
pub(super) enum Listing {
    /// GitLab's own, newest created first.
    Created,
    /// Oldest update first, from a time inclusive when given, read as [`UpdateSeek`] says.
    UpdatedFrom(Option<i64>),
    /// Newest update first.
    Updated,
}

/// One page of a merge request list.
pub(super) struct MergeRequestPage {
    pub(super) rows: Vec<MergeRequest>,
    pub(super) more: bool,
    /// GitLab's clock when it answered, from the `Date` header, when it sent a valid one.
    pub(super) answered_at_ms: Option<i64>,
    /// [`UpdateSeek::smaller`] as this read left it, before the rows of this page are counted.
    smaller: Option<(u32, u32)>,
}

#[derive(Deserialize)]
pub(super) struct MergeRequest {
    pub(super) id: Option<u64>,
    pub(super) project_id: u64,
    pub(super) iid: u64,
    #[serde(deserialize_with = "kept_title")]
    pub(super) title: String,
    sha: Option<String>,
    pub(super) state: String,
    pub(super) updated_at: String,
    #[serde(deserialize_with = "kept_branch")]
    pub(super) source_branch: String,
    author: Option<Author>,
    #[serde(default)]
    draft: bool,
    pub(super) diff_refs: Option<DiffRefs>,
    pub(super) changes_count: Option<serde_json::Value>,
    pub(super) references: Option<References>,
}

impl MergeRequest {
    pub(super) fn updated_at_ms(&self) -> Result<i64, Error> {
        self.updated_at
            .parse::<jiff::Timestamp>()
            .map(|at| at.as_millisecond())
            .map_err(|_| Error::Unavailable)
    }

    pub(super) fn head_sha(&self) -> Result<GitSha, Error> {
        self.sha
            .as_deref()
            .ok_or(Error::Unavailable)?
            .parse()
            .map_err(|_| Error::Unavailable)
    }
}

#[derive(Deserialize)]
pub(super) struct References {
    pub(super) full: String,
}

impl GitLab {
    /// Reads verified metadata for the configured project before store observation.
    pub(super) async fn list_reviews(
        &self,
        project_id: ProjectId,
    ) -> Result<Vec<ReviewSource>, Error> {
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
    pub(super) async fn seek_rows(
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

    pub(super) async fn merge_request_page(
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
            .get("date")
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

    pub(super) fn review(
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
                    if !valid_id(author.id) {
                        return Err(Error::Unavailable);
                    }
                    Ok(ReviewAuthor {
                        id: author.id,
                        username: safe_label(&author.username, 256)?,
                    })
                })
                .transpose()?,
            draft: row.draft,
            head_sha,
            state,
            updated_at_ms,
        })
    }
}

/// GitLab's merge request state, read once: a merge request GitLab is merging is still open.
pub(super) fn merge_request_state(state: &str) -> Result<MergeRequestState, Error> {
    match state {
        // GitLab locks a merge request for the moment it is being merged; until it is
        // merged it is still open.
        "opened" | "locked" => Ok(MergeRequestState::Open),
        "closed" => Ok(MergeRequestState::Closed),
        "merged" => Ok(MergeRequestState::Merged),
        _ => Err(Error::Unavailable),
    }
}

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

/// A merge request's IID as GitLab sent it; `Unavailable` outside the IIDs ReviewQ keeps.
fn merge_request_iid(iid: u64) -> Result<MergeRequestIid, Error> {
    MergeRequestIid::try_from(iid).map_err(|_| Error::Unavailable)
}
