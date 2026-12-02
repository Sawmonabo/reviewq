use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::Revision;

use super::{LeadStore, RegisterLead};
use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::hosts::identity::LeadTarget;
use crate::providers::agents::provider::SessionProof;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue::ReviewLookup;
use crate::workspace::WorkspaceStore;

/// The stored review `actor` may register a lead on, in a configured project, with the
/// settings revision it was read under.
pub async fn authorize_registration(
    store: &(impl ReviewLookup + WorkspaceStore + ?Sized),
    actor: Actor,
    review: ReviewId,
) -> Result<(Revision, ReviewSource), Error> {
    let (revision, source) = store.authorized_source(actor.clone(), review).await?.value;
    let mr = &source.identity;
    let workspace = store.workspace_context(actor).await?.value;
    if revision != workspace.revision {
        return Err(Error::StaleRevision);
    }
    if !workspace
        .projects
        .iter()
        .any(|project| project.origin == *mr.origin() && project.project_id == mr.project_id())
    {
        return Err(Error::NotFound);
    }
    Ok((revision, source))
}

/// One binding operation for operator selection and host-issued terminal links.
pub async fn register_proven(
    store: &(impl LeadStore + ?Sized),
    proof: SessionProof,
    review: ReviewSource,
    expected_settings: Revision,
) -> Result<Snapshot<LeadTarget>, Error> {
    let identity = proof.binding.identity();
    let session_key = identity
        .provider()
        .session_key(identity.native_id())
        .map_err(|_| Error::InvalidRequest)?;
    store
        .register_lead(
            Actor::agent_session(identity.clone()),
            RegisterLead {
                expected_settings,
                review,
                provider: identity.provider(),
                profile: identity.profile().clone(),
                native_id: identity.native_id().clone(),
                session_key,
                cwd: proof.binding.cwd().clone(),
                native_source: proof.source,
                activity: proof.activity,
                metadata: proof.metadata,
            },
        )
        .await
}
