//! Comparing the merge request with the declared targets: which comments the reviewer's account
//! posted, and whether the requested approval is there.

use std::collections::HashSet;

use reviewq_protocol::api::actions::{
    Approval, Evidence, Intent, PublicationAction, ReconcileCommand,
};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::numbers::Revision;

use super::declaration::active_call;
use super::{Action, Actions, CommentTarget, project};
use crate::events::Snapshot;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::{WorkflowDiscussion, WorkflowNote, WorkflowSnapshot};
use crate::sessions::identity::LeadTarget;
use crate::sessions::readiness::NativeWorkflowProof;
use crate::{Error, settings};

pub struct ActionWork {
    pub target: LeadTarget,
    pub identity: MrIdentity,
    pub action: Action,
    pub authenticated_actor: u64,
    pub settings: Revision,
    pub declared_at_ms: i64,
}

pub struct TargetObservation {
    pub state: Evidence,
    pub note_id: Option<String>,
}

pub struct PublicationEvidence {
    pub actor: u64,
    pub auth_head: GitSha,
    pub checked_at_ms: i64,
    pub approval: Approval,
    pub open: bool,
    pub targets: Vec<TargetObservation>,
}

impl Actions<'_> {
    /// Checks the lead's current action against the merge request after its agent published,
    /// in the same active call, after the Git hosting connection, the lead, `request_proof` for
    /// the lead and the active call. `None` when the run has no action to check.
    pub async fn reconcile(
        &self,
        connections: &settings::State,
        proof: &dyn NativeWorkflowProof,
        request_proof: impl AsyncFnOnce(&LeadTarget) -> Result<(), Error>,
        command: ReconcileCommand,
    ) -> Result<Option<Snapshot<PublicationAction>>, Error> {
        let source = connections.reader().await?;
        let lead = self.run_lead(command.session_key).await?;
        request_proof(&lead).await?;
        let call = active_call(proof, lead, None, command.call_id.as_str(), None).await?;
        let Some(work) = self.current_action_work(call.lead.clone()).await? else {
            return Ok(None);
        };
        let snapshot = source.workflow_snapshot(work.identity.clone()).await?;
        if snapshot.review.identity != work.identity
            || snapshot.authenticated_actor != work.authenticated_actor
        {
            return Err(Error::Conflict);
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
        let changed_request = call
            .request_entry_id
            .as_ref()
            .is_some_and(|entry| Some(entry) != work.action.request_entry.as_ref());
        let evidence = publication_observation(&work, snapshot);
        let stored = self
            .record_action_evidence(work, evidence, changed_request)
            .await?;
        Ok(Some(Snapshot {
            value: project(stored.value)?,
            cursor: stored.cursor,
        }))
    }
}

pub(super) fn publication_observation(
    work: &ActionWork,
    snapshot: WorkflowSnapshot,
) -> PublicationEvidence {
    let approved = if !matches!(work.action.intent, Intent::Approval | Intent::Both) {
        Approval::NotRequested
    } else {
        match snapshot.personal_approval {
            Some(true) => Approval::Confirmed,
            Some(false) => Approval::Absent,
            None => Approval::Unknown,
        }
    };
    let mut used: HashSet<String> = work
        .action
        .targets
        .iter()
        .filter_map(|target| target.note_id.clone())
        .collect();
    let mut targets = Vec::with_capacity(work.action.targets.len());
    let mut all_notes: Vec<_> = snapshot
        .discussions
        .iter()
        .flat_map(|thread| thread.notes.iter().map(move |note| (thread, note)))
        .collect();
    all_notes.sort_unstable_by_key(|(_, note)| note.id);
    for target in &work.action.targets {
        if target.evidence == Evidence::Confirmed {
            targets.push(TargetObservation {
                state: Evidence::Confirmed,
                note_id: target.note_id.clone(),
            });
            continue;
        }
        let mut matches = all_notes.iter().filter_map(|(discussion, note)| {
            let scope = note_scope(discussion, note, target.discussion_id.as_deref());
            let head = match &note.positioned_head {
                Some(sha) => work.action.reviewed_sha.as_ref() == Some(sha),
                None => note.created_at_ms >= work.declared_at_ms,
            };
            (scope
                && head
                && note.author == snapshot.authenticated_actor
                && note.body_hash == target.body_sha256
                && !used.contains(&note.id.to_string()))
            .then_some(note.id)
        });
        let value = match (matches.next(), matches.next()) {
            (Some(note), None) => {
                let note = note.to_string();
                used.insert(note.clone());
                TargetObservation {
                    state: Evidence::Confirmed,
                    note_id: Some(note),
                }
            }
            (None, _) => TargetObservation {
                state: Evidence::Absent,
                note_id: None,
            },
            _ => TargetObservation {
                state: Evidence::Unknown,
                note_id: None,
            },
        };
        targets.push(value);
    }
    PublicationEvidence {
        actor: snapshot.authenticated_actor,
        auth_head: snapshot.review.head_sha,
        approval: approved,
        checked_at_ms: snapshot.observed_at_ms,
        open: snapshot.review.state == MergeRequestState::Open,
        targets,
    }
}

pub(crate) fn confirms_prior_target(
    snapshot: &WorkflowSnapshot,
    target: &CommentTarget,
    prior_note: u64,
    reviewed: &GitSha,
) -> bool {
    snapshot.discussions.iter().any(|discussion| {
        discussion.notes.iter().any(|note| {
            note.id == prior_note
                && note.author == snapshot.authenticated_actor
                && note.body_hash == target.hash
                && note
                    .positioned_head
                    .as_ref()
                    .is_none_or(|sha| sha == reviewed)
                && note_scope(discussion, note, target.discussion.as_deref())
        })
    })
}

pub(crate) fn proves_target_absence(
    snapshot: &WorkflowSnapshot,
    target: &CommentTarget,
    head: &GitSha,
) -> bool {
    let relevant =
        |thread: &WorkflowDiscussion| target.discussion.as_ref().is_none_or(|id| &thread.id == id);
    if target
        .discussion
        .as_ref()
        .is_some_and(|id| !snapshot.discussions.iter().any(|row| &row.id == id))
    {
        return false;
    }
    snapshot
        .discussions
        .iter()
        .filter(|thread| relevant(thread))
        .all(|thread| {
            // An incomplete root cannot rule out a top-level or explicitly scoped match.
            thread.root_note_id.is_some()
                && !thread.notes.iter().any(|note| {
                    note.author == snapshot.authenticated_actor
                        && note.body_hash == target.hash
                        && note
                            .positioned_head
                            .as_ref()
                            .is_none_or(|actual| actual == head)
                        && note_scope(thread, note, target.discussion.as_deref())
                })
        })
}

fn note_scope(
    discussion: &WorkflowDiscussion,
    note: &WorkflowNote,
    requested: Option<&str>,
) -> bool {
    match (requested, discussion.root_note_id) {
        (Some(id), Some(root)) => discussion.id == id && note.id != root,
        (None, Some(root)) => note.id == root,
        (_, None) => false,
    }
}
