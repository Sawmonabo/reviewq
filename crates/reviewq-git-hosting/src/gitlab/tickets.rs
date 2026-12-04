//! Which merge requests name a ticket: the list pages with the tickets each row names, the
//! project history pages, and the candidates a lookup checks again.

use std::collections::BTreeSet;

use futures_util::stream::{self, StreamExt};
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::provider::{
    HistoryCandidate, Listed, ListedReview, ProjectHistoryPage, ProjectHistoryRow, ReviewList,
    ReviewPage,
};
use reviewq_core::providers::git_hosting::reviews::ConfiguredProject;
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::queue::MatchedReview;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::TicketKey;

use super::client::{GitLab, gitlab_id};
use super::lookup::key_boundaries;
use super::merge_requests::merge_request_state;

/// As many candidates as are read at once: as many requests as ReviewQ sends GitLab at a time.
const CANDIDATE_READS: usize = 4;

impl GitLab {
    /// The tickets the title or source branch names, in key order. A merge request naming more
    /// than `limit` keeps the first ones found, title first, so odd data never stops a caller.
    pub(super) fn candidate_keys(
        &self,
        title: &str,
        branch: &str,
        limit: usize,
    ) -> Result<Vec<TicketKey>, Error> {
        let mut keys = BTreeSet::new();
        for key in [title, branch]
            .into_iter()
            .flat_map(|field| self.named_keys(field))
        {
            if keys.len() == limit {
                break;
            }
            keys.insert(key);
        }
        keys.into_iter()
            .map(|key| key.parse().map_err(|_| Error::InvalidRequest))
            .collect()
    }

    /// Whether the title or source branch names `key` on its own, as [`Self::candidate_keys`] reads
    /// them. It has no limit on how many tickets a merge request names, as it looks for one.
    fn names_key(&self, title: &str, branch: &str, key: &TicketKey) -> bool {
        [title, branch]
            .into_iter()
            .flat_map(|field| self.named_keys(field))
            .any(|named| named == key.as_str())
    }

    /// Each ticket key `field` names, uppercased: digits after a dash, and before it a run of
    /// letters, digits and underscores that starts the key at its beginning or after any of its
    /// underscores, so `fix_ABC-12` names `ABC-12`. Only the last 100 bytes of the run can start
    /// a key, as no Jira project key is longer, and a longer run still names its key.
    pub(super) fn named_keys<'a>(&'a self, field: &'a str) -> impl Iterator<Item = String> + 'a {
        let bytes = field.as_bytes();
        field.match_indices('-').flat_map(move |(dash, _)| {
            let end = dash
                + 1
                + bytes[dash + 1..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
            let run = bytes[..dash]
                .iter()
                .rev()
                .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
                .take(100)
                .count();
            let prefix = dash - run;
            let digits = end > dash + 1;
            std::iter::once(prefix)
                .chain(
                    field[prefix..dash]
                        .match_indices('_')
                        .map(move |(i, _)| prefix + i + 1),
                )
                .filter(move |&start| digits && start < dash && key_boundaries(field, start, end))
                .map(move |start| field[start..end].to_ascii_uppercase())
                .filter(move |key| (self.is_key)(key))
        })
    }

    /// The page `seek` points at of `project`'s merge requests in `list`, oldest update first
    /// as [`UpdateSeek`] says: a merge request that leaves the list mid-read moves no unread
    /// row past the read. Each row carries every ticket it names, and a row with no head
    /// commit of its own takes its diff's, or is read on its own by a reader that keeps it.
    pub(super) async fn review_page(
        &self,
        project: ConfiguredProject,
        path: String,
        list: ReviewList,
        seek: UpdateSeek,
    ) -> Result<ReviewPage, Error> {
        if project.origin != self.identity {
            return Err(Error::InvalidRequest);
        }
        let state = match list {
            ReviewList::Open => "opened",
            ReviewList::Merging => "locked",
            ReviewList::All => "all",
        };
        let id = &project.project_id;
        let (page, next) = self.seek_rows(id, state, seek).await?;
        let rows = page
            .rows
            .into_iter()
            .map(|row| {
                let iid = gitlab_id(row.iid)?;
                let keys = self.candidate_keys(&row.title, &row.source_branch, usize::MAX)?;
                let listed = match merge_request_state(&row.state) {
                    Err(_) => Listed::UnknownState,
                    Ok(state) if row.listed_head().is_none() => Listed::HeadMissing(state),
                    Ok(_) => self
                        .listed_review(id, &path, row)?
                        .map_or(Listed::UnknownState, Listed::Review),
                };
                Ok(ListedReview { iid, keys, listed })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(ReviewPage {
            rows,
            more: page.more,
            next,
            answered_at_ms: page.answered_at_ms,
        })
    }

    pub(super) async fn history_page(
        &self,
        project: ConfiguredProject,
        seek: UpdateSeek,
    ) -> Result<ProjectHistoryPage, Error> {
        if project.origin != self.identity {
            return Err(Error::InvalidRequest);
        }
        let (page, next) = self.seek_rows(&project.project_id, "all", seek).await?;
        let rows = page
            .rows
            .into_iter()
            // A row whose state ReviewQ does not know keeps what the history last stored.
            .filter_map(|row| Some((merge_request_state(&row.state).ok()?, row)))
            .map(|(state, row)| {
                Ok::<_, Error>(ProjectHistoryRow {
                    iid: gitlab_id(row.iid)?,
                    closed: state != MergeRequestState::Open,
                    updated_at_ms: row.updated_at_ms()?,
                    // An open one's keys too, so a lookup sees one its open pass missed.
                    keys: self.candidate_keys(&row.title, &row.source_branch, usize::MAX)?,
                    title: row.title,
                    branch: row.source_branch,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ProjectHistoryPage {
            rows,
            more: page.more,
            next,
        })
    }

    pub(super) async fn history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> Result<Vec<MatchedReview>, Error> {
        if project.origin != self.identity {
            return Err(Error::InvalidRequest);
        }
        let id = &project.project_id;
        let (iids, keys): (Vec<_>, Vec<_>) = candidates
            .into_iter()
            .map(|candidate| (candidate.iid, candidate.keys))
            .unzip();
        // Read as many at a time as GitLab requests are sent at once, in their order. Built
        // first and only then polled, so the future stays one that may move between threads.
        let reads: Vec<_> = iids.iter().map(|iid| self.merge_request(id, iid)).collect();
        let mut rows = stream::iter(reads)
            .buffered(CANDIDATE_READS)
            .zip(stream::iter(keys));
        let mut verified = Vec::new();
        while let Some((row, keys)) = rows.next().await {
            let row = match row {
                Ok(row) => row,
                Err(Error::NotFound) => continue,
                // The first failure answers at once and drops the reads not started yet.
                Err(error) => return Err(error),
            };
            let exact: Vec<_> = keys
                .into_iter()
                .filter(|key| self.names_key(&row.title, &row.source_branch, key))
                .collect();
            if exact.is_empty() {
                continue;
            }
            // The merge request names its project's current path, so confirming candidates
            // needs no read of the project, which the open pass before it has just made.
            let path = self.row_path(id, &row).await?;
            // One in a state ReviewQ does not know is kept with no review read.
            let identity = MrIdentity::new(self.identity.clone(), id.clone(), gitlab_id(row.iid)?);
            verified.push(MatchedReview {
                identity,
                review: self.review(id, &path, row).await?,
                keys: exact,
            });
        }
        Ok(verified)
    }
}
