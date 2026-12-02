//! Resolving the review a command names: a review ID, a registered session key, or a merge
//! request or ticket the current source can find.

use reviewq_protocol::ids::{ReviewId, SessionKey};

use crate::Error;
use crate::actor::Actor;
use crate::queue::ReviewLookup;
use crate::settings::RuntimeSources;
use crate::sources::{ProjectHistoryStore, ReviewResolution, resolve_review};
use crate::workspace::WorkspaceStore;

pub enum ResolvedReview {
    Review(ReviewId, Option<SessionKey>),
    Alternatives(Vec<String>),
}

/// The review `target` names, with the session when `target` is a registered session key, or
/// the merge request addresses to choose from when it names several.
pub async fn resolve(
    store: &(impl ReviewLookup + ProjectHistoryStore + WorkspaceStore + ?Sized),
    sources: &RuntimeSources,
    actor: &Actor,
    target: &str,
) -> Result<ResolvedReview, Error> {
    if let Ok(id) = target.parse::<ReviewId>() {
        match store
            .resolve_selection(actor.clone(), id.clone(), None)
            .await
        {
            Ok(_) => return Ok(ResolvedReview::Review(id, None)),
            Err(Error::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if let Ok(key) = target.parse::<SessionKey>()
        && let Some(binding) = store.registered_session(actor.clone(), key).await?
    {
        return Ok(ResolvedReview::Review(
            binding.review_id().clone(),
            Some(binding.session_key().clone()),
        ));
    }
    let active = sources.current().await?;
    let source = active.reader.ok_or(Error::NotFound)?.reviews;
    let workspace = store.workspace_context(actor.clone()).await?.value;
    if active.revision != workspace.revision {
        return Err(Error::StaleRevision);
    }
    let resolved = resolve_review(
        store,
        source.as_ref(),
        workspace.projects,
        target.to_owned(),
    )
    .await?;
    if sources.current().await?.revision != active.revision {
        return Err(Error::StaleRevision);
    }
    match resolved {
        ReviewResolution::Ambiguous(urls) => Ok(ResolvedReview::Alternatives(urls)),
        ReviewResolution::Found(found) => store
            .review_by_mr(actor.clone(), found.identity)
            .await
            .map(|id| ResolvedReview::Review(id, None)),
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
