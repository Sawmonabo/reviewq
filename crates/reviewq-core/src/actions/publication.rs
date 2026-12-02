use std::collections::HashSet;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{GitSha, ReportHash, SessionKey};

use super::{Action, Approval, Evidence, Intent};
use crate::Error;
use crate::events::Snapshot;
use crate::git_hosting::MrIdentity;
use crate::hosts::identity::LeadTarget;
use crate::sources::{ReviewSourceReader, WorkflowDiscussion, WorkflowNote, WorkflowSnapshot};
use crate::workflow::{NativeCall, NativeWorkflowProof};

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

pub trait ActionCommandStore: Send + Sync {
    /// Returns the lead of the run whose registered lead is `session`, or `NotFound`.
    fn run_lead(&self, session: SessionKey) -> BoxFuture<'_, Result<LeadTarget, Error>>;

    fn action_source(
        &self,
        lead: LeadTarget,
    ) -> BoxFuture<'_, Result<(MrIdentity, Revision), Error>>;

    fn declared_action(
        &self,
        call: NativeCall,
        digest: ReportHash,
    ) -> BoxFuture<'_, Result<Option<Snapshot<Action>>, Error>>;

    fn declare_action(
        &self,
        call: NativeCall,
        input: ActionDeclaration,
        digest: ReportHash,
        observation: WorkflowSnapshot,
        settings: Revision,
    ) -> BoxFuture<'_, Result<Snapshot<Action>, Error>>;

    fn current_action_work(
        &self,
        lead: LeadTarget,
    ) -> BoxFuture<'_, Result<Option<ActionWork>, Error>>;

    fn record_action_evidence(
        &self,
        work: ActionWork,
        evidence: PublicationEvidence,
        superseded_request: bool,
    ) -> BoxFuture<'_, Result<Snapshot<Action>, Error>>;
}

pub async fn declare_publication(
    store: &(impl ActionCommandStore + ?Sized),
    proof: &dyn NativeWorkflowProof,
    source: &dyn ReviewSourceReader,
    call: NativeCall,
    input: ActionDeclaration,
    digest: ReportHash,
) -> Result<Snapshot<Action>, Error> {
    input.validate()?;
    let request_entry = call.request_entry_id.as_ref().ok_or(Error::Conflict)?;
    if request_entry.as_str().is_empty() {
        return Err(Error::Forbidden);
    }
    if let Some(previous) = store.declared_action(call.clone(), digest.clone()).await? {
        return Ok(previous);
    }
    let (identity, settings) = store.action_source(call.lead.clone()).await?;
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
    store
        .declare_action(call, input, digest, observed, settings)
        .await
}

pub async fn reconcile_publication(
    store: &(impl ActionCommandStore + ?Sized),
    proof: &dyn NativeWorkflowProof,
    source: &dyn ReviewSourceReader,
    call: NativeCall,
) -> Result<Option<Snapshot<Action>>, Error> {
    let Some(work) = store.current_action_work(call.lead.clone()).await? else {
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
    store
        .record_action_evidence(work, evidence, changed_request)
        .await
        .map(Some)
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

pub fn confirms_prior_target(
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
