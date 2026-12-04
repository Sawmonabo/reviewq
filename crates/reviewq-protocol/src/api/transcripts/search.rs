use serde::Serialize;

use super::{TranscriptAvailability, TranscriptText};
use crate::api::transcripts::TranscriptSearchDocumentMode;
use crate::ids::ReportHash;
use crate::ids::numbers::SafeCount;
use crate::ids::{RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId};
use crate::reply::Success;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptSearchHit {
    pub entry_id: TranscriptItemId,
    pub hit: TranscriptCursor,
    pub before: TranscriptText,
    pub matched: TranscriptText,
    pub after: TranscriptText,
    pub before_cursor: TranscriptCursor,
    pub after_cursor: TranscriptCursor,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptSearchPage {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub generation: Option<TranscriptGeneration>,
    pub availability: TranscriptAvailability,
    #[schemars(length(max = 16))]
    pub hits: Vec<TranscriptSearchHit>,
    pub next_cursor: Option<TranscriptCursor>,
}

pub type TranscriptSearchResponse = Success<TranscriptSearchPage>;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptSearchDocument {
    pub sha256: ReportHash,
    pub byte_start: SafeCount,
    pub mode: TranscriptSearchDocumentMode,
    /// For a scanned hit: the window after the cut it crosses, where `endUtf16` counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_window_start: Option<SafeCount>,
    /// For a scanned hit: its source bytes, where its window's text has pieces.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_start: Option<SafeCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_end: Option<SafeCount>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptSearchDestination {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub entry_id: TranscriptItemId,
    pub generation: TranscriptGeneration,
    pub locator: TranscriptCursor,
    pub content_ref: TranscriptCursor,
    pub content_cursor: Option<TranscriptCursor>,
    pub parts_cursor: Option<TranscriptCursor>,
    pub index: Option<SafeCount>,
    pub tool_call_id: Option<TranscriptItemId>,
    pub offset: SafeCount,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<SafeCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<TranscriptSearchDocument>,
    pub start_utf16: SafeCount,
    pub end_utf16: SafeCount,
    pub markdown: bool,
    pub matched: TranscriptText,
    pub ordinal: SafeCount,
}

pub type TranscriptSearchDestinationResponse = Success<TranscriptSearchDestination>;
