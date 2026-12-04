//! Bounded visible page for one exact registered source.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use serde::Serialize;

use crate::api::reports::DisplayBlock;
use crate::api::reports::DisplayFallback;
use crate::api::reports::DocumentDisplay;
use crate::api::reports::table::TablePage;
use crate::api::sessions::questions::Question;
use crate::ids::ReportHash;
use crate::ids::numbers::{EventCursor, SafeCount};
use crate::ids::{
    ResourceId, RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId, TurnId,
};
use crate::labelled;
use crate::reply::Success;
use crate::timestamp::Timestamp;

pub mod navigation;
pub mod search;

/// Encoded JSON budget for one history page.
pub const MAX_HISTORY_PAGE_BYTES: usize = 256 * 1024;

const MAX_HISTORY_TEXT_BYTES: usize = 64 * 1024;

labelled!(
    TranscriptSearchDocumentMode {
        Window => "window",
        Canonical => "canonical",
        TableBody => "table_body",
        Source => "source",
        Scanned => "scanned",
    }
);

labelled!(
    PlanTaskStatus {
        Pending => "pending",
        InProgress => "in_progress",
        Completed => "completed",
    }
);

labelled!(
    Direction {
        Older => "older",
        Newer => "newer",
    }
);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptPage {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub generation: TranscriptGeneration,
    pub availability: TranscriptAvailability,
    pub reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "SafeCount")]
    pub retry_after_ms: Option<SafeCount>,
    #[serde(flatten)]
    pub window: TranscriptWindow,
}

/// The history HTTP envelope, available as checked JSON bytes.
#[derive(Debug, schemars::JsonSchema)]
#[schemars(transparent)]
pub struct TranscriptPageResponse(Success<TranscriptPage>);

impl TranscriptPageResponse {
    pub fn new(data: TranscriptPage, cursor: EventCursor) -> Self {
        Self(Success { data, cursor })
    }

    /// Encodes the entire HTTP envelope, including JSON escapes, within 256 KiB.
    pub fn encode(&self) -> Result<Vec<u8>, TranscriptPageEncodeError> {
        self.encode_bounded(MAX_HISTORY_PAGE_BYTES)
    }

    pub fn encode_bounded(&self, limit: usize) -> Result<Vec<u8>, TranscriptPageEncodeError> {
        let mut writer = TranscriptPageWriter {
            limit: limit.min(MAX_HISTORY_PAGE_BYTES),
            bytes: Vec::new(),
            overflowed: false,
        };
        match serde_json::to_writer(&mut writer, &self.0) {
            Ok(()) => Ok(writer.bytes),
            Err(_) if writer.overflowed => Err(TranscriptPageEncodeError::TooLarge),
            Err(error) => Err(TranscriptPageEncodeError::Serialization(error)),
        }
    }
}

/// An over-budget history page or a JSON serializer failure.
#[derive(Debug)]
pub enum TranscriptPageEncodeError {
    TooLarge,
    Serialization(serde_json::Error),
}

impl fmt::Display for TranscriptPageEncodeError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::TooLarge => "history page exceeds its encoded byte budget",
            Self::Serialization(_) => "history page serialization failed",
        };
        output.write_str(message)
    }
}

impl std::error::Error for TranscriptPageEncodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TooLarge => None,
            Self::Serialization(error) => Some(error),
        }
    }
}

struct TranscriptPageWriter {
    limit: usize,
    bytes: Vec<u8>,
    overflowed: bool,
}

