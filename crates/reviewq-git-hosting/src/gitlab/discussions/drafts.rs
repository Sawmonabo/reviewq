//! The authenticated account's draft notes on a merge request, and one published thread or draft
//! read again by its address.

use std::collections::HashSet;

use reviewq_core::Error;
use reviewq_core::changes::discussions::lost_observation;
use reviewq_core::providers::connections::Identity;
use reviewq_core::providers::git_hosting::MrIdentity;
use reviewq_core::providers::git_hosting::diffs::DiffRevision;
use reviewq_core::providers::git_hosting::discussions::{
    DiscussionDraft, DiscussionTarget, DraftRows, NoteAddress,
};
use reviewq_protocol::ids::provider::{NoteId, UserId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::client::{GitLab, gitlab_id, number};
use super::{
    MAX_DISCUSSION_BYTES, MergeRequestNumbers, Position, UpstreamDiscussion, content_fingerprint,
    outdated, project, valid_discussion_id,
};

const MAX_DRAFTS: usize = 250;

/// One draft note as GitLab sends it. Its fields and their order are part of the stored
/// fingerprints.
#[derive(Deserialize, Serialize)]
struct Draft {
    id: u64,
    author_id: u64,
    merge_request_id: u64,
    discussion_id: Option<String>,
    note: String,
    position: Option<Value>,
}

impl GitLab {
    /// Every draft note of the account on the merge request, read against `revision`.
    pub(in crate::gitlab) async fn draft_rows(
        &self,
        identity: &MrIdentity,
        revision: &DiffRevision,
    ) -> Result<DraftRows, Error> {
        let mr_id = upstream_id(revision)?;
        let (account, user) = self.draft_account().await?;
        let mut rows: Vec<Draft> = self.read_note(identity, "draft_notes", None).await?;
        if rows.len() > MAX_DRAFTS {
            return Err(Error::PayloadTooLarge);
        }
        let mut seen = HashSet::new();
        rows.sort_unstable_by_key(|row| row.id);
        let fingerprint = content_fingerprint(&rows)?;
        let mut limited = false;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            if !seen.insert(row.id) {
                return Err(Error::Unavailable);
            }
            match draft(row, mr_id, &account, &user.label, revision) {
                Ok(item) => items.push(item),
                Err(Error::PayloadTooLarge) => limited = true,
                Err(error) => return Err(error),
            }
        }
        Ok(DraftRows {
            items,
            fingerprint,
            limited,
        })
    }

    /// The draft note `id` read again and built as [`Self::draft_rows`] builds it.
    pub(in crate::gitlab) async fn draft_row(
        &self,
        identity: &MrIdentity,
        revision: &DiffRevision,
        id: NoteId,
        account: UserId,
        author: &str,
    ) -> Result<DiscussionDraft, Error> {
        let mr_id = upstream_id(revision)?;
        let wire: Draft = self
            .read_note(identity, "draft_notes", Some(id.as_str()))
            .await?;
        draft(wire, mr_id, &account, author, revision)
    }

    /// The fingerprint [`Self::draft_rows`] gives the merge request's draft notes, read without
    /// the account.
    pub(in crate::gitlab) async fn drafts_fingerprint(
        &self,
        identity: &MrIdentity,
    ) -> Result<[u8; 32], Error> {
        let mut rows: Vec<Draft> = self.read_note(identity, "draft_notes", None).await?;
        rows.sort_unstable_by_key(|row| row.id);
        content_fingerprint(&rows)
    }

    /// The published thread or draft note at `address`, read against `revision`.
    pub(in crate::gitlab) async fn read_target(
        &self,
        identity: &MrIdentity,
        revision: &DiffRevision,
        address: NoteAddress,
    ) -> Result<DiscussionTarget, Error> {
        Ok(match address {
            NoteAddress::Published(id) => {
                if !valid_discussion_id(&id) {
                    return Err(Error::CursorExpired);
                }
                let row: UpstreamDiscussion =
                    self.read_note(identity, "discussions", Some(&id)).await?;
                if row.id != id {
                    return Err(Error::CursorExpired);
                }
                DiscussionTarget::Published(
                    project(row, MergeRequestNumbers::of(identity), revision)?
                        .ok_or(Error::NotFound)?,
                )
            }
            NoteAddress::Draft(id) => {
                let (account, user) = self.draft_account().await?;
                let mr_id = upstream_id(revision)?;
                let row: Draft = self
                    .read_note(identity, "draft_notes", Some(id.as_str()))
                    .await?;
                if number(id.as_str()) != Ok(row.id) {
                    return Err(Error::CursorExpired);
                }
                let mut personal =
                    draft(row, mr_id, &account, &user.label, revision).map_err(lost_observation)?;
                if personal.anchor.is_none()
                    && let Some(parent) = &personal.parent
                {
                    match self
                        .read_note::<UpstreamDiscussion>(identity, "discussions", Some(parent))
                        .await
                    {
                        Ok(row) if &row.id == parent => {
                            let numbers = MergeRequestNumbers::of(identity);
                            if let Some(thread) = project(row, numbers, revision)? {
                                personal.anchor = thread.anchor;
                                personal.outdated = thread.outdated;
                            }
                        }
                        Ok(_) => return Err(Error::CursorExpired),
                        Err(Error::NotFound | Error::PayloadTooLarge) => {}
                        Err(error) => return Err(error),
                    }
                }
                DiscussionTarget::Draft(personal)
            }
        })
    }

    async fn draft_account(&self) -> Result<(UserId, Identity), Error> {
        let account = self.account.clone().ok_or(Error::Forbidden)?;
        let user = self.current_user().await?;
        if user.id != account.as_str() {
            return Err(Error::Forbidden);
        }
        Ok((account, user))
    }

    async fn read_note<T: DeserializeOwned>(
        &self,
        identity: &MrIdentity,
        collection: &str,
        id: Option<&str>,
    ) -> Result<T, Error> {
        let project = identity.project_id().as_str();
        let url = match id {
            Some(id) => self.mr_url(project, identity.iid(), &[collection, id])?,
            None => self.mr_url(project, identity.iid(), &[collection])?,
        };
        self.get_json(url, MAX_DISCUSSION_BYTES).await
    }
}

