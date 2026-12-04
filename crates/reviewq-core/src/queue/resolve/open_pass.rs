//! A ticket lookup's open pass over one project: its open lists and what changed since they were
//! first read, each read a page at a time up to the lookup's deadline. Where it stopped goes into
//! the lookup's cursor, so asking again goes on from there.

use std::collections::BTreeMap;

use futures_util::future::{BoxFuture, join};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::ids::provider::MergeRequestIid;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use super::MAX_CANDIDATES;
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{
    HistoryCandidate, Listed, ProjectHistoryRow, ReviewList, ReviewListing,
};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::providers::git_hosting::update_seek::UpdateSeek;
use crate::queue::history::{HistorySource, Watch, changes_since};

/// As many matches as a lookup keeps, newest update first: one more than an ambiguous answer
/// lists, so the answer is the one every match would give.
const KEPT: usize = MAX_CANDIDATES + 1;

/// One merge request that names the ticket, by its update, as read in this call or an earlier
/// one. Only one read in this call holds its facts.
#[derive(Deserialize, Serialize)]
pub(super) struct Match {
    pub(super) updated: i64,
    #[serde(skip)]
    pub(super) review: Option<ReviewSource>,
}

/// The matches of one project, by IID.
pub(super) type Matches = BTreeMap<MergeRequestIid, Match>;

/// A match of a project the open pass is done with: the project's index, its IID and its update.
pub(super) type Kept = (usize, MergeRequestIid, Match);

/// Where the open pass over one project stands.
#[derive(Deserialize, Serialize)]
pub(super) struct OpenPlace {
    /// The project's index in the configured projects.
    pub(super) project: usize,
    /// The project's path, once read.
    path: Option<String>,
    open: ListPlace,
    merging: ListPlace,
    /// Where the read of what changed since the lists were first read goes on, once both end.
    changes: Option<UpdateSeek>,
    /// The merge requests that read found open naming the ticket, by IID, with their update.
    noted: BTreeMap<MergeRequestIid, i64>,
}

impl OpenPlace {
    pub(super) fn new(project: usize) -> Self {
        Self {
            project,
            path: None,
            open: ListPlace::new(),
            merging: ListPlace::new(),
            changes: None,
            noted: BTreeMap::new(),
        }
    }

    /// Whether the pass sent no request yet.
    pub(super) fn untouched(&self) -> bool {
        self.path.is_none()
    }
}

/// Where the read of one of a project's open lists stands.
#[derive(Deserialize, Serialize)]
struct ListPlace {
    seek: UpdateSeek,
    /// The Git host's clock when it answered the first read, once read.
    answered: Option<Option<i64>>,
    done: bool,
    found: Matches,
}

impl ListPlace {
    fn new() -> Self {
        Self {
            seek: UpdateSeek::new(None),
            answered: None,
            done: false,
            found: Matches::new(),
        }
    }
}

/// What the open pass over one project came to in this call.
pub(super) enum Step {
    /// The project's index and its open matches.
    Done(usize, Matches),
    /// The deadline came first, or the Git host's list moved while it was read.
    Stopped(Box<OpenPlace>),
}

/// What changed in a project, as the open pass notes it: the open merge requests that name the
/// ticket.
struct Noted<'a> {
    key: &'a TicketKey,
    noted: &'a mut BTreeMap<MergeRequestIid, i64>,
}

impl Watch for Noted<'_> {
    fn note<'a>(&'a mut self, rows: &'a [ProjectHistoryRow]) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            for row in rows {
                // A merge request read again later is as that later row says.
                if !row.closed && row.keys.contains(self.key) {
                    self.noted.insert(row.iid.clone(), row.updated_at_ms);
                    keep_newest(self.noted, |updated| *updated);
                } else {
                    self.noted.remove(&row.iid);
                }
            }
            Ok(())
        })
    }
}

