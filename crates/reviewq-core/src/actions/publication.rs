use std::collections::HashSet;

use reviewq_protocol::api::actions::Intent;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::{GitSha, ReportHash};

use super::Action;
use crate::events::Snapshot;
use crate::providers::agents::provider::ActiveCall;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::sessions::readiness::NativeWorkflowProof;
use crate::{Core, Error};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommentTarget {
    pub hash: ReportHash,
    pub discussion: Option<String>,
}

#[derive(Clone)]
pub struct ActionDeclaration {
    pub intent: Intent,
    pub reviewed_sha: GitSha,
    pub targets: Vec<CommentTarget>,
}

impl ActionDeclaration {
    pub fn validate(&self) -> Result<(), Error> {
        let requires_comments = matches!(self.intent, Intent::Comments | Intent::Both);
        if requires_comments == self.targets.is_empty() || self.targets.len() > 50 {
            return Err(Error::InvalidRequest);
        }
        let mut distinct = HashSet::new();
        for target in &self.targets {
            if target.discussion.as_ref().is_some_and(|id| {
                id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
            }) || !distinct.insert((&target.hash, target.discussion.as_deref()))
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(())
    }
}

pub async fn declare_publication(
    core: &Core,
    proof: &dyn NativeWorkflowProof,
    source: &dyn ReviewListing,
    call: ActiveCall,
    input: ActionDeclaration,
    digest: ReportHash,
) -> Result<Snapshot<Action>, Error> {
    input.validate()?;
    let request_entry = call.request_entry_id.as_ref().ok_or(Error::Conflict)?;
    if request_entry.as_str().is_empty() {
        return Err(Error::Forbidden);
    }
    let actions = core.actions();
    if let Some(previous) = actions
        .declared_action(call.clone(), digest.clone())
        .await?
    {
        return Ok(previous);
    }
    let (identity, settings) = actions.action_source(call.lead.clone()).await?;
    let observed = source.workflow_snapshot(identity.clone()).await?;
    if observed.review.identity != identity || observed.review.head_sha != input.reviewed_sha {
        return Err(Error::StaleRevision);
    }
    if observed.review.state != MergeRequestState::Open {
        return Err(Error::Conflict);
    }
    for target in &input.targets {
        if let Some(discussion) = &target.discussion
            && !observed.discussions.iter().any(|row| row.id == *discussion)
        {
            return Err(Error::NotFound);
        }
    }
    let current = proof
        .verify_active_call(
            call.lead.clone(),
            Some(call.turn_id.clone()),
            call.call_id.clone(),
        )
        .await?;
    if current != call {
        return Err(Error::Conflict);
    }
    actions
        .declare_action(call, input, digest, observed, settings)
        .await
}
