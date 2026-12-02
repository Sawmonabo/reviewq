//! Moving between the prompts of a transcript: the overview of prompt groups and the
//! previews of one group.

use reviewq_protocol::ids::InputId;

use super::source::{Bookmark, SourceAnchor};

#[derive(Clone, Debug)]
pub struct PromptPosition {
    pub next_ordinal: u64,
    pub bookmark: Bookmark,
}

#[derive(Clone)]
pub enum NavigationQuery {
    Overview {
        groups: u16,
        start: Option<(PromptPosition, String)>,
    },
    Previews {
        start: PromptPosition,
        first: u64,
        limit: u16,
        generation: String,
    },
}

#[derive(Clone)]
pub struct PromptGroup {
    pub first: u64,
    pub last: u64,
    pub start: PromptPosition,
}

pub struct PromptPreview {
    pub ordinal: u64,
    pub entry: InputId,
    pub at_ms: Option<i64>,
    pub text: String,
    pub anchor: Bookmark,
    pub after: PromptPosition,
}

pub enum Navigation {
    Overview {
        generation: String,
        total: u64,
        complete: bool,
        groups: Vec<PromptGroup>,
        next: Option<PromptPosition>,
        source: Option<SourceAnchor>,
    },
    Previews {
        generation: String,
        complete: bool,
        items: Vec<PromptPreview>,
        next: Option<PromptPosition>,
    },
}
