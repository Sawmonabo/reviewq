//! Resolving the review a command names: a review ID, a registered session key, or a merge
//! request or ticket the current source can find.

use std::cmp::Reverse;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::{ReviewId, SessionKey, TicketKey};
use tokio::time::timeout;

use crate::actor::Actor;
use crate::error::ProblemKind;
use crate::providers::ProviderTexts;
use crate::providers::git_hosting::provider::{HistoryCandidate, ReviewListing, ReviewTarget};
use crate::providers::git_hosting::reviews::{ConfiguredProject, ReviewSource};
use crate::queue::history::{
    HISTORY_PAGES, HistorySource, ProjectHistoryStore, catch_up, open_matches,
};
use crate::settings::git_hosting;
use crate::{Core, Error};

#[cfg(test)]
mod tests;

/// As many matches as an ambiguous answer lists, and as many closed merge requests as one
/// lookup reads at a time to confirm them: a ticket that a hundred closed merge requests name
/// is ambiguous long before the last one is read.
const MAX_CANDIDATES: usize = 20;

/// How long one lookup reads before it answers that it is not done. It is shorter than the
/// 30 seconds a model's `get_review` call gets, so ReviewQ answers in its own words. History
/// saved with more still to read lets asking again go on from there, and the answer says so
/// only when this lookup saved some.
const LOOKUP_TIME: Duration = Duration::from_secs(20);

/// As many reads as a lookup runs at once, of projects or of candidates: as many as Git host
/// requests ReviewQ sends at a time, so the requests are always busy while one read waits on
/// its answer, and more would only wait for them.
const AT_ONCE: usize = 4;

pub enum ResolvedReview {
    Review(ReviewId, Option<SessionKey>),
    Alternatives(Vec<String>),
}

pub enum ReviewResolution {
    Found(ReviewSource),
    Ambiguous(Vec<String>),
}

