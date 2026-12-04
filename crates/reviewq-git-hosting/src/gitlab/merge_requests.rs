//! GitLab's merge request lists and their paging, and the merge request row with its kept-text
//! limits.

use std::collections::HashSet;

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::reviews::{ReviewAuthor, ReviewSource};
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::providers::{kept_text, safe_label};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::provider::{MergeRequestIid, ProjectId};
use serde::Deserialize;

use super::client::{Author, GitLab, METADATA_LIMIT, gitlab_id, number, valid_id};
use super::diffs::DiffRefs;

#[cfg(test)]
mod tests;

/// The page sizes a list is read in, largest first. A page whose body comes late or broken,
/// as several merge requests with very large fields can make it, is read again smaller.
const PAGE_SIZES: [u32; 3] = [100, 20, 1];
/// GitLab sets no limit on a branch pushed with git, so a merge request's text is kept up to
/// these many bytes rather than refused, and its ticket keys are read from the kept text
/// alone. GitLab refuses a title over 255 characters, so the title cut is only a guard.
const TITLE_BYTES: usize = 4096;
const BRANCH_BYTES: usize = 1024;

/// The order GitLab lists merge requests in.
#[derive(Clone, Copy)]
pub(super) enum Listing {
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
    /// How many places of the list the page asked for spans.
    size: u32,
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

    /// The head commit GitLab lists the row at: its `sha`, or else its diff's head.
    pub(super) fn listed_head(&self) -> Option<GitSha> {
        self.sha
            .as_deref()
            .or(self.diff_refs.as_ref().map(|refs| refs.head_sha.as_str()))?
            .parse()
            .ok()
    }

    pub(super) fn head_sha(&self) -> Result<GitSha, Error> {
        self.sha
            .as_deref()
            .ok_or(Error::Unavailable)?
            .parse()
            .map_err(|_| Error::Unavailable)
    }
}

/// A branch as GitLab sends it, of which only its commit is kept.
#[derive(Deserialize)]
struct BranchHead {
    commit: BranchCommit,
}

#[derive(Deserialize)]
struct BranchCommit {
    id: String,
}

#[derive(Deserialize)]
pub(super) struct References {
    pub(super) full: String,
}

impl GitLab {
    /// The page `seek` points at of the merge requests of `project` listed as `state`, oldest
    /// update first, and where the read after it starts, as [`UpdateSeek`] says: in counted
    /// mode it also reads the one row before the page, after the page.
    pub(super) async fn seek_rows(
        &self,
        project: &ProjectId,
        state: &str,
        seek: UpdateSeek,
    ) -> Result<(MergeRequestPage, UpdateSeek), Error> {
        let order = Listing::UpdatedFrom(seek.since());
        let page = self
            .merge_request_rows(project, state, order, seek.skip(), seek.smaller())
            .await?;
        let at_boundary: Option<MergeRequestIid> = match seek.boundary() {
            Some((offset, _)) => self
                .merge_request_page(project, offset + 1, 1, state, order)
                .await??
                .rows
                .first()
                .map(|row| gitlab_id(row.iid))
                .transpose()?,
            None => None,
        };
        // Every row's IID is checked as it was read; only the last one's is kept.
        let times = page
            .rows
            .iter()
            .map(|row| {
                let at = row.updated_at_ms()?;
                if !valid_id(row.iid) {
                    return Err(Error::Unavailable);
                }
                Ok(at)
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let last = page.rows.last().map(|row| gitlab_id(row.iid)).transpose()?;
        let moved = seek.moved(at_boundary.as_ref());
        let more = page.more || moved;
        // A page GitLab sent no row of, though it says there is more, is passed by its size.
        let next = if page.rows.is_empty() && page.more && !moved {
            seek.passed(page.size, page.smaller)
        } else {
            seek.next(times, last, at_boundary, page.smaller)?
        };
        Ok((MergeRequestPage { more, ..page }, next))
    }

    /// The merge requests of `project` listed as `state` in `order`, after the first `skip`.
    /// It reads the largest of [`PAGE_SIZES`] that `skip` is a whole number of pages of, and a
    /// smaller one when that page's body came late or broken, so every reader of a list, the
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
        project: &ProjectId,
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
                .await?
            {
                Err(_) if sizes.peek().is_some() => {
                    smaller = Some((size, size));
                }
                read => return read.map(|page| MergeRequestPage { smaller, ..page }),
            }
        }
        Err(Error::Unavailable)
    }