fn draft(
    wire: Draft,
    mr_id: u64,
    account: &UserId,
    author: &str,
    revision: &DiffRevision,
) -> Result<DiscussionDraft, Error> {
    if number(account.as_str()) != Ok(wire.author_id) || wire.merge_request_id != mr_id {
        return Err(Error::Forbidden);
    }
    let id: NoteId = gitlab_id(wire.id)?;
    if wire
        .discussion_id
        .as_deref()
        .is_some_and(|id| !valid_discussion_id(id))
    {
        return Err(Error::Unavailable);
    }
    if wire.note.len() > 64 * 1024 {
        return Err(Error::PayloadTooLarge);
    }
    let fingerprint = content_fingerprint(&wire)?;
    let position = wire.position.filter(|wire| {
        [
            "base_sha",
            "start_sha",
            "head_sha",
            "old_path",
            "new_path",
            "old_line",
            "new_line",
        ]
        .iter()
        .any(|field| !wire[field].is_null())
    });
    let anchor = position
        .map(|wire| {
            serde_json::from_value::<Position>(wire)
                .ok()
                .and_then(|position| position.anchor())
                .ok_or(Error::Unavailable)
        })
        .transpose()?;
    let outdated = anchor.as_ref().is_some_and(|anchor| {
        outdated(
            anchor.base_sha.as_str(),
            anchor.start_sha.as_str(),
            anchor.head_sha.as_str(),
            revision,
        )
    });
    Ok(DiscussionDraft {
        id,
        fingerprint,
        account: account.clone(),
        author: author.to_owned(),
        body: wire.note,
        parent: wire.discussion_id,
        anchor,
        outdated,
    })
}

/// The merge request row's own ID, which a draft note names.
fn upstream_id(revision: &DiffRevision) -> Result<u64, Error> {
    revision
        .upstream_id
        .as_ref()
        .and_then(|id| number(id.as_str()).ok())
        .ok_or(Error::Unavailable)
}
