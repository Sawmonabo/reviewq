//! Resolving the review a command names: a review ID, a registered session key, or a merge
//! request or ticket the current source can find.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use reviewq_protocol::api::queue::{LookupState, MergeRequestState, UnfinishedLookup};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{PageCursor, ReviewId, SessionKey, TicketKey};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};

use self::open_pass::{Kept, Match, OpenPlace, Step, advance, trim};
use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::providers::git_hosting::provider::{HistoryCandidate, ReviewListing, ReviewTarget};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::queue::history::{Changes, HISTORY_PAGES, HistorySource, ProjectHistoryStore, catch_up};
use crate::settings::git_hosting;
use crate::{Core, Error};

mod open_pass;
#[cfg(test)]
mod tests;

/// As many matches as an ambiguous answer lists, and as many closed merge requests as one
/// lookup reads at a time to confirm them: a ticket that a hundred closed merge requests name
/// is ambiguous long before the last one is read.
const MAX_CANDIDATES: usize = 20;

/// How long one lookup call reads before it answers that it is not done, with a cursor the same
/// request goes on from. It is shorter than the 30 seconds a model's `get_review` call gets, so
/// ReviewQ answers in its own words.
const LOOKUP_TIME: Duration = Duration::from_secs(20);

/// As many reads as a lookup runs at once, of projects or of candidates: as many as Git host
/// requests ReviewQ sends at a time, so the requests are always busy while one read waits on
/// its answer, and more would only wait for them.
const AT_ONCE: usize = 4;

/// What a ticket lookup's cursor is sealed for.
const LOOKUP_SCOPE: &[u8] = b"reviewq-ticket-lookup-v1";

pub enum ResolvedReview {
    Review(ReviewId, Option<SessionKey>),
    Alternatives(Vec<String>),
    Unfinished(UnfinishedLookup),
}

pub enum ReviewResolution {
    Found(ReviewSource),
    Ambiguous(Vec<String>),
    Unfinished(UnfinishedLookup),
}

/// Where a ticket lookup goes on from: the ticket, the settings revision its projects were read
/// under, and how far it got.
#[derive(Deserialize, Serialize)]
struct LookupCursor {
    key: TicketKey,
    settings: Revision,
    phase: Phase,
}

#[derive(Deserialize, Serialize)]
enum Phase {
    /// The open pass: the first project not started, the passes in progress, and the matches of
    /// the projects it is done with.
    Open {
        next: usize,
        running: Vec<OpenPlace>,
        found: Vec<Kept>,
    },
    /// The closed pass: the stored history holds what its scan read, and the place how far
    /// the confirmation of the stored candidates got.
    Closed(ClosedPlace),
}

/// How far a lookup's closed pass confirmed the stored candidates, in the order it confirms
/// them: newest update first, then by project, then by IID. Each call goes on after the last
/// one confirmed, so a lookup ends whatever the number of candidates.
#[derive(Default, Deserialize, Serialize)]
struct ClosedPlace {
    /// The last candidate confirmed: its update, its project's index and its IID.
    checked: Option<(i64, usize, MergeRequestIid)>,
    /// The matches so far.
    found: Vec<Kept>,
}

impl ClosedPlace {
    /// Notes `review`, of the project at `index`, as a match.
    fn note(&mut self, index: usize, review: &ReviewSource) {
        let iid = review.identity.iid();
        if !self
            .found
            .iter()
            .any(|(of, at, _)| *of == index && at == iid)
        {
            self.found.push((
                index,
                iid.clone(),
                Match {
                    updated: review.updated_at_ms,
                    review: None,
                },
            ));
        }
    }
}

impl Phase {
    /// Where a lookup starts.
    fn start() -> Self {
        Self::Open {
            next: 0,
            running: Vec::new(),
            found: Vec::new(),
        }
    }
}

/// What one call of a ticket lookup came to.
enum Lookup {
    Answered(ReviewResolution),
    Unfinished(Phase),
}

/// What one call of a lookup's passes found.
enum Reached {
    Found(Vec<ReviewSource>),
    Unfinished(Phase),
}

