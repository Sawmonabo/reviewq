//! Searching a transcript for a literal: the request, the hits and the pages, for the agent's
//! file and for its live transcript.

use reviewq_protocol::ids::{InputId, ReportHash};

use super::content::{FileContentRef, LiveContentRef};
use super::source::Position;
use super::stream::LiveStamp;
use crate::search::Literal;

pub mod document;
pub mod index;
pub mod large;
pub mod matches;
pub mod scan;

pub const MAX_SEARCH_HITS: usize = 16;

pub struct SearchQuery {
    pub literal: Literal,
    pub from: Option<SearchCursor>,
    pub reverse: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceObservation {
    pub high_water: u64,
    pub version: [u8; 32],
}

/// Scan order within a complete record. Part zero represents combined prose.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SearchPoint {
    pub record: u64,
    pub part: u16,
    pub window: Option<u64>,
    pub byte: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchCursor {
    pub observation: SourceObservation,
    pub point: SearchPoint,
}

#[derive(Clone, Debug)]
pub struct DocumentMatch {
    pub hash: ReportHash,
    pub byte_start: u64,
    pub mode: DocumentMatchMode,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DocumentMatchMode {
    Window,
    Canonical,
    TableBody,
    Source,
}

#[derive(Debug)]
pub struct SearchHit<Reference = FileContentRef, Position = SearchPoint> {
    pub reference: Reference,
    pub point: Position,
    pub tool_call: Option<InputId>,
    pub before: String,
    pub matched: String,
    pub after: String,
    pub output_offset: u64,
    pub output_bytes: u64,
    pub start_utf16: u64,
    pub end_utf16: u64,
    pub markdown: bool,
    pub document: Option<DocumentMatch>,
    pub ordinal: u64,
}

pub struct SearchPage {
    pub generation: String,
    pub observation: SourceObservation,
    pub hits: Vec<SearchHit>,
    pub next: Option<SearchPoint>,
    pub partial: bool,
}

pub struct LiveSearchQuery {
    pub literal: Literal,
    pub from: Option<(LiveStamp, LiveSearchPoint)>,
    pub reverse: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSearchPoint {
    pub page: Position,
    pub entry: Option<LiveSearchItem>,
    pub part: u16,
    pub window: Option<u64>,
    pub byte: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveSearchItem {
    pub id: InputId,
    pub hash: ReportHash,
    pub page_size: u16,
}

pub struct LiveSearchPage {
    pub observation: LiveStamp,
    pub hits: Vec<SearchHit<LiveContentRef, LiveSearchPoint>>,
    pub next: Option<LiveSearchPoint>,
    pub partial: bool,
}
