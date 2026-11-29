use std::collections::{BTreeSet, HashSet};

use aho_corasick::AhoCorasick;
use futures_util::future::try_join;
use reviewq_app::access::AppError;
use reviewq_app::queue::MergeRequestState;
use reviewq_app::sources::{
    ChangeOrder, HistoryCandidate, MAX_PUBLICATION_REVIEWS, MatchedReview, ProjectHistoryPage,
    ProjectHistoryRow,
};
use reviewq_app::workspace::ConfiguredProject;
use reviewq_domain::identity::{ProjectId, TicketKey};

use super::{GitLab, lookup::key_boundaries, merge_request_state};

const PAGE_LIMIT: u32 = 2_000;

/// As many tickets as a refresh takes one merge request to name. A release whose title lists a
/// whole sprint names a few dozen; this many is far past any real title and branch, and
/// still bounds what one odd merge request costs to store.
const MAX_MERGE_REQUEST_KEYS: usize = 320;

/// The tickets the title or source branch names, in key order. A merge request naming more
/// than `limit` keeps the first ones found, title first, so odd data never stops a caller.
pub(super) fn candidate_keys(
    title: &str,
    branch: &str,
    limit: usize,
) -> Result<Vec<TicketKey>, AppError> {
    let mut keys = BTreeSet::new();
    for key in [title, branch].into_iter().flat_map(named_keys) {
        if keys.len() == limit {
            break;
        }
        keys.insert(key);
    }
    keys.into_iter()
        .map(|key| key.parse().map_err(|_| AppError::InvalidRequest))
        .collect()
}

/// Whether the title or source branch names `key` on its own, as [`candidate_keys`] reads
/// them. It has no limit on how many tickets a merge request names, as it looks for one.
pub(super) fn names_key(title: &str, branch: &str, key: &TicketKey) -> bool {
    [title, branch]
        .into_iter()
        .flat_map(named_keys)
        .any(|named| named == key.as_str())
}

/// Each ticket key `field` names, uppercased: digits after a dash, and before it a run of
/// letters, digits and underscores that starts the key at its beginning or after any of its
/// underscores, so `fix_ABC-12` names `ABC-12`. Only the last 100 bytes of the run can start
/// a key, as no Jira project key is longer, and a longer run still names its key.
fn named_keys(field: &str) -> impl Iterator<Item = String> + '_ {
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
            .filter(|key| crate::jira::valid_issue_key(key))
    })
}

impl GitLab {
    pub(super) async fn match_open_reviews(
        &self,
        project: ConfiguredProject,
        keys: Vec<TicketKey>,
    ) -> Result<Vec<MatchedReview>, AppError> {
        if project.origin != self.identity || keys.is_empty() {
            return Err(AppError::InvalidRequest);
        }
        let matcher = AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(keys.iter().map(TicketKey::as_str))
            .map_err(|_| AppError::PayloadTooLarge)?;
        let id = project.project_id;
        let path = self.project(id).await?.path_with_namespace;
        // While GitLab merges a merge request it lists it as `locked`, in neither the open
        // list nor yet merged, so both lists are read, at the same time.
        let (mut matches, merging) = try_join(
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
            return Err(AppError::PayloadTooLarge);
        }
        Ok(matches)
    }

    /// The merge requests GitLab lists as `state` that name one of `keys` on its own.
    async fn listed_matches(
        &self,
        id: ProjectId,
        path: &str,
        state: &str,
        matcher: &AhoCorasick,
        keys: &[TicketKey],
    ) -> Result<Vec<MatchedReview>, AppError> {
        let mut seen = HashSet::new();
        let mut matches = Vec::new();
        for page in 1..=PAGE_LIMIT {
            let (rows, more) = self.merge_requests(id, page, state).await?;
            for row in rows {
                if !seen.insert(row.iid) {
                    return Err(AppError::Conflict);
                }
                if merge_request_state(&row.state)? != MergeRequestState::Open {
                    return Err(AppError::Conflict);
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
                if !matching.is_empty() {
                    if matches.len() == MAX_PUBLICATION_REVIEWS {
                        return Err(AppError::PayloadTooLarge);
                    }
                    matches.push(MatchedReview {
                        review: self.review(id, path, row)?,
                        keys: matching
                            .into_iter()
                            .map(|index| keys[index].clone())
                            .collect(),
                    });
                }
            }
            if !more {
                return Ok(matches);
            }
        }
        Err(AppError::PayloadTooLarge)
    }

    pub(super) async fn history_page(
        &self,
        project: ConfiguredProject,
        page: u32,
        since: Option<i64>,
        order: ChangeOrder,
    ) -> Result<ProjectHistoryPage, AppError> {
        if project.origin != self.identity || !(1..=PAGE_LIMIT).contains(&page) {
            return Err(AppError::InvalidRequest);
        }
        let (rows, more) = self
            .merge_request_page(project.project_id, page, "all", Some(order), since, None)
            .await?;
        let rows = rows
            .into_iter()
            .map(|row| {
                let iid = row.iid.try_into().map_err(|_| AppError::Unavailable)?;
                let closed = merge_request_state(&row.state)? != MergeRequestState::Open;
                let updated_at_ms = row
                    .updated_at
                    .parse::<jiff::Timestamp>()
                    .map_err(|_| AppError::Unavailable)?
                    .as_millisecond();
                let keys = if closed {
                    candidate_keys(&row.title, &row.source_branch, MAX_MERGE_REQUEST_KEYS)?
                } else {
                    Vec::new()
                };
                Ok(ProjectHistoryRow {
                    iid,
                    closed,
                    updated_at_ms,
                    title: row.title,
                    branch: row.source_branch,
                    keys,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ProjectHistoryPage { rows, more })
    }

    pub(super) async fn history_candidates(
        &self,
        project: ConfiguredProject,
        candidates: Vec<HistoryCandidate>,
    ) -> Result<Vec<MatchedReview>, AppError> {
        if project.origin != self.identity || candidates.len() > MAX_PUBLICATION_REVIEWS {
            return Err(AppError::InvalidRequest);
        }
        let id = project.project_id;
        let mut verified = Vec::new();
        for candidate in candidates {
            let row = match self.merge_request(id, candidate.iid).await {
                Ok(row) => row,
                Err(AppError::NotFound) => continue,
                Err(error) => return Err(error),
            };
            let exact: Vec<_> = candidate
                .keys
                .into_iter()
                .filter(|key| names_key(&row.title, &row.source_branch, key))
                .collect();
            if exact.is_empty() {
                continue;
            }
            // The merge request names its project's current path, so confirming candidates
            // needs no read of the project, which the open pass before it has just made.
            let path = super::lookup::project_path(&row)?;
            let review = self.review(id, &path, row)?;
            if review.state == MergeRequestState::Open {
                return Err(AppError::Conflict);
            }
            verified.push(MatchedReview {
                review,
                keys: exact,
            });
        }
        Ok(verified)
    }
}