/// The review `target` names, with the session when `target` is a registered session key, the
/// merge request addresses to choose from when it names several, or the cursor to ask again
/// with when its lookup has not finished. `cursor` is the one an earlier call of the same
/// request answered.
pub async fn resolve(
    core: &Core,
    actor: &Actor,
    target: &str,
    cursor: Option<PageCursor>,
) -> Result<ResolvedReview, Error> {
    if let Ok(id) = target.parse::<ReviewId>() {
        match core
            .sessions()
            .resolve_selection(actor.clone(), id.clone(), None)
            .await
        {
            Ok(_) => return Ok(ResolvedReview::Review(id, None)),
            Err(Error::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if let Ok(key) = target.parse::<SessionKey>()
        && let Some(binding) = core
            .sessions()
            .registered_session(actor.clone(), key)
            .await?
    {
        return Ok(ResolvedReview::Review(
            binding.review_id().clone(),
            Some(binding.session_key().clone()),
        ));
    }
    let active = core.settings().connections().await?;
    let source = active.reader.ok_or(Error::NotFound)?.reviews;
    let workspace = core.settings().workspace(actor.clone()).await?.value;
    if active.revision != workspace.revision {
        return Err(Error::StaleRevision);
    }
    let resolved = resolve_review(
        core,
        source.as_ref(),
        workspace.projects,
        workspace.revision,
        target.to_owned(),
        cursor,
    )
    .await?;
    if core.settings().connections().await?.revision != active.revision {
        return Err(Error::StaleRevision);
    }
    match resolved {
        ReviewResolution::Ambiguous(urls) => Ok(ResolvedReview::Alternatives(urls)),
        ReviewResolution::Unfinished(unfinished) => Ok(ResolvedReview::Unfinished(unfinished)),
        ReviewResolution::Found(found) => core
            .queue()
            .review_by_mr(actor.clone(), found.identity)
            .await
            .map(|id| ResolvedReview::Review(id, None)),
    }
}

/// Finds the review `target` names. For a URL or project/IID: the stored review whose path
/// was current at the last successful refresh, when there is one, otherwise what `source`
/// reads in `projects`. For a ticket: its one open merge request, or its one closed or merged
/// one when none is open, or a cursor to ask again with when the lookup has not finished in
/// [`LOOKUP_TIME`]. `projects` are the ones of the `settings` revision, and `cursor` is the one
/// an earlier call for the same ticket answered: `CursorExpired` for one of another ticket or
/// revision.
pub async fn resolve_review(
    core: &Core,
    source: &dyn ReviewListing,
    projects: Vec<ConfiguredProject>,
    settings: Revision,
    target: String,
    cursor: Option<PageCursor>,
) -> Result<ReviewResolution, Error> {
    let key = match source.named(&target)? {
        ReviewTarget::Ticket(key) => key,
        ReviewTarget::MergeRequest(_) if cursor.is_some() => return Err(Error::CursorExpired),
        ReviewTarget::MergeRequest(address) => {
            let review = match core.queue().known_review(address.clone()).await? {
                Some(review) => review,
                None => source.resolve(projects, address).await?,
            };
            return Ok(ReviewResolution::Found(review));
        }
    };
    let phase = match cursor {
        None => Phase::start(),
        Some(cursor) => {
            let lookup: LookupCursor = core.decode_cursor(LOOKUP_SCOPE, cursor.as_str())?;
            if lookup.key != key || lookup.settings != settings {
                return Err(Error::CursorExpired);
            }
            lookup.phase
        }
    };
    let host = git_hosting(core)?.descriptor();
    let source = HistorySource {
        listing: source,
        texts: host.texts,
        short_name: host.short_name,
    };
    let web_url = |review: &ReviewSource| review.web_url(core);
    let deadline = Instant::now() + LOOKUP_TIME;
    match resolve_ticket(
        core,
        source,
        projects,
        key.clone(),
        phase,
        deadline,
        &web_url,
    )
    .await?
    {
        Lookup::Answered(resolution) => Ok(resolution),
        Lookup::Unfinished(phase) => {
            let position = LookupCursor {
                key,
                settings,
                phase,
            };
            let cursor = core.encode_cursor(LOOKUP_SCOPE, &position)?;
            Ok(ReviewResolution::Unfinished(UnfinishedLookup {
                state: LookupState::Unfinished,
                message: host
                    .texts
                    .problem(ProblemKind::Unfinished, None)
                    .message
                    .into_owned(),
                cursor: PageCursor::new(&cursor).map_err(|_| Error::Internal)?,
            }))
        }
    }
}

/// The session a command acts on: the one `target` resolved to, else the one `requested`
/// names. `NotFound` when both name a session and they differ.
pub fn session(
    resolved: Option<SessionKey>,
    requested: Option<&str>,
) -> Result<Option<SessionKey>, Error> {
    let requested = requested
        .map(str::parse::<SessionKey>)
        .transpose()
        .map_err(|_| Error::InvalidRequest)?;
    if let (Some(found), Some(exact)) = (&resolved, &requested)
        && found != exact
    {
        return Err(Error::NotFound);
    }
    Ok(resolved.or(requested))
}

/// The ticket's one open merge request in `projects`, or its one closed or merged one when
/// none is open, read from `phase` until `deadline`. Several matches come back as their URLs,
/// which `web_url` builds, most recently updated first. `source` holds the Git hosting
/// provider's sentences.
async fn resolve_ticket(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    projects: Vec<ConfiguredProject>,
    key: TicketKey,
    phase: Phase,
    deadline: Instant,
    web_url: &(dyn Fn(&ReviewSource) -> Result<String, Error> + Sync),
) -> Result<Lookup, Error> {
    let mut found = match find(store, source, &projects, &key, phase, deadline).await? {
        Reached::Found(found) => found,
        Reached::Unfinished(phase) => return Ok(Lookup::Unfinished(phase)),
    };
    // IIDs order the merge requests of one project only, so the answer orders by last update.
    found.sort_by_key(|review| Reverse(review.updated_at_ms));
    if found.len() == 1 {
        return found
            .pop()
            .map(|review| Lookup::Answered(ReviewResolution::Found(review)))
            .ok_or(Error::NotFound);
    }
    if found.is_empty() {
        return Err(Error::NotFound);
    }
    found
        .iter()
        .take(MAX_CANDIDATES)
        .map(web_url)
        .collect::<Result<_, _>>()
        .map(|urls| Lookup::Answered(ReviewResolution::Ambiguous(urls)))
}

/// The open merge requests that name `key`, or else the closed and merged ones, read from
/// `phase` until `deadline`. The open pass needs no stored history, so an open match answers at
/// once. The Git host's own search reads titles and descriptions only, so the closed ones come
/// from the history the queue refresh stores, brought up to date first: a merge request that
/// names the ticket in its source branch alone is found too. What the closed pass reads of the
/// history is saved as it reads, so a call cut short there goes on from it.
async fn find(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    projects: &[ConfiguredProject],
    key: &TicketKey,
    phase: Phase,
    deadline: Instant,
) -> Result<Reached, Error> {
    let mut place = match phase {
        Phase::Open {
            next,
            running,
            found,
        } => match open_matches(source, projects, key, next, running, found, deadline).await? {
            Reached::Found(open) if open.is_empty() => ClosedPlace::default(),
            reached => return Ok(reached),
        },
        Phase::Closed(place) => place,
    };
    if place
        .found
        .iter()
        .any(|(project, _, _)| *project >= projects.len())
        || place
            .checked
            .as_ref()
            .is_some_and(|(_, project, _)| *project >= projects.len())
    {
        return Err(Error::CursorExpired);
    }
    match timeout_at(
        deadline,
        closed_matches(store, source, projects, key, &mut place),
    )
    .await
    {
        Ok(Ok(found)) => Ok(Reached::Found(found)),
        // The stored history moved or was cleared while this read it, or holds more than one
        // call reads: what was read is saved, and asking again goes on.
        Ok(Err(error))
            if matches!(error, Error::Conflict)
                || error.kind() == Some(ProblemKind::Unfinished) =>
        {
            Ok(Reached::Unfinished(Phase::Closed(place)))
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Ok(Reached::Unfinished(Phase::Closed(place))),
    }
}

/// The open pass from the first project not started, `next`, with the passes in progress,
/// `running`, and the matches of the projects done, `found`. Projects are read [`AT_ONCE`] at a
/// time. A match an earlier call read is read again, as it is now.
async fn open_matches(
    source: HistorySource<'_>,
    projects: &[ConfiguredProject],
    key: &TicketKey,
    next: usize,
    running: Vec<OpenPlace>,
    mut found: Vec<Kept>,
    deadline: Instant,
) -> Result<Reached, Error> {
    if next > projects.len()
        || running.iter().any(|place| place.project >= next)
        || found
            .iter()
            .any(|(project, _, _)| *project >= projects.len())
    {
        return Err(Error::CursorExpired);
    }
    // Built first and only then polled a few at a time: for a stream that builds them in a
    // closure, the compiler cannot prove the lookup's future may move between threads, as
    // the server needs. One not yet started holds only its arguments.
    let passes: Vec<_> = running
        .into_iter()
        .chain((next..projects.len()).map(OpenPlace::new))
        .map(|place| {
            let project = &projects[place.project];
            advance(source, project, key, place, deadline)
        })
        .collect();
    // Taken one at a time, so the first failure answers at once and drops the reads not
    // started yet.
    let mut passes = stream::iter(passes).buffered(AT_ONCE);
    let mut stopped = Vec::new();
    let mut reached = None::<usize>;
    while let Some(step) = passes.next().await {
        match step? {
            Step::Done(project, matches) => {
                reached = reached.max(Some(project + 1));
                found.extend(
                    matches
                        .into_iter()
                        .map(|(iid, matched)| (project, iid, matched)),
                );
                trim(&mut [], &mut found);
            }
            Step::Stopped(place) => {
                if !place.untouched() {
                    reached = reached.max(Some(place.project + 1));
                }
                stopped.push(*place);
            }
        }
    }
    if let Some(first) = stopped.first().map(|place| place.project) {
        // A pass that sent nothing goes into the cursor only below one that did.
        let next = reached.unwrap_or(first).max(first);
        let mut running: Vec<_> = stopped
            .into_iter()
            .filter(|place| place.project < next)
            .collect();
        trim(&mut running, &mut found);
        return Ok(Reached::Unfinished(Phase::Open {
            next,
            running,
            found,
        }));
    }
    let read = timeout_at(deadline, current(source, projects, key, &found)).await;
    match read {
        Ok(open) => open.map(Reached::Found),
        Err(_) => Ok(Reached::Unfinished(Phase::Open {
            next: projects.len(),
            running: Vec::new(),
            found,
        })),
    }
}

/// The open merge requests of `found`: as read, or read again as they are now when an earlier
/// call read them.
async fn current(
    HistorySource { listing, .. }: HistorySource<'_>,
    projects: &[ConfiguredProject],
    key: &TicketKey,
    found: &[Kept],
) -> Result<Vec<ReviewSource>, Error> {
    let mut open = Vec::new();
    for (index, project) in projects.iter().enumerate() {
        let mut earlier = Vec::new();
        for (_, iid, matched) in found.iter().filter(|(of, _, _)| *of == index) {
            match &matched.review {
                Some(review) => open.push(review.clone()),
                None => earlier.push(HistoryCandidate {
                    iid: iid.clone(),
                    keys: vec![key.clone()],
                    updated_at_ms: matched.updated,
                }),
            }
        }
        if earlier.is_empty() {
            continue;
        }
        let verified = listing
            .verify_history_candidates(project.clone(), earlier)
            .await?;
        open.extend(
            verified
                .into_iter()
                .filter_map(|matched| matched.review)
                .filter(|review| review.state == MergeRequestState::Open),
        );
    }
    Ok(open)
}

/// The closed and merged merge requests that name `key`, after the stored history of each
/// project is brought up to date. Projects and candidates are read [`AT_ONCE`] at a time. Each
/// candidate confirmed, and each match, goes into `place` as it is read, so a call cut short
/// leaves the next one less to read.
async fn closed_matches(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    projects: &[ConfiguredProject],
    key: &TicketKey,
    place: &mut ClosedPlace,
) -> Result<Vec<ReviewSource>, Error> {
    let passes: Vec<_> = projects
        .iter()
        .map(|project| stored_matches(store, source, project, key))
        .collect();
    let mut passes = stream::iter(passes).buffered(AT_ONCE).enumerate();
    let mut found = Vec::new();
    let mut stored = Vec::new();
    while let Some((index, pass)) = passes.next().await {
        let (caught, candidates) = pass?;
        for review in caught {
            place.note(index, &review);
            found.push((index, review));
        }
        stored.extend(candidates.into_iter().map(|candidate| (index, candidate)));
    }
    // Each candidate is one read at the Git host, so they are confirmed from the newest in
    // every project, after the last one an earlier call confirmed, and no further once the
    // answer has all it lists. Each is checked on its own, so the reads fill the requests
    // whatever projects they are of.
    let order =
        |index: usize, updated: i64, iid: &MergeRequestIid| (Reverse(updated), index, iid.clone());
    let after = place
        .checked
        .as_ref()
        .map(|(updated, index, iid)| order(*index, *updated, iid));
    stored.retain(|(index, candidate)| {
        after
            .as_ref()
            .is_none_or(|after| order(*index, candidate.updated_at_ms, &candidate.iid) > *after)
            && !place
                .found
                .iter()
                .any(|(of, iid, _)| of == index && *iid == candidate.iid)
    });
    stored.sort_by_key(|(index, candidate)| order(*index, candidate.updated_at_ms, &candidate.iid));
    let checks: Vec<_> = stored
        .iter()
        .map(|(index, candidate)| {
            source
                .listing
                .verify_history_candidates(projects[*index].clone(), vec![candidate.clone()])
        })
        .collect();
    let mut checks = stream::iter(checks)
        .buffered(AT_ONCE)
        .zip(stream::iter(&stored));
    while place.found.len() < MAX_CANDIDATES
        && let Some((verified, (index, candidate))) = checks.next().await
    {
        for review in verified?.into_iter().filter_map(|matched| matched.review) {
            place.note(*index, &review);
            found.push((*index, review));
        }
        place.checked = Some((candidate.updated_at_ms, *index, candidate.iid.clone()));
    }
    // The matches an earlier call found are read again, as they are now.
    for (index, project) in projects.iter().enumerate() {
        let earlier: Vec<_> = place
            .found
            .iter()
            .filter(|(of, iid, _)| {
                *of == index
                    && !found
                        .iter()
                        .any(|(at, review)| *at == index && review.identity.iid() == iid)
            })
            .map(|(_, iid, matched)| HistoryCandidate {
                iid: iid.clone(),
                keys: vec![key.clone()],
                updated_at_ms: matched.updated,
            })
            .collect();
        if earlier.is_empty() {
            continue;
        }
        let verified = source
            .listing
            .verify_history_candidates(project.clone(), earlier)
            .await?;
        found.extend(
            verified
                .into_iter()
                .filter_map(|matched| matched.review)
                .map(|review| (index, review)),
        );
    }
    let mut found: Vec<_> = found.into_iter().map(|(_, review)| review).collect();
    // One reopened since the open pass ran is open now, and an open match is the answer.
    if found
        .iter()
        .any(|review| review.state == MergeRequestState::Open)
    {
        found.retain(|review| review.state == MergeRequestState::Open);
    }
    Ok(found)
}

/// The merge requests of `project` that name `key` as the scan bringing its history up to date
/// read them open, and the stored closed ones naming it that the scan did not read open.
async fn stored_matches(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    project: &ConfiguredProject,
    key: &TicketKey,
) -> Result<(Vec<ReviewSource>, Vec<HistoryCandidate>), Error> {
    let texts = source.texts;
    let mut changes = Changes::new(HashSet::from([key.clone()]));
    catch_up(
        store,
        source,
        project,
        None,
        &mut changes,
        HISTORY_PAGES,
        &AtomicBool::new(false),
    )
    .await?;
    let caught = changes.verify(source.listing, project).await?;
    let candidates = store
        .project_history_candidates(project.clone(), vec![key.clone()])
        .await?
        // Cleared since this lookup brought it up to date; asking again rebuilds it.
        .ok_or_else(|| Error::Provider(texts.problem(ProblemKind::Unfinished, None)))?
        .into_iter()
        .filter(|candidate| {
            caught
                .iter()
                .all(|known| *known.identity.iid() != candidate.iid)
        })
        .collect();
    Ok((
        caught
            .into_iter()
            .filter_map(|found| found.review)
            .collect(),
        candidates,
    ))
}
