use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::{EventCursor, Revision};

use super::PatchRevision;
use crate::Error;
use crate::providers::git_hosting::discussions::Discussion;
use crate::search::TextMatch;

pub struct DiscussionScope {
    pub revision: String,
    pub epoch: EventCursor,
    pub journal_head: EventCursor,
    pub observation: Option<String>,
}

pub struct DiscussionPageRequest {
    pub scope: DiscussionScope,
    pub page: u32,
    pub limit: u16,
    pub allow_partial: bool,
}

pub struct DiscussionPage {
    pub revision: PatchRevision,
    pub observation: String,
    pub items: Arc<[Discussion]>,
    pub next_page: Option<u32>,
    pub limited: bool,
}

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

pub struct NoteOccurrence {
    pub span: TextMatch,
    pub matched: String,
    pub ordinal: usize,
    pub snippet: String,
    pub highlight_start: usize,
    pub highlight_end: usize,
}

pub fn note_occurrence(text: &str, span: TextMatch) -> NoteOccurrence {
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