/// Goes on with the open pass over `project` from `place` until it ends or `deadline` comes. The
/// Git host lists a merge request it is merging apart from the open ones, and records the move
/// between the two lists as an update, so one that moved between the reads of the two lists, and
/// is in neither, is among what changed since the first read began. That read, of every call of
/// the lookup, starts there, so one that moves between calls is read too. An open merge request
/// it finds naming the key that the lists did not hold is read again and included.
pub(super) async fn advance(
    source: HistorySource<'_>,
    project: &ConfiguredProject,
    key: &TicketKey,
    mut place: OpenPlace,
    deadline: Instant,
) -> Result<Step, Error> {
    match read(source, project, key, &mut place, deadline).await {
        Ok(Some(found)) => Ok(Step::Done(place.project, found)),
        // Asking again goes on from the last page read whole.
        Ok(None) | Err(Error::Conflict) => Ok(Step::Stopped(Box::new(place))),
        Err(error) => Err(error),
    }
}

/// Keeps the [`KEPT`] newest of `matches`.
pub(super) fn keep_newest<T>(
    matches: &mut BTreeMap<MergeRequestIid, T>,
    updated: impl Fn(&T) -> i64,
) {
    while matches.len() > KEPT {
        let oldest = matches
            .iter()
            .min_by_key(|(_, value)| updated(value))
            .map(|(iid, _)| iid.clone());
        if let Some(iid) = oldest {
            matches.remove(&iid);
        }
    }
}

/// Keeps the [`KEPT`] newest of the matches `found` holds and the passes in progress at `places`
/// hold or have noted, so a cursor that holds them stays small.
pub(super) fn trim(places: &mut [OpenPlace], found: &mut Vec<Kept>) {
    let mut updates: Vec<i64> = found
        .iter()
        .map(|(_, _, matched)| matched.updated)
        .chain(places.iter().flat_map(|place| {
            let lists = [&place.open, &place.merging];
            lists
                .into_iter()
                .flat_map(|list| list.found.values().map(|matched| matched.updated))
                .chain(place.noted.values().copied())
        }))
        .collect();
    if updates.len() <= KEPT {
        return;
    }
    updates.sort_unstable_by(|left, right| right.cmp(left));
    let bound = updates[KEPT - 1];
    let mut ties = KEPT - updates.iter().filter(|updated| **updated > bound).count();
    let mut keep = |updated: i64| {
        let kept = updated > bound || (updated == bound && ties > 0);
        if updated == bound && kept {
            ties -= 1;
        }
        kept
    };
    found.retain(|(_, _, matched)| keep(matched.updated));
    for place in places {
        place.open.found.retain(|_, matched| keep(matched.updated));
        place
            .merging
            .found
            .retain(|_, matched| keep(matched.updated));
        place.noted.retain(|_, updated| keep(*updated));
    }
}

