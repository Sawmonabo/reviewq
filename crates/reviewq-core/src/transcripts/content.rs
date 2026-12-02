//! The full text of one item or part, continued by offset.

use reviewq_protocol::ids::{InputId, ReportHash, TurnId};

use super::source::FilePosition;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FileContentRef {
    pub generation: String,
    pub entry: InputId,
    pub part: Option<u16>,
    pub position: FilePosition,
}

#[derive(Clone, Debug)]
pub enum ContentReference {
    File(FileContentRef),
    Live(LiveContentRef),
}

impl ContentReference {
    pub fn file(&self) -> Option<&FileContentRef> {
        match self {
            Self::File(reference) => Some(reference),
            Self::Live(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LiveContentRef {
    pub generation: String,
    pub turn: TurnId,
    pub entry: InputId,
    pub part: Option<u16>,
    pub hash: ReportHash,
}

#[derive(Clone, Debug)]
pub struct Content {
    pub generation: String,
    pub text: String,
    pub next_offset: Option<u64>,
}
