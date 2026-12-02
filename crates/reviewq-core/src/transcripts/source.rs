//! Where a transcript read starts: a position in the agent's live transcript or a checked
//! record boundary of the agent's file.

use reviewq_protocol::ids::TurnId;
use reviewq_utils::fs::AbsolutePath;

use super::page::TurnWindow;
use crate::Error;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Position {
    pub cursor: Option<String>,
    pub ascending: bool,
    pub skip_turn: Option<TurnId>,
    pub within: Option<TurnWindow>,
    /// Complete record boundary from the verified file descriptor.
    pub file: Option<FilePosition>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct FilePosition {
    pub offset: u64,
    pub high_water: u64,
    pub witness: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceAnchor {
    pub generation: String,
    pub file: FilePosition,
}

#[derive(Clone, Debug)]
pub struct Head {
    pub path: AbsolutePath,
    pub anchor: SourceAnchor,
    pub reset: bool,
}

#[derive(Clone, Debug)]
pub enum Bookmark {
    File(FilePosition),
    Live(Position),
}

impl Bookmark {
    pub fn into_file(self) -> Result<FilePosition, Error> {
        match self {
            Self::File(file) => Ok(file),
            Self::Live(_) => Err(Error::CursorExpired),
        }
    }
}
