//! The two full readings of a merge request a review workflow checks against: its workflow
//! snapshot and its discovery evidence, each with every discussion read whole.

use std::collections::HashSet;
use std::time::Instant;

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::discussions::{ApprovalFacts, discussion_page_at};
use reviewq_core::providers::git_hosting::provider::{
    DiscoveryDiscussion, DiscoveryEvidence, DiscussionNoteTime, ReviewListing, WorkflowDiscussion,
    WorkflowNote, WorkflowSnapshot,
};
use reviewq_protocol::api::changes::DiscussionResolution;
use reviewq_protocol::ids::ReportHash;
use reviewq_protocol::ids::provider::UserId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::approvals::look;
use super::client::{GitLab, gitlab_id, valid_id};
use super::discussions::{
    MAX_DISCUSSION_BYTES, MergeRequestNumbers, UpstreamDiscussion, belongs_to, valid_discussion_id,
    visible,
};

const MAX_WORKFLOW_DISCUSSIONS: usize = 2_000;
const MAX_WORKFLOW_NOTES: usize = 5_000;

/// A user GitLab names inside a note. Its fields are part of the stored fingerprints.
#[derive(Deserialize, Serialize)]
pub(super) struct ConnectedUser {
    pub(super) id: u64,
}

impl GitLab {
    pub(super) async fn read_discovery_evidence(
        &self,
        identity: MrIdentity,
    ) -> Result<DiscoveryEvidence, Error> {
        let before = ReviewListing::review(self, identity.clone())
            .await?
            .ok_or(Error::Unavailable)?;
        let authenticated_actor = self.approval_account().await?;
        let (facts, discussions) = tokio::join!(
            self.read_approval_facts(&identity),
            self.workflow_discussions(&identity)
        );
        let approved_reviewers = match facts? {
            Some(facts) => Some(approver_ids(facts).await?),
            None => None,
        };
        let (discussions, discussion_fingerprint) = match discussions {
            Ok((discussions, fingerprint)) => (
                Some(
                    discussions
                        .into_iter()
                        .map(|thread| DiscoveryDiscussion {
                            resolution: thread.resolution,
                            notes: thread.notes.iter().map(DiscussionNoteTime::from).collect(),
                        })
                        .collect(),
                ),
                Some(fingerprint),
            ),
            Err(Error::StaleRevision) => return Err(Error::StaleRevision),
            Err(_) => (None, None),
        };
        let review = ReviewListing::review(self, identity)
            .await?
            .ok_or(Error::Unavailable)?;
        if before != review {
            return Err(Error::StaleRevision);
        }
        Ok(DiscoveryEvidence {
            review,
            authenticated_actor,
            approved_reviewers,
            discussions,
            discussion_fingerprint,
            observed_at_ms: jiff::Timestamp::now().as_millisecond(),
        })
    }

    pub(super) async fn read_workflow_snapshot(
        &self,
        identity: MrIdentity,
    ) -> Result<WorkflowSnapshot, Error> {
        let before = ReviewListing::review(self, identity.clone())
            .await?
            .ok_or(Error::Unavailable)?;
        let user = self.approval_account().await?;
        let (discussions, discussion_fingerprint) = self.workflow_discussions(&identity).await?;
        let approved_reviewers = match self.read_approval_facts(&identity).await? {
            Some(facts) => Some(approver_ids(facts).await?),
            None => None,
        };
        let after = ReviewListing::review(self, identity.clone())
            .await?
            .ok_or(Error::Unavailable)?;
        if before != after || after.identity != identity {
            return Err(Error::StaleRevision);
        }
        let personal_approval = approved_reviewers
            .as_ref()
            .map(|actors| actors.contains(&user));
        Ok(WorkflowSnapshot {
            review: after,
            authenticated_actor: user,
            personal_approval,
            approved_reviewers,
            observed_at_ms: jiff::Timestamp::now().as_millisecond(),
            discussions,
            discussion_fingerprint,
        })
    }

