//! Linking a proven agent session as its run's lead: to the review its target names, once the
//! lookup of that target has finished.

use reviewq_protocol::api::queue::UnfinishedLookup;
use reviewq_protocol::ids::PageCursor;
use reviewq_protocol::ids::numbers::Revision;

use super::{RegisterLead, lead_terms};
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::SessionProof;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue::resolve::{ReviewResolution, resolve_review};
use crate::{Core, Error};

/// What a link of a proven session came to: the lead it registered, or a lookup of its target
/// that has not finished.
pub enum ProvenLink {
    Linked(Snapshot<LeadTarget>),
    Unfinished(UnfinishedLookup),
}

/// Links any agent's session using its independently verified identity, to the review the
/// app already holds for `target` when it holds exactly one, otherwise to what the source
/// resolves. A target that names several reviews is `Error::Ambiguous` with their addresses. A
/// ticket whose lookup has not finished links nothing yet and answers the cursor the same link
/// goes on from, which `cursor` passes back.
pub async fn link_proven(
    core: &Core,
    source: &dyn ReviewListing,
    proof: SessionProof,
    target: String,
    cursor: Option<PageCursor>,
) -> Result<ProvenLink, Error> {
    let workspace = core
        .settings()
        .workspace(Actor::local_operator())
        .await?
        .value;
    let resolved = resolve_review(
        core,
        source,
        workspace.projects,
        workspace.revision,
        target,
        cursor,
    )
    .await?;
    let review = match resolved {
        ReviewResolution::Found(review) => review,
        ReviewResolution::Ambiguous(urls) => return Err(Error::Ambiguous(urls)),
        ReviewResolution::Unfinished(unfinished) => return Ok(ProvenLink::Unfinished(unfinished)),
    };
    register_proven(core, proof, review, workspace.revision)
        .await
        .map(ProvenLink::Linked)
}

/// One binding operation for operator selection and host-issued terminal links.
pub(super) async fn register_proven(
    core: &Core,
    proof: SessionProof,
    review: ReviewSource,
    expected_settings: Revision,
) -> Result<Snapshot<LeadTarget>, Error> {
    let identity = proof.binding.identity();
    let (descriptor, facts) = lead_terms(core, identity.provider())?;
    let session_key = descriptor
        .session_key(identity.agent_session_id())
        .map_err(|_| Error::InvalidRequest)?;
    core.sessions()
        .register_lead(
            Actor::agent_session(identity.clone()),
            RegisterLead {
                expected_settings,
                review,
                provider: identity.provider().clone(),
                agent_home: identity.agent_home().clone(),
                agent_session_id: identity.agent_session_id().clone(),
                session_key,
                cwd: proof.binding.cwd().clone(),
                source_path: proof.source,
                activity: proof.activity,
                metadata: proof.metadata,
                metadata_told: descriptor.capabilities.metadata,
                facts,
            },
        )
        .await
}