/// [`advance`], with `None` when the deadline came first. `place` moves on one whole page at a
/// time.
async fn read(
    HistorySource {
        listing,
        short_name,
        ..
    }: HistorySource<'_>,
    project: &ConfiguredProject,
    key: &TicketKey,
    place: &mut OpenPlace,
    deadline: Instant,
) -> Result<Option<Matches>, Error> {
    let path = match &place.path {
        Some(path) => path.clone(),
        None => match timeout_at(deadline, listing.project_path(project.clone())).await {
            Ok(path) => place.path.insert(path?).clone(),
            Err(_) => return Ok(None),
        },
    };
    let (open, merging) = join(
        read_list(
            listing,
            project,
            &path,
            ReviewList::Open,
            key,
            &mut place.open,
            deadline,
        ),
        read_list(
            listing,
            project,
            &path,
            ReviewList::Merging,
            key,
            &mut place.merging,
            deadline,
        ),
    )
    .await;
    open?;
    merging?;
    if !(place.open.done && place.merging.done) {
        return Ok(None);
    }
    let mut seek = match place.changes.take() {
        Some(seek) => seek,
        None => UpdateSeek::new(Some(changes_since(
            place.open.answered.flatten(),
            place.merging.answered.flatten(),
            short_name,
        )?)),
    };
    loop {
        let observed = match timeout_at(
            deadline,
            listing.project_history_page(project.clone(), seek.clone()),
        )
        .await
        {
            Ok(observed) => observed?,
            Err(_) => {
                place.changes = Some(seek);
                return Ok(None);
            }
        };
        Noted {
            key,
            noted: &mut place.noted,
        }
        .note(&observed.rows)
        .await?;
        seek = observed.next;
        if !observed.more {
            break;
        }
    }
    // Read again from here should the deadline come while the noted ones are read.
    place.changes = Some(seek);
    let mut found = std::mem::take(&mut place.open.found);
    // One that began to merge between the two reads is in both.
    for (iid, matched) in std::mem::take(&mut place.merging.found) {
        found.entry(iid).or_insert(matched);
    }
    let candidates: Vec<_> = place
        .noted
        .iter()
        .filter(|(iid, _)| !found.contains_key(*iid))
        .map(|(iid, updated)| HistoryCandidate {
            iid: iid.clone(),
            keys: vec![key.clone()],
            updated_at_ms: *updated,
        })
        .collect();
    if !candidates.is_empty() {
        let verified = timeout_at(
            deadline,
            listing.verify_history_candidates(project.clone(), candidates),
        )
        .await;
        let Ok(verified) = verified else {
            place.open.found = found;
            return Ok(None);
        };
        // One closed since is not open now; the closed pass finds it.
        for review in verified?.into_iter().filter_map(|matched| matched.review) {
            if review.state == MergeRequestState::Open {
                found.insert(
                    review.identity.iid().clone(),
                    Match {
                        updated: review.updated_at_ms,
                        review: Some(review),
                    },
                );
            }
        }
    }
    keep_newest(&mut found, |matched| matched.updated);
    Ok(Some(found))
}

/// Reads `list` of `project` from `place` until it ends or `deadline` comes, keeping in `place`
/// the open merge requests that name `key`, each as the list last held it. The list is read
/// oldest update first as [`UpdateSeek`] says: a merge request that leaves it mid-read moves no
/// unread row past the read.
async fn read_list(
    listing: &dyn ReviewListing,
    project: &ConfiguredProject,
    path: &str,
    list: ReviewList,
    key: &TicketKey,
    place: &mut ListPlace,
    deadline: Instant,
) -> Result<(), Error> {
    while !place.done {
        let page = timeout_at(
            deadline,
            listing.review_page(project.clone(), path.to_owned(), list, place.seek.clone()),
        )
        .await;
        let Ok(page) = page else {
            return Ok(());
        };
        let page = page?;
        let mut read = Vec::new();
        for row in page.rows {
            let review = match row.listed {
                Listed::Review(review) if review.state == MergeRequestState::Open => Some(review),
                Listed::HeadMissing(MergeRequestState::Open) => None,
                // One that left the open lists since the Git host listed it is read by the pass
                // after, as it is now.
                _ => {
                    read.push((row.iid, None));
                    continue;
                }
            };
            // A merge request updated mid-read is listed again later, as it is now.
            if !row.keys.contains(key) {
                read.push((row.iid, None));
                continue;
            }
            let review = match review {
                Some(review) => review,
                None => {
                    let identity = MrIdentity::new(
                        project.origin.clone(),
                        project.project_id.clone(),
                        row.iid.clone(),
                    );
                    match timeout_at(deadline, listing.review(identity)).await {
                        Ok(review) => match review? {
                            Some(review) => review,
                            // One in a state ReviewQ does not know is not known open.
                            None => {
                                read.push((row.iid, None));
                                continue;
                            }
                        },
                        Err(_) => return Ok(()),
                    }
                }
            };
            let matched = Match {
                updated: review.updated_at_ms,
                review: Some(review),
            };
            read.push((row.iid, Some(matched)));
        }
        for (iid, matched) in read {
            match matched {
                Some(matched) => {
                    place.found.insert(iid, matched);
                }
                None => {
                    place.found.remove(&iid);
                }
            }
        }
        keep_newest(&mut place.found, |matched| matched.updated);
        place.seek = page.next;
        place.answered.get_or_insert(page.answered_at_ms);
        place.done = !page.more;
    }
    Ok(())
}