impl Write for TranscriptPageWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            self.overflowed = true;
            return Err(io::Error::other("history page byte budget exceeded"));
        }
        let required = self.bytes.len() + bytes.len();
        if required > self.bytes.capacity() {
            let capacity = (2 * self.bytes.capacity()).max(required).min(self.limit);
            self.bytes.reserve_exact(capacity - self.bytes.len());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptWindow {
    #[schemars(length(max = 100))]
    items: Vec<TranscriptItem>,
    next_cursor: Option<TranscriptCursor>,
    previous_cursor: Option<TranscriptCursor>,
}

impl TranscriptWindow {
    pub fn new(
        items: Vec<TranscriptItem>,
        next_cursor: Option<TranscriptCursor>,
        previous_cursor: Option<TranscriptCursor>,
    ) -> Option<Self> {
        (items.len() <= 100).then_some(Self {
            items,
            next_cursor,
            previous_cursor,
        })
    }
}

labelled!(
    TranscriptAvailability {
        Available => "available",
        Partial => "partial",
        Unavailable => "unavailable",
    }
);

/// A visible transcript item. Provider timestamps can be unknown.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptItem {
    pub entry_id: TranscriptItemId,
    pub turn_id: Option<TurnId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "ResourceId")]
    pub message_id: Option<ResourceId>,
    pub timestamp: Option<Timestamp>,
    pub parts: Vec<TranscriptPart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "TranscriptCursor")]
    pub parts_cursor: Option<TranscriptCursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "TranscriptCursor")]
    pub content_ref: Option<TranscriptCursor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "SafeCount")]
    pub text_bytes: Option<SafeCount>,
    /// The entry's locator while a tool result it holds waits for its call's position: a page
    /// read around the entry with it shows the result once the position is stored.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "TranscriptCursor")]
    pub pending_locator: Option<TranscriptCursor>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptResult {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub generation: Option<TranscriptGeneration>,
    pub availability: TranscriptAvailability,
    pub entry: Option<TranscriptItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<ChildResultFailure>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ChildResultFailure {
    pub turn_id: TurnId,
    pub completed_at: Timestamp,
    pub followed_by_lead_report: bool,
}

pub type TranscriptResultResponse = Success<TranscriptResult>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptPartPage {
    pub entry_id: TranscriptItemId,
    pub parts: Vec<TranscriptPart>,
    pub next_cursor: Option<TranscriptCursor>,
}

pub type TranscriptPartPageResponse = Success<TranscriptPartPage>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptContent {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub entry_id: TranscriptItemId,
    pub generation: TranscriptGeneration,
    pub availability: TranscriptAvailability,
    pub offset: SafeCount,
    pub text: TranscriptText,
    pub next_cursor: Option<TranscriptCursor>,
    pub complete: bool,
    pub reset: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<DocumentDisplay>,
}

pub type TranscriptContentResponse = Success<TranscriptContent>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct TranscriptDocument {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub entry_id: TranscriptItemId,
    pub generation: TranscriptGeneration,
    pub sha256: ReportHash,
    pub index_format: SafeCount,
    pub byte_length: SafeCount,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table_start: Option<SafeCount>,
    pub byte_start: SafeCount,
    pub byte_end: SafeCount,
    pub previous_byte: Option<SafeCount>,
    pub next_byte: Option<SafeCount>,
    pub result: TranscriptDocumentResult,
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "state",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum TranscriptDocumentResult {
    Ready {
        #[schemars(length(min = 1, max = 32))]
        blocks: Vec<DisplayBlock>,
    },
    Table {
        page: TablePage,
    },
    Source {
        reason: DisplayFallback,
        #[serde(skip_serializing_if = "Option::is_none")]
        canonical: Option<bool>,
        markdown: TranscriptText,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<DocumentDisplay>,
    },
}

pub type TranscriptDocumentResponse = Success<TranscriptDocument>;

/// Ordered visible blocks from the selected agent conversation.
#[derive(Debug, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[derive(schemars::JsonSchema)]
pub enum TranscriptPart {
    UserPrompt {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        text: TranscriptText,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_ref: Option<TranscriptCursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<DocumentDisplay>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text_bytes: Option<SafeCount>,
    },
    AssistantText {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        text: TranscriptText,
        #[serde(skip_serializing_if = "Option::is_none")]
        content_ref: Option<TranscriptCursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<DocumentDisplay>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text_bytes: Option<SafeCount>,
    },
    ToolCall {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        call_id: TranscriptItemId,
        name: String,
        label: &'static str,
        tool_kind: ToolKind,
        state: TranscriptToolState,
        text: TranscriptText,
        /// The call's main argument, such as its command, path or query, cut short.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        detail: Option<String>,
        content_ref: Option<TranscriptCursor>,
    },
    ToolResult {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        call_id: TranscriptItemId,
        state: TranscriptToolState,
        text: TranscriptText,
        content_ref: Option<TranscriptCursor>,
        /// The call's tool, label, kind and detail, sent only when the call's own part is not
        /// on the same page.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        label: Option<&'static str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "ToolKind")]
        tool_kind: Option<ToolKind>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        detail: Option<String>,
    },
    Plan {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        text: TranscriptText,
        content_ref: Option<TranscriptCursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<DocumentDisplay>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text_bytes: Option<SafeCount>,
    },
    Assignment {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        text: TranscriptText,
        content_ref: Option<TranscriptCursor>,
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<DocumentDisplay>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text_bytes: Option<SafeCount>,
    },
    UserQuestion {
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "SafeCount")]
        index: Option<SafeCount>,
        request_id: ResourceId,
        questions: Vec<Question>,
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "TranscriptQuestionStatus")]
        status: Option<TranscriptQuestionStatus>,
        /// The recorded answers, by question ID, for each question that has any.
        #[serde(skip_serializing_if = "Option::is_none")]
        #[schemars(with = "BTreeMap<String, RecordedAnswer>")]
        answers: Option<BTreeMap<String, RecordedAnswer>>,
    },
}

/// A question's recorded answers: the options marked chosen, and the answers shown as written.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct RecordedAnswer {
    pub chosen: Vec<String>,
    pub written: Vec<String>,
}

labelled!(
    TranscriptQuestionStatus {
        Answered => "answered",
        Closed => "closed",
    }
);

labelled!(
    TranscriptToolState {
        Running => "running",
        Completed => "completed",
        Failed => "failed",
        Unknown => "unknown",
    }
);

labelled!(
    /// What a tool call does, which sets how it is drawn.
    ToolKind {
        Command => "command",
        Read => "read",
        Search => "search",
        Edit => "edit",
        Web => "web",
        Image => "image",
        Agent => "agent",
        Message => "message",
        Plan => "plan",
        Question => "question",
        Plugin => "plugin",
        Other => "other",
    }
);

/// Visible text bounded by its exact decoded UTF-8 byte length.
#[derive(Debug, Serialize)]
#[serde(transparent)]
#[derive(schemars::JsonSchema)]
pub struct TranscriptText(#[schemars(schema_with = "history_text_schema")] Box<str>);

impl TranscriptText {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn new(value: impl Into<Box<str>>) -> Option<Self> {
        let value = value.into();
        (value.len() <= MAX_HISTORY_TEXT_BYTES).then_some(Self(value))
    }
}
fn history_text_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "type": "string",
        "pattern": r"^[^\ud800-\udfff]*$",
        "maxUtf8Bytes": MAX_HISTORY_TEXT_BYTES,
    })
}