/// The review `target` names, with the session when `target` is a registered session key, or
/// the merge request addresses to choose from when it names several.
pub async fn resolve(core: &Core, actor: &Actor, target: &str) -> Result<ResolvedReview, Error> {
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
    let resolved =
        resolve_review(core, source.as_ref(), workspace.projects, target.to_owned()).await?;
    if core.settings().connections().await?.revision != active.revision {
        return Err(Error::StaleRevision);
    }
    match resolved {
        ReviewResolution::Ambiguous(urls) => Ok(ResolvedReview::Alternatives(urls)),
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
/// one when none is open.
pub async fn resolve_review(
    core: &Core,
    source: &dyn ReviewListing,
    projects: Vec<ConfiguredProject>,
    target: String,
) -> Result<ReviewResolution, Error> {
    match source.named(&target)? {
        ReviewTarget::Ticket(key) => {
            let host = git_hosting(core)?.descriptor();
            let source = HistorySource {
                listing: source,
                texts: host.texts,
                short_name: host.short_name,
            };
            let web_url = |review: &ReviewSource| review.web_url(core);
            resolve_ticket(core, source, projects, key, &web_url).await
        }
        ReviewTarget::MergeRequest(address) => {
            let review = match core.queue().known_review(address.clone()).await? {
                Some(review) => review,
                None => source.resolve(projects, address).await?,
            };
            Ok(ReviewResolution::Found(review))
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
/// none is open. Several matches come back as their URLs, which `web_url` builds, most
/// recently updated first. `source` holds the Git hosting provider's sentences.
async fn resolve_ticket(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    projects: Vec<ConfiguredProject>,
    key: TicketKey,
    web_url: &(dyn Fn(&ReviewSource) -> Result<String, Error> + Sync),
) -> Result<ReviewResolution, Error> {
    let texts = source.texts;
    let saved = AtomicBool::new(false);
    let lookup = find(store, source, projects, &key, &saved);
    let mut found = match timeout(LOOKUP_TIME, lookup).await {
        Ok(found) => found.map_err(|error| retryable(texts, error))?,
        Err(_) if saved.load(Ordering::Relaxed) => {
            return Err(Error::Provider(
                texts.problem(ProblemKind::Unfinished, None),
            ));
        }
        Err(_) => return Err(Error::Provider(texts.problem(ProblemKind::TooSlow, None))),
    };
    // IIDs order the merge requests of one project only, so the answer orders by last update.
    found.sort_by_key(|review| Reverse(review.updated_at_ms));
    if found.len() == 1 {
        return found
            .pop()
            .map(ReviewResolution::Found)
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
        .map(ReviewResolution::Ambiguous)
}

/// The open merge requests that name `key`, or else the closed and merged ones. The open pass
/// needs no stored history, so an open match answers at once. The Git host's own search reads
/// titles and descriptions only, so the closed ones come from the history the queue refresh
/// stores, brought up to date first: a merge request that names the ticket in its source branch
/// alone is found too. Projects and candidates are read [`AT_ONCE`] at a time and answer in
/// their order. `saved` is set once a project's history is saved with more still to read.
async fn find(
    store: &(impl ProjectHistoryStore + ?Sized),
    source: HistorySource<'_>,
    projects: Vec<ConfiguredProject>,
    key: &TicketKey,
    saved: &AtomicBool,
) -> Result<Vec<ReviewSource>, Error> {
    // Built first and only then polled a few at a time: for a stream that builds them in a
    // closure, the compiler cannot prove the lookup's future may move between threads, as
    // the server needs. One not yet started holds only its arguments.
    let passes: Vec<_> = projects
        .iter()
        .map(|project| open_matches(source, project, vec![key.clone()]))
        .collect();
    // Taken one at a time, so the first failure answers at once and drops the reads not
    // started yet.
    let mut passes = stream::iter(passes).buffered(AT_ONCE);
    let mut open = Vec::new();
    while let Some(pass) = passes.next().await {
        open.extend(pass?.into_iter().map(|found| found.review));
    }
    if !open.is_empty() {
        return Ok(open);
    }
    let passes: Vec<_> = projects
        .iter()
        .map(|project| stored_matches(store, source, project, key, saved))
        .collect();
    let mut passes = stream::iter(passes).buffered(AT_ONCE).enumerate();
    let mut found = Vec::new();
    let mut stored = Vec::new();
    while let Some((index, pass)) = passes.next().await {
        let (caught, candidates) = pass?;
        found.extend(caught);
        stored.extend(candidates.into_iter().map(|candidate| (index, candidate)));
    }
    // Each candidate is one read at the Git host, so they are confirmed a batch at a time from
    // the newest in every project, and no further once the answer has all it lists. Each is
    // checked on its own, so the reads of one batch fill the requests whatever projects they
    // are of.
    stored.sort_by_key(|(_, candidate)| Reverse(candidate.updated_at_ms));
    for batch in stored.chunks(MAX_CANDIDATES) {
        if found.len() >= MAX_CANDIDATES {
            break;
        }
        let checks: Vec<_> = batch
            .iter()
            .map(|(index, candidate)| {
                source
                    .listing
                    .verify_history_candidates(projects[*index].clone(), vec![candidate.clone()])
            })
            .collect();
        let mut checks = stream::iter(checks).buffered(AT_ONCE);
        while let Some(verified) = checks.next().await {
            found.extend(verified?.into_iter().map(|matched| matched.review));
        }
    }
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
    saved: &AtomicBool,
) -> Result<(Vec<ReviewSource>, Vec<HistoryCandidate>), Error> {
    let texts = source.texts;
    let caught = catch_up(
        store,
        source,
        project,
        None,
        slice::from_ref(key),
        HISTORY_PAGES,
        saved,
    )
    .await?;
    let candidates = store
        .project_history_candidates(project.clone(), vec![key.clone()])
        .await?
        // Cleared since this lookup brought it up to date; asking again rebuilds it.
        .ok_or_else(|| Error::Provider(texts.problem(ProblemKind::Unfinished, None)))?
        .into_iter()
        .filter(|candidate| {
            caught
                .iter()
                .all(|known| *known.review.identity.iid() != candidate.iid)
        })
        .collect();
    Ok((
        caught.into_iter().map(|found| found.review).collect(),
        candidates,
    ))
}

/// The Git host's list can move while a lookup reads it, and the stored history can be cleared
/// while a lookup saves to it. Asking again answers, so the lookup reports that it has not
/// finished rather than a conflict with the caller.
fn retryable(texts: &'static ProviderTexts, error: Error) -> Error {
    match error {
        Error::Conflict => Error::Provider(texts.problem(ProblemKind::Unfinished, None)),
        error => error,
    }
}
