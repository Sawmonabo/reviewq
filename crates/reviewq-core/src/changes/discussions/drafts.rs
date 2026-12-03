//! The account's draft notes on a merge request and one thread or draft read again by its
//! address, each kept in or checked against the review's discussion observation.

use std::sync::Arc;

use reviewq_protocol::tools::deadlines::LONG;

use super::super::State;
use super::{DiscussionScope, lost_observation, observations};
use crate::Error;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::discussions::{DiscussionDrafts, DiscussionTarget, NoteAddress};

impl State {
    /// The account's draft notes, kept in the review's observation; a kept list is checked
    /// again by one witness draft, or by the fingerprint of an empty list.
    pub(in crate::changes) async fn read_discussion_drafts(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
    ) -> Result<DiscussionDrafts, Error> {
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id.clone();
        if mr_id.is_none() {
            return Err(Error::Unavailable);
        }
        let (_place, observation) = self
            .discussions
            .observe(
                &source,
                mr_id.as_ref(),
                &scope,
                tokio::time::Instant::now() + LONG,
            )
            .await?;
        if let Some(cached) = observation.drafts.get() {
            if let Some(witness) = cached.items.first() {
                if self
                    .reads
                    .discussion_draft(
                        source.clone(),
                        revision,
                        witness.id.clone(),
                        witness.account.clone(),
                        witness.author.clone(),
                    )
                    .await
                    .map_err(lost_observation)?
                    != *witness
                {
                    return Err(Error::CursorExpired);
                }
            } else if self
                .reads
                .discussion_drafts_fingerprint(source.clone())
                .await
                .map_err(lost_observation)?
                != cached.fingerprint
            {
                return Err(Error::CursorExpired);
            }
            self.discussions.check(&source, &scope, &observation)?;
            return Ok(DiscussionDrafts {
                observation: observation.id.clone(),
                items: cached.items.clone(),
                limited: cached.limited,
            });
        }
        let drafts = observation
            .drafts
            .get_or_try_init(|| async {
                let rows = self
                    .reads
                    .discussion_drafts(source.clone(), revision)
                    .await?;
                self.confirm_discussion_context(&source, &current.id, mr_id.as_ref())
                    .await?;
                let weight = rows.items.iter().map(observations::draft_bytes).sum();
                Ok::<_, Error>(observations::Drafts {
                    items: Arc::from(rows.items),
                    weight,
                    limited: rows.limited,
                    fingerprint: rows.fingerprint,
                })
            })
            .await?;
        self.discussions.check(&source, &scope, &observation)?;
        observation.trim()?;
        Ok(DiscussionDrafts {
            observation: observation.id.clone(),
            items: drafts.items.clone(),
            limited: drafts.limited,
        })
    }

    /// The published thread or draft note at `address`, checked against the observation.
    pub(in crate::changes) async fn read_discussion_target(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
        address: NoteAddress,
    ) -> Result<DiscussionTarget, Error> {
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id.clone();
        let (_place, observation) = self
            .discussions
            .observe(
                &source,
                mr_id.as_ref(),
                &scope,
                tokio::time::Instant::now() + LONG,
            )
            .await?;
        let result = self
            .reads
            .discussion_target(source.clone(), revision, address)
            .await?;
        self.confirm_discussion_context(&source, &current.id, mr_id.as_ref())
            .await?;
        self.discussions.check(&source, &scope, &observation)?;
        Ok(result)
    }
}
