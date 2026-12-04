//! Notes found by search: the scope and signed witness of a hit, reading the hit's thread or
//! draft again to show it, and the review's discussion epoch the note routes check.

use reviewq_protocol::api::changes::notes::{DiscussionDestination, DiscussionDestinationResponse};
use reviewq_protocol::api::changes::{
    DiscussionResolution, NoteKind, PatchDiscussion, PatchDiscussionNote,
};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::provider::{NoteId, UserId};
use reviewq_protocol::ids::{PageCursor, ReviewId};
use reviewq_protocol::reply::Success;
use serde::{Deserialize, Serialize};

pub use search::NoteSearchQuery;

use super::discussions::{DiscussionScope, check_discussions, discussion, project_anchor};
use super::{Changes, SelectedSource, parse_review, patch_revision, read_source, valid_revision};
use crate::actor::Actor;
use crate::markdown::{WindowHit, displayed_markdown};
use crate::providers::git_hosting::discussions::{DiscussionDraft, DiscussionTarget, NoteAddress};
use crate::providers::link_base;
use crate::queue::{DiscussionInvalidation, discussion_epoch, invalidate_discussions};
use crate::search::{Literal, TextMatch, TextPoint};
use crate::settings;
use crate::transcripts::search::ScannedPlace;
use crate::transcripts::search::scanned::{self, PageAsk};
use crate::{Core, Error};

mod search;

const HIT: &[u8] = b"reviewq-changes-note-hit-v1";

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Scope {
    review: String,
    pub(super) revision: String,
    settings: u64,
    pub(super) account: Option<UserId>,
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
            account: source.context.identity_id.clone(),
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
    Published { thread: String, note: NoteId },
    Draft { note: NoteId },
}

#[derive(Deserialize, Serialize)]
pub(super) struct Witness {
    pub(super) address: Address,
    pub(super) fingerprint: [u8; 32],
    pub(super) matched: String,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) ordinal: usize,
    /// For a note past the reader's limits, matched in its windows' text: the window `start`
    /// counts in, and the rest of the hit's place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scanned: Option<(u64, ScannedPlace)>,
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
    pub(super) scanned: Option<(u64, ScannedPlace)>,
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
        actor: Actor,
        review: &str,
        query: DestinationQuery,
    ) -> Result<DiscussionDestinationResponse, Error> {
        let core = self.core;
        let review_id = parse_review(review)?;
        if !valid_revision(&query.revision) {
            return Err(Error::InvalidRequest);
        }
        let source = read_source(core, &actor, &review_id).await?;
        let epoch = discussion_epoch(core, review_id.clone(), source.context.revision)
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
            Address::Draft { note } => NoteAddress::Draft(note.clone()),
        };
        let target = source
            .state()?
            .read_discussion_target(source.value.identity.clone(), scope.provider()?, address)
            .await;
        let destination = match target.and_then(|target| resolve(core, target, &witness, &source)) {
            Ok(destination) => destination,
            Err(error) if invalidates(&error) => {
                invalidate_discussions(
                    core,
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
        check_discussions(core, &actor, &review_id, &source, epoch).await?;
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
        scanned: None,
        span,
        matched: matched.to_owned(),
        ordinal,
        snippet: text[left..right].to_owned(),
        highlight_start,
        highlight_end: highlight_start + span.end.utf16 - span.start.utf16,
    }
}

/// Every hit of `query` in `source`, a note past the reader's limits, matched in the text its
/// windows show, and whether a window was matched as written. `None` when the scan panicked.
pub(super) fn scanned_hits(source: &str, query: &Literal) -> Option<(Vec<WindowHit>, bool)> {
    let mut hits = Vec::new();
    let mut partial = false;
    let mut at = None;
    let mut entry = None;
    loop {
        let found = scanned::page(
            &mut entry,
            source.len() as u64,
            &mut |bytes| {
                source
                    .as_bytes()
                    .get(bytes.start as usize..bytes.end as usize)
                    .map(<[u8]>::to_vec)
                    .ok_or(Error::CursorExpired)
            },
            &PageAsk {
                query,
                at,
                reverse: false,
                available: usize::MAX,
                budget: u64::MAX,
            },
        )
        .ok()??;
        partial |= found.partial;
        hits.extend(found.hits.into_iter().map(|(hit, _)| hit));
        at = found.next;
        if at.is_none() {
            return Some((hits, partial));
        }
    }
}

/// The occurrence a scanned hit shows in a note's results.
pub(super) fn scanned_occurrence(hit: WindowHit) -> NoteOccurrence {
    let highlight_start = hit.before.encode_utf16().count();
    let length = hit.matched.encode_utf16().count();
    let point = |utf16: u64| TextPoint {
        byte: 0,
        utf16: utf16 as usize,
    };
    NoteOccurrence {
        scanned: Some((
            hit.window_start,
            ScannedPlace {
                next_window_start: hit.next_window_start,
                source_start: hit.source_start,
                source_end: hit.source_end,
            },
        )),
        span: TextMatch {
            start: point(hit.displayed_start),
            end: point(hit.displayed_end),
        },
        snippet: format!("{}{}{}", hit.before, hit.matched, hit.after),
        matched: hit.matched,
        ordinal: 0,
        highlight_start,
        highlight_end: highlight_start + length,
    }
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

pub(super) fn token<T: Serialize>(
    core: &Core,
    purpose: &[u8],
    position: &T,
) -> Result<PageCursor, Error> {
    PageCursor::new(&core.encode_cursor(purpose, position)?).map_err(|_| Error::Internal)
}

fn resolve(
    core: &Core,
    target: DiscussionTarget,
    witness: &Witness,
    source: &SelectedSource,
) -> Result<Destination, Error> {
    let mr_url = source.value.web_url(core)?;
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
            let origin = link_base(source.value.identity.origin().as_str())?;
            Ok((
                discussion(
                    &thread,
                    source,
                    settings::git_hosting(core)?.as_ref(),
                    &origin,
                    &mr_url,
                )?,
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
    if let Some((window, _)) = witness.scanned {
        let query = Literal::new(&witness.matched).ok_or(Error::CursorExpired)?;
        let (hits, _) = scanned_hits(source, &query).ok_or(Error::CursorExpired)?;
        return hits
            .iter()
            .any(|hit| {
                hit.window_start == window
                    && hit.displayed_start == witness.start as u64
                    && hit.displayed_end == witness.end as u64
                    && hit.matched == witness.matched
            })
            .then_some(())
            .ok_or(Error::CursorExpired);
    }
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
            author_id: Some(draft.account),
            ours: false,
            body: draft.body,
            created_at: None,
            resolvable: None,
            resolved: None,
            resolved_by: None,
        }],
    })
}

fn invalidates(error: &Error) -> bool {
    error.refuses_access() || matches!(error, Error::CursorExpired | Error::NotFound)
}
