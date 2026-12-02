//! The changes routes' discussion pages, drafts and targets, each kept in core's discussion
//! observation and checked against the revision it was read for.

use std::sync::Arc;
use std::time::Instant;

use reviewq_core::Error;
use reviewq_core::changes::discussions::observations;
use reviewq_core::changes::{
    DiscussionPage, DiscussionPageRequest, DiscussionScope, PatchRevision,
};
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::DiffRevision;
use reviewq_core::providers::git_hosting::discussions::{
    DiscussionDrafts, DiscussionRows, DiscussionTarget, NoteAddress,
};
use reviewq_protocol::tools::deadlines::LONG;

use super::super::client::valid_id;
use super::super::discussions::drafts::lost_observation;
use super::{GitLab, revision_from_refs};

impl GitLab {
    pub(super) async fn discussion_page(
        &self,
        source: MrIdentity,
        request: DiscussionPageRequest,
    ) -> Result<DiscussionPage, Error> {
        let DiscussionPageRequest {
            scope,
            page,
            limit,
            allow_partial,
        } = request;
        if page == 0 || page > 1000 || !(1..=50).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id;
        // One deadline for both waits for a place, so together they wait at most `LONG`.
        // It starts after the GitLab call above, and nothing between the two waits awaits
        // GitLab, so it bounds only waiting.
        let deadline = tokio::time::Instant::now() + LONG;
        let (_place, observation) = self
            .discussions
            .observe(&source, mr_id, &scope, deadline)
            .await?;
        let (_page_place, slot) = observation.page(page, limit, deadline).await?;
        let cached = slot
            .get_or_try_init(|| async {
                let started = Instant::now();
                let raw = self.discussion_rows(&source, &revision, page, limit).await;
                let DiscussionRows { rows, next } = match raw {
                    Err(Error::PayloadTooLarge) => return Ok(None),
                    result => result?,
                };
                let mut items = Vec::with_capacity(rows.len());
                let mut fingerprint = Vec::with_capacity(rows.len());
                for row in rows {
                    fingerprint.push(row.fingerprint);
                    if let Some(item) = row.discussion {
                        items.push(item);
                    }
                }
                self.confirm_discussion_context(&source, &current.id, mr_id)
                    .await?;
                let weight = items
                    .iter()
                    .map(observations::discussion_bytes)
                    .sum::<usize>()
                    + fingerprint.capacity() * size_of::<Option<[u8; 32]>>();
                let limited = items.iter().any(|thread| thread.limited);
                items.retain(|thread| !thread.notes.is_empty());
                Ok::<_, Error>(Some(observations::Page {
                    items: Arc::from(items),
                    next,
                    weight,
                    limited,
                    fingerprint,
                    started,
                }))
            })
            .await?;
        self.discussions.check(&source, &scope, &observation)?;
        observation.trim()?;
        if cached.as_ref().map_or(!allow_partial || limit > 1, |page| {
            !allow_partial && page.limited
        }) {
            return Err(Error::PayloadTooLarge);
        }
        Ok(DiscussionPage {
            revision: current,
            observation: observation.id.clone(),
            items: cached
                .as_ref()
                .map_or_else(|| Arc::from([]), |page| page.items.clone()),
            next_page: cached
                .as_ref()
                .map_or_else(|| (page < 1000).then_some(page + 1), |page| page.next),
            limited: cached.as_ref().is_none_or(|page| page.limited),
        })
    }

    pub(super) async fn read_discussion_drafts(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
    ) -> Result<DiscussionDrafts, Error> {
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id;
        if !mr_id.is_some_and(valid_id) {
            return Err(Error::Unavailable);
        }
        let (_place, observation) = self
            .discussions
            .observe(&source, mr_id, &scope, tokio::time::Instant::now() + LONG)
            .await?;
        if let Some(cached) = observation.drafts.get() {
            if let Some(witness) = cached.items.first() {
                if self
                    .draft_row(
                        &source,
                        &revision,
                        witness.id,
                        witness.account,
                        &witness.author,
                    )
                    .await
                    .map_err(lost_observation)?
                    != *witness
                {
                    return Err(Error::CursorExpired);
                }
            } else if self
                .drafts_fingerprint(&source)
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
                let rows = self.draft_rows(&source, &revision).await?;
                self.confirm_discussion_context(&source, &current.id, mr_id)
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

    pub(super) async fn read_discussion_target(
        &self,
        source: MrIdentity,
        scope: DiscussionScope,
        address: NoteAddress,
    ) -> Result<DiscussionTarget, Error> {
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id;
        let (_place, observation) = self
            .discussions
            .observe(&source, mr_id, &scope, tokio::time::Instant::now() + LONG)
            .await?;
        let result = self.read_target(&source, &revision, address).await?;
        self.confirm_discussion_context(&source, &current.id, mr_id)
            .await?;
        self.discussions.check(&source, &scope, &observation)?;
        Ok(result)
    }

    /// The revision `revision` names, read from the merge request row now, and the row's facts.
    async fn discussion_context(
        &self,
        source: &MrIdentity,
        revision: &str,
    ) -> Result<(PatchRevision, DiffRevision), Error> {
        let facts = self.diff_revision(source).await?;
        let current = revision_from_refs(source, &facts.refs, Some(revision))?;
        Ok((current, facts))
    }

    async fn confirm_discussion_context(
        &self,
        source: &MrIdentity,
        revision: &str,
        expected_id: Option<u64>,
    ) -> Result<(), Error> {
        let (_, facts) = self.discussion_context(source, revision).await?;
        if facts.upstream_id != expected_id {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }
}