    /// Every discussion of the merge request, and their fingerprint. A changed page of the
    /// discussion observation `connect` was given is dropped here.
    async fn workflow_discussions(
        &self,
        identity: &MrIdentity,
    ) -> Result<(Vec<WorkflowDiscussion>, [u8; 32]), Error> {
        let started = Instant::now();
        let mut discussions = Vec::new();
        let mut fingerprints = Vec::new();
        let mut discussion_ids = HashSet::new();
        let mut note_ids = HashSet::new();
        let numbers = MergeRequestNumbers::of(identity);
        let (mut page, mut limit) = (1, 40);
        loop {
            let result = self
                .read_diff_rows::<UpstreamDiscussion>(
                    identity,
                    "discussions",
                    page,
                    limit,
                    MAX_DISCUSSION_BYTES,
                )
                .await;
            let (rows, next_page) = match result {
                Err(Error::PayloadTooLarge) if limit > 1 => {
                    (page, limit) = discussion_page_at((page - 1) * u32::from(limit), limit - 1);
                    continue;
                }
                result => result?,
            };
            for discussion in rows {
                if !valid_discussion_id(&discussion.id)
                    || !discussion_ids.insert(discussion.id.clone())
                {
                    return Err(Error::Unavailable);
                }
                if discussion_ids.len() > MAX_WORKFLOW_DISCUSSIONS {
                    return Err(Error::PayloadTooLarge);
                }
                fingerprints.push(discussion.fingerprint()?);
                let root_note_id = discussion
                    .notes
                    .first()
                    .filter(|note| visible(note))
                    .map(|note| gitlab_id(note.id))
                    .transpose()?;
                let shown = || discussion.notes.iter().filter(|note| visible(note));
                let resolution = DiscussionResolution::from_notes(
                    shown().map(|note| (note.resolvable, note.resolved)),
                );
                let resolved_by = resolution.resolved().and_then(|resolved| {
                    let mut actors = shown()
                        .filter(|note| {
                            note.resolvable == Some(true) && note.resolved == Some(resolved)
                        })
                        .map(|note| {
                            note.resolved_by
                                .as_ref()
                                .map(|user| user.id)
                                .filter(|id| valid_id(*id))
                        });
                    let actor = actors.next().flatten()?;
                    actors
                        .all(|observed| observed == Some(actor))
                        .then_some(actor)
                });
                let resolved_by = resolved_by.map(gitlab_id).transpose()?;
                let mut notes = Vec::new();
                for note in discussion.notes {
                    if !visible(&note) {
                        continue;
                    }
                    let actor = note
                        .author
                        .id
                        .filter(|id| valid_id(*id))
                        .ok_or(Error::Unavailable)?;
                    let created = note
                        .created_at
                        .parse::<jiff::Timestamp>()
                        .map_err(|_| Error::Unavailable)?;
                    if !valid_id(note.id)
                        || !belongs_to(&note, numbers)
                        || !note_ids.insert(note.id)
                    {
                        return Err(Error::Unavailable);
                    }
                    if note_ids.len() > MAX_WORKFLOW_NOTES {
                        return Err(Error::PayloadTooLarge);
                    }
                    let positioned_head = note
                        .position
                        .map(|position| position.refs.head_sha.parse())
                        .transpose()
                        .map_err(|_| Error::Unavailable)?;
                    notes.push(WorkflowNote {
                        id: gitlab_id(note.id)?,
                        author: gitlab_id(actor)?,
                        body_hash: ReportHash::from_sha256(
                            Sha256::digest(note.body.as_bytes()).into(),
                        ),
                        positioned_head,
                        created_at_ms: created.as_millisecond(),
                    });
                }
                if !notes.is_empty() {
                    discussions.push(WorkflowDiscussion {
                        id: discussion.id,
                        root_note_id,
                        resolved_by,
                        resolution,
                        notes,
                    });
                }
            }
            let Some(next) = next_page else { break };
            let offset = (next - 1) * u32::from(limit);
            if offset as usize >= MAX_WORKFLOW_DISCUSSIONS {
                return Err(Error::PayloadTooLarge);
            }
            (page, limit) = discussion_page_at(offset, 40);
        }
        self.discussions
            .invalidate_if_changed(identity, started, &fingerprints)?;
        let mut fingerprint = Sha256::new();
        for row in fingerprints {
            if let Some(hash) = row {
                fingerprint.update([1]);
                fingerprint.update(hash);
            } else {
                fingerprint.update([0]);
            }
        }
        Ok((discussions, fingerprint.finalize().into()))
    }
}

/// The IDs of the kept approvers.
async fn approver_ids(facts: ApprovalFacts) -> Result<Vec<UserId>, Error> {
    let (_, ids) = look(facts, |approvers| {
        approvers
            .rows()
            .map(|row| row.map(|person| person.id))
            .collect()
    })
    .await?;
    Ok(ids)
}