    /// One page of `project`'s merge requests. The outer error is the request's; the inner
    /// one is its body's, which came late or broken after GitLab answered, and which a smaller
    /// page may get past.
    pub(super) async fn merge_request_page(
        &self,
        project: &ProjectId,
        page: u32,
        size: u32,
        state: &str,
        order: Listing,
    ) -> Result<Result<MergeRequestPage, Error>, Error> {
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
        let response = self.http.get(self.request(url.clone())).await?;
        let more = self.next_piece(&url, response.headers()).is_some();
        let answered_at_ms = response
            .headers()
            .get("date")
            .and_then(|value| httpdate::parse_http_date(value.to_str().ok()?).ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_millis()).ok());
        let rows = match response
            .decode(|body| {
                serde_json::from_reader::<_, Vec<MergeRequest>>(body)
                    .map_err(|_| Error::Unavailable)
            })
            .await
        {
            Ok(rows) => rows,
            Err(error) => return Ok(Err(error)),
        };
        if let Some(lease) = &self.lease {
            lease.check().await?;
        }
        let project = number(project.as_str())?;
        let mut seen = HashSet::with_capacity(rows.len());
        let rows = rows
            .into_iter()
            .filter(|row| row.project_id == project && valid_id(row.iid) && seen.insert(row.iid))
            .collect::<Vec<_>>();
        Ok(Ok(MergeRequestPage {
            rows,
            more,
            answered_at_ms,
            smaller: None,
            size,
        }))
    }

    /// The row as a review of `project_id` at `project_path`, or `None` for a row whose state
    /// ReviewQ does not know, which stays as last stored. A row with no head commit of its own
    /// takes its diff's head, then its source branch's.
    pub(super) async fn review(
        &self,
        project_id: &ProjectId,
        project_path: &str,
        mut row: MergeRequest,
    ) -> Result<Option<ReviewSource>, Error> {
        if row.listed_head().is_none() && merge_request_state(&row.state).is_ok() {
            let head = self.branch_head(project_id, &row.source_branch).await?;
            row.sha = Some(head.to_string());
        }
        self.listed_review(project_id, project_path, row)
    }

    /// The row as a review of `project_id` at `project_path`, as [`Self::review`] says, for a
    /// row with a head commit of its own or its diff's.
    pub(super) fn listed_review(
        &self,
        project_id: &ProjectId,
        project_path: &str,
        row: MergeRequest,
    ) -> Result<Option<ReviewSource>, Error> {
        if row.project_id != number(project_id.as_str())? {
            return Err(Error::Conflict);
        }
        let Ok(state) = merge_request_state(&row.state) else {
            return Ok(None);
        };
        let head_sha = row.listed_head().ok_or(Error::Unavailable)?;
        let updated_at_ms = row.updated_at_ms()?;
        Ok(Some(ReviewSource {
            identity: MrIdentity::new(
                self.identity.clone(),
                project_id.clone(),
                gitlab_id(row.iid)?,
            ),
            project_path: project_path.into(),
            title: row.title,
            author: row.author.and_then(|author| {
                Some(ReviewAuthor {
                    id: gitlab_id(author.id).ok()?,
                    username: safe_label(&author.username, 256).ok()?,
                })
            }),
            draft: row.draft,
            head_sha,
            state,
            updated_at_ms,
        }))
    }

    /// The commit `branch` of `project_id` points at.
    async fn branch_head(&self, project_id: &ProjectId, branch: &str) -> Result<GitSha, Error> {
        let mut url = self.url("api/v4/projects/")?;
        url.path_segments_mut()
            .map_err(|_| Error::Internal)?
            .pop_if_empty()
            .extend([project_id.as_str(), "repository", "branches", branch]);
        let found: BranchHead = self.get_json(url, METADATA_LIMIT).await?;
        found.commit.id.parse().map_err(|_| Error::Unavailable)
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
    String::deserialize(text).map(|text| kept_text(text, TITLE_BYTES))
}

fn kept_branch<'de, D: serde::Deserializer<'de>>(text: D) -> Result<String, D::Error> {
    String::deserialize(text).map(|text| kept_text(text, BRANCH_BYTES))
}
