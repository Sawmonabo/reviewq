//! Notes found by search: the scope and signed witness of a hit, reading the hit's thread or
//! draft again to show it, and the review's discussion epoch the note routes check.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::changes::notes::{DiscussionDestination, DiscussionDestinationResponse};
use reviewq_protocol::api::changes::{
    DiscussionResolution, NoteKind, PatchDiscussion, PatchDiscussionNote,
};
use reviewq_protocol::ids::numbers::{EventCursor, Revision, SafeCount};
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{PageCursor, ReviewId};
use reviewq_protocol::reply::Success;
use serde::{Deserialize, Serialize};

pub use search::NoteSearchQuery;

use super::discussions::{DiscussionScope, check_discussions, discussion, project_anchor};
use super::{Changes, SelectedSource, parse_review, patch_revision, read_source, valid_revision};
use crate::actor::Actor;
use crate::markdown::displayed_markdown;
use crate::providers::git_hosting::discussions::{DiscussionDraft, DiscussionTarget, NoteAddress};
use crate::search::TextMatch;
use crate::settings::RuntimeSources;
use crate::{Core, Error};

mod search;

const HIT: &[u8] = b"reviewq-changes-note-hit-v1";

/// Only normalized observation metadata is retained in the event journal and store.
pub trait DiscussionEpochStore: Send + Sync {
    fn discussion_epoch(
        &self,
        review: ReviewId,
        settings: Revision,
    ) -> BoxFuture<'_, Result<DiscussionEpoch, Error>>;

    fn invalidate_discussions(
        &self,
        review: ReviewId,
        settings: Revision,
        expected: EventCursor,
        change: DiscussionInvalidation,
    ) -> BoxFuture<'_, Result<(), Error>>;
}

