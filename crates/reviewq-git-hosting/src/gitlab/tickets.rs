//! Which merge requests name a ticket: the open lists, the project history pages, and the
//! candidates a lookup checks again.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use aho_corasick::AhoCorasick;
use futures_util::future::try_join;
use futures_util::stream::{self, StreamExt};
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::provider::{
    HistoryCandidate, OpenListing, ProjectHistoryPage, ProjectHistoryRow,
};
use reviewq_core::providers::git_hosting::reviews::ConfiguredProject;
use reviewq_core::providers::git_hosting::update_seek::UpdateSeek;
use reviewq_core::queue::{MAX_PUBLICATION_REVIEWS, MatchedReview};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::ProjectId;

use super::client::{GitLab, gitlab_id};
use super::lookup::{key_boundaries, project_path};
use super::merge_requests::merge_request_state;

const PAGE_LIMIT: u32 = 2_000;

/// As many candidates as are read at once: as many requests as ReviewQ sends GitLab at a time.
const CANDIDATE_READS: usize = 4;

/// As many tickets as a refresh takes one merge request to name. A release whose title lists a
/// whole sprint names a few dozen; this many is far past any real title and branch, and
/// still bounds what one odd merge request costs to store.
const MAX_MERGE_REQUEST_KEYS: usize = 320;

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
    fn named_keys<'a>(&'a self, field: &'a str) -> impl Iterator<Item = String> + 'a {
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

    pub(super) async fn match_open_reviews(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> Result<OpenListing, Error> {
        if project.origin != self.identity || keys.is_empty() {
            return Err(Error::InvalidRequest);
        }
        let matcher = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(keys.iter().map(TicketKey::as_str))
            .map_err(|_| Error::PayloadTooLarge)?;
        let id = &project.project_id;
        let path = self.project(id).await?.path_with_namespace;
        // While GitLab merges a merge request it lists it as `locked`, in neither the open
        // list nor yet merged, so both lists are read, at the same time. One that moves from
        // one list to the other between the two reads is in neither, and GitLab records the
        // move as an update, so the open pass finds it among what changed since the earlier
        // of the two lists' first answers.
        let ((mut matches, opened_at), (merging, locked_at)) = try_join(
            self.listed_matches(id, &path, "opened", &matcher, &keys),
            self.listed_matches(id, &path, "locked", &matcher, &keys),
        )
        .await?;
        // One that began to merge between the two reads is in both.
        for matched in merging {
            let iid = matched.review.identity.iid();
            if matches.iter().all(|kept| kept.review.identity.iid() != iid) {
                matches.push(matched);
            }
        }
        if matches.len() > MAX_PUBLICATION_REVIEWS {
            return Err(Error::PayloadTooLarge);
        }
        Ok(OpenListing {
            reviews: matches,
            listed_at_ms: match (opened_at, locked_at) {
                (Some(opened), Some(locked)) => Some(opened.min(locked)),
                (opened, locked) => opened.or(locked),
            },
        })
    }

    /// The merge requests GitLab lists as `state` that name one of `keys` on its own, and
    /// GitLab's clock when it answered the first read, when it sent one. The list is read
    /// oldest update first as [`UpdateSeek`] says: a merge request that leaves it mid-read
    /// moves no unread row past the read. Only one GitLab stamped at a moment the read is
    /// counting through and was still saving can be missed, and that one is among the changes
    /// the open pass reads after.
    async fn listed_matches(
        &self,
        id: &ProjectId,
        path: &str,
        state: &str,
        matcher: &AhoCorasick,
        keys: &[TicketKey],
    ) -> Result<(Vec<MatchedReview>, Option<i64>), Error> {
        let mut matches = BTreeMap::new();
        let mut seek = UpdateSeek::new(None);
        let mut first_answer = None;
        for _ in 0..PAGE_LIMIT {
            let (page, next) = self.seek_rows(id, state, seek).await?;
            seek = next;
            first_answer.get_or_insert(page.answered_at_ms);
            for row in page.rows {
                if merge_request_state(&row.state)? != MergeRequestState::Open {
                    return Err(Error::Conflict);
                }
                let mut matching = HashSet::new();
                for field in [&row.title, &row.source_branch] {
                    matching.extend(
                        matcher
                            .find_overlapping_iter(field)
                            .filter(|item| key_boundaries(field, item.start(), item.end()))
                            .map(|item| item.pattern().as_usize()),
                    );
                }
                // A merge request updated mid-read is listed again later, as it is now.
                if matching.is_empty() {
                    matches.remove(&row.iid);
                    continue;
                }
                let iid = row.iid;
                let matched = MatchedReview {
                    review: self.review(id, path, row)?,
                    keys: matching
                        .into_iter()
                        .map(|index| keys[index].clone())
                        .collect(),
                };
                matches.insert(iid, matched);
                if matches.len() > MAX_PUBLICATION_REVIEWS {
                    return Err(Error::PayloadTooLarge);
                }
            }
            if !page.more {
                return Ok((matches.into_values().collect(), first_answer.flatten()));
            }
        }
        Err(Error::PayloadTooLarge)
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
            .map(|row| {
                Ok::<_, Error>(ProjectHistoryRow {
                    iid: gitlab_id(row.iid)?,
                    closed: merge_request_state(&row.state)? != MergeRequestState::Open,
                    updated_at_ms: row.updated_at_ms()?,
                    // An open one's keys too, so a lookup sees one its open pass missed.
                    keys: self.candidate_keys(
                        &row.title,
                        &row.source_branch,
                        MAX_MERGE_REQUEST_KEYS,
                    )?,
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
        if project.origin != self.identity || candidates.len() > MAX_PUBLICATION_REVIEWS {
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
            let path = project_path(&row)?;
            verified.push(MatchedReview {
                review: self.review(id, &path, row)?,
                keys: exact,
            });
        }
        Ok(verified)
    }
}
