//! A page of a transcript: its visible items, each with its parts, and the positions of the
//! pages before and after it.

use reviewq_protocol::api::transcripts::TranscriptToolState;
use reviewq_protocol::ids::{DeliveryId, InputId, TurnId};

use super::content::ContentReference;
use super::questions::QuestionOutcome;
use super::source::Position;
use crate::hosts::Question;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnWindow {
    pub turn: TurnId,
    pub forward: bool,
    pub item_cursor: Option<String>,
    pub item_anchor: Option<InputId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisibleKind {
    User,
    Assistant,
}

#[derive(Clone, Debug)]
pub enum VisiblePartKind {
    Text(VisibleKind),
    UserQuestion {
        request: String,
        questions: Vec<Question>,
        outcome: Option<QuestionOutcome>,
    },
    ToolCall {
        call: InputId,
        name: String,
        label: &'static str,
        state: TranscriptToolState,
    },
    ToolResult {
        call: InputId,
        state: TranscriptToolState,
    },
    Plan,
}

pub struct VisibleParts {
    pub parts: Vec<VisiblePart>,
    pub next: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct VisiblePart {
    pub index: u16,
    pub kind: VisiblePartKind,
    pub text: String,
    pub text_bytes: u64,
    pub content: Option<ContentReference>,
}

#[derive(Clone, Debug)]
pub struct VisibleItem {
    pub id: InputId,
    pub turn: Option<TurnId>,
    pub delivery_id: Option<DeliveryId>,
    pub at_ms: Option<i64>,
    pub kind: VisibleKind,
    pub text: String,
    pub content: Option<ContentReference>,
    pub text_bytes: Option<u64>,
    pub parts: Vec<VisiblePart>,
    pub next_part: Option<u16>,
}

#[derive(Debug)]
pub struct VisiblePage {
    pub generation: String,
    pub entries: Vec<VisibleItem>,
    pub older: Option<Position>,
    pub newer: Option<Position>,
    pub within: Option<(Position, TurnId)>,
}

impl VisiblePage {
    pub fn newer_after_trim(&self, end: usize) -> Option<Position> {
        if end == self.entries.len() {
            return self.newer.clone();
        }
        if let Some(record) = self
            .entries
            .get(end)
            .and_then(|entry| entry.content.as_ref())
            .and_then(ContentReference::file)
        {
            return Some(Position {
                file: Some(record.position.clone()),
                ascending: true,
                ..Position::default()
            });
        }
        let (position, turn) = self.within.as_ref()?;
        let anchor = self.entries.get(end.checked_sub(1)?)?.id.clone();
        let mut position = position.clone();
        position.within = Some(TurnWindow {
            turn: turn.clone(),
            forward: true,
            item_cursor: None,
            item_anchor: Some(anchor),
        });
        Some(position)
    }

    pub fn older_after_trim(&self, count: usize) -> Option<Position> {
        if count == 0 {
            return self.older.clone();
        }
        if let Some(record) = self
            .entries
            .get(count)
            .and_then(|entry| entry.content.as_ref())
            .and_then(ContentReference::file)
        {
            return Some(Position {
                file: Some(record.position.clone()),
                ..Position::default()
            });
        }
        let (position, turn) = self.within.as_ref()?;
        let anchor = self.entries.get(count)?.id.clone();
        let mut position = position.clone();
        position.within = Some(TurnWindow {
            turn: turn.clone(),
            forward: false,
            item_cursor: None,
            item_anchor: Some(anchor),
        });
        Some(position)
    }
}