pub struct DiscussionEpoch {
    pub cursor: EventCursor,
    pub denied: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum DiscussionInvalidation {
    Changed,
    Denied,
    Restored,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Scope {
    review: String,
    pub(super) revision: String,
    settings: u64,
    pub(super) account: Option<u64>,
    epoch: u64,
    #[serde(skip)]
    journal_head: u64,
    pub(super) observation: Option<String>,
}

impl Scope {
    pub(super) fn new(
        review: &ReviewId,
        source: &SelectedSource,
        revision: String,
        epoch: EventCursor,
    ) -> Self {
        Self {
            review: review.to_string(),
            revision,
            settings: source.context.revision.get(),
            account: source.context.gitlab_account,
            epoch: epoch.get(),
            journal_head: source.cursor.max(epoch).get(),
            observation: None,
        }
    }

    pub(super) fn check_authority(&self, saved: &Self) -> Result<(), Error> {
        if self.review != saved.review
            || self.revision != saved.revision
            || self.settings != saved.settings
            || self.account != saved.account
            || saved.observation.is_none()
        {
            return Err(Error::CursorExpired);
        }
        Ok(())
    }

    pub(super) fn continued(self, mut saved: Self) -> Result<Self, Error> {
        self.check_authority(&saved)?;
        if self.epoch != saved.epoch {
            return Err(Error::CursorExpired);
        }
        saved.journal_head = self.journal_head;
        Ok(saved)
    }

    pub(super) fn provider(&self) -> Result<DiscussionScope, Error> {
        Ok(DiscussionScope {
            revision: self.revision.clone(),
            epoch: EventCursor::try_from(self.epoch).map_err(|_| Error::CursorExpired)?,
            journal_head: EventCursor::try_from(self.journal_head).map_err(|_| Error::Internal)?,
            observation: self.observation.clone(),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Address {
    Published { thread: String, note: u64 },
    Draft { note: u64 },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Witness {
    pub(super) address: Address,
    pub(super) fingerprint: [u8; 32],
    pub(super) matched: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) ordinal: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationQuery {
    revision: String,
    hit: String,
    #[serde(default)]
    recheck: bool,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Hit {
    pub(super) scope: Scope,
    pub(super) witness: Witness,
}

pub(super) struct NoteOccurrence {
    pub(super) span: TextMatch,
    pub(super) matched: String,
    pub(super) ordinal: usize,
    pub(super) snippet: String,
    pub(super) highlight_start: usize,
    pub(super) highlight_end: usize,
}

type Destination = (PatchDiscussion, String, NoteKind, Option<String>);

impl Changes<'_> {
    /// The thread or draft a note-search hit points at, after its witness is read again.
    pub async fn note_destination(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: DestinationQuery,
    ) -> Result<DiscussionDestinationResponse, Error> {
        let core = self.core;
        let review_id = parse_review(review)?;
        if !valid_revision(&query.revision) {
            return Err(Error::InvalidRequest);
        }
        let source = read_source(core, sources, &actor, &review_id).await?;
        let epoch = core
            .discussion_epoch(review_id.clone(), source.context.revision)
            .await?
            .cursor;
        let hit: Hit = core.decode_cursor(HIT, &query.hit)?;
        let mut scope =
            Scope::new(&review_id, &source, query.revision, epoch).continued(hit.scope)?;
        if query.recheck {
            // Restore the confirmed reader position only after verifying the exact signed witness.
            scope.observation = None;
        }
        let witness = hit.witness;
        let address = match &witness.address {
            Address::Published { thread, .. } => NoteAddress::Published(thread.clone()),
            Address::Draft { note } => NoteAddress::Draft(*note),
        };
        let target = source
            .state()?
            .read_discussion_target(source.value.identity.clone(), scope.provider()?, address)
            .await;
        let destination = match target.and_then(|target| resolve(target, &witness, &source)) {
            Ok(destination) => destination,
            Err(error) if invalidates(&error) => {
                core.invalidate_discussions(
                    review_id,
                    source.context.revision,
                    epoch,
                    DiscussionInvalidation::Changed,
                )
                .await?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        check_discussions(core, sources, &actor, &review_id, &source, epoch).await?;
        Ok(Success {
            cursor: source.cursor,
            data: DiscussionDestination {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&scope.revision)?,
                thread: destination.0,
                note_id: destination.1,
                kind: destination.2,
                parent_discussion_id: destination.3,
                matched: witness.matched,
                start_utf16: SafeCount::new(witness.start as u64).ok_or(Error::Internal)?,
                end_utf16: SafeCount::new(witness.end as u64).ok_or(Error::Internal)?,
                ordinal: SafeCount::new(witness.ordinal as u64).ok_or(Error::Internal)?,
            },
        })
    }
}

pub(super) fn note_occurrence(text: &str, span: TextMatch) -> NoteOccurrence {
    let start = span.start.byte;
    let end = span.end.byte;
    let matched = &text[start..end];
    let left = text[..start]
        .char_indices()
        .rev()
        .nth(47)
        .map_or(0, |(offset, _)| offset);
    let right = text[end..]
        .char_indices()
        .nth(72)
        .map_or(text.len(), |(offset, _)| end + offset);
    let ordinal = text[..start]
        .char_indices()
        .filter(|(offset, _)| text[*offset..].starts_with(matched))
        .count();
    let highlight_start = text[left..start].encode_utf16().count();
    NoteOccurrence {
        span,
        matched: matched.to_owned(),
        ordinal,
        snippet: text[left..right].to_owned(),
        highlight_start,
        highlight_end: highlight_start + span.end.utf16 - span.start.utf16,
    }
}

fn resolve(
    target: DiscussionTarget,
    witness: &Witness,
    source: &SelectedSource,
) -> Result<Destination, Error> {
    let mr_url = source.value.web_url()?;
    match (target, &witness.address) {
        (DiscussionTarget::Published(thread), Address::Published { thread: id, note })
            if &thread.id == id && thread.fingerprint == witness.fingerprint =>
        {
            let confirmed = thread
                .notes
                .iter()
                .find(|item| item.id == *note)
                .ok_or(Error::CursorExpired)?;
            verify_occurrence(&confirmed.body, witness)?;
            let kind = note_kind(thread.outdated, thread.anchor.is_some());
            Ok((
                discussion(&thread, &mr_url, &source.context)?,
                note.to_string(),
                kind,
                None,
            ))
        }
        (DiscussionTarget::Draft(draft), Address::Draft { note })
            if draft.id == *note && draft.fingerprint == witness.fingerprint =>
        {
            verify_occurrence(&draft.body, witness)?;
            let parent = draft.parent.clone();
            let note_id = format!("draft-{note}");
            Ok((
                draft_thread(draft, note_id.clone(), mr_url)?,
                note_id,
                NoteKind::Draft,
                parent,
            ))
        }
        _ => Err(Error::CursorExpired),
    }
}

fn verify_occurrence(source: &str, witness: &Witness) -> Result<(), Error> {
    let displayed = displayed_markdown(source).ok_or(Error::CursorExpired)?;
    if witness.end <= witness.start
        || !displayed
            .encode_utf16()
            .skip(witness.start)
            .take(witness.end - witness.start)
            .eq(witness.matched.encode_utf16())
    {
        return Err(Error::CursorExpired);
    }
    Ok(())
}

fn draft_thread(
    draft: DiscussionDraft,
    note_id: String,
    web_url: String,
) -> Result<PatchDiscussion, Error> {
    Ok(PatchDiscussion {
        discussion_id: note_id.clone(),
        anchor: draft.anchor.as_ref().map(project_anchor).transpose()?,
        outdated: draft.outdated,
        web_url,
        our_participation: true,
        resolution: DiscussionResolution::Comment,
        notes: vec![PatchDiscussionNote {
            note_id,
            web_url: String::new(),
            author: draft.author,
            author_id: UpstreamIdDto::try_from(draft.account).ok(),
            ours: false,
            body: draft.body,
            created_at: None,
            resolvable: None,
            resolved: None,
            resolved_by: None,
        }],
    })
}

pub(super) fn note_kind(outdated: bool, positioned: bool) -> NoteKind {
    if outdated {
        NoteKind::Outdated
    } else if positioned {
        NoteKind::Inline
    } else {
        NoteKind::General
    }
}

fn invalidates(error: &Error) -> bool {
    error.refuses_access() || matches!(error, Error::CursorExpired | Error::NotFound)
}

pub(super) fn token<T: Serialize>(
    core: &Core,
    purpose: &[u8],
    position: &T,
) -> Result<PageCursor, Error> {
    PageCursor::new(&core.encode_cursor(purpose, position)?).map_err(|_| Error::Internal)
}
