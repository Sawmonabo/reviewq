//! The paging rule every reader of a provider's list follows. The caller gives a list, a
//! position and an order. It gets the next piece (one page, read through the streamed decoder,
//! with odd rows kept), a position for the piece after it, and the end only where the provider
//! says the list ends. Core seals the position into a cursor under the stored key, so a
//! position outlives a restart.

use reqwest::header::{HeaderMap, LINK};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::Error;

#[cfg(test)]
mod tests;

/// How many rows before the end already read an offset list asks for again, so a row the
/// provider moved a little earlier is still seen.
pub const OVERLAP: u32 = 10;
/// The most row IDs of the last page an offset place keeps to find its anchor again.
const KEPT_IDS: usize = 128;

/// Where the next piece of a provider's list starts: the provider's own position, kept as
/// JSON so core seals it without knowing its fields. Each provider reads back only what it
/// wrote.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Position(serde_json::Value);

impl Position {
    /// Holds `place`; `Internal` when it does not serialise.
    pub fn new<T: Serialize>(place: &T) -> Result<Self, Error> {
        serde_json::to_value(place)
            .map(Self)
            .map_err(|_| Error::Internal)
    }

    /// The place this position holds. One of another shape, as from an older build, is
    /// `CursorExpired`, which asks the caller to search again.
    pub fn read<T: DeserializeOwned>(&self) -> Result<T, Error> {
        T::deserialize(&self.0).map_err(|_| Error::CursorExpired)
    }
}

/// A place in a list the provider pages by row offset. The next request starts `OVERLAP`
/// rows before the end read, and the rows of the last page are dropped by ID, so a row the
/// provider moved by a few places is neither skipped nor shown twice. When the window holds
/// none of the rows read, rows before it went away: the request backs up, doubling the step,
/// until a window holds a row read.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct OffsetPlace {
    /// The offset just past the last row read.
    end: u32,
    /// The IDs of the last page's rows, in order, at most `KEPT_IDS` of the last.
    read: Vec<String>,
    /// How far before the overlap the next request backs up; zero until a window misses.
    back: u32,
}

impl OffsetPlace {
    /// The offset of the first row to ask for, and how many rows to ask for so the request
    /// still covers `page` rows past the end read.
    pub fn request(&self, page: u32) -> (u32, u32) {
        let start = if self.read.is_empty() {
            self.end
        } else {
            self.end.saturating_sub(OVERLAP.saturating_add(self.back))
        };
        (start, page.saturating_add(self.end - start))
    }

    /// Takes the answer to `request`: `start` is the offset the provider answered from, `ids`
    /// the rows' IDs in order and `advance` how far the provider says the page reaches, when it
    /// says so. Returns the index of the first row not read before, and moves the place past
    /// the page. `None` when the window holds none of the rows read before though it should:
    /// the place backs up and the caller asks again.
    pub fn take<'a>(
        &mut self,
        start: u32,
        advance: Option<u32>,
        ids: impl Iterator<Item = &'a str> + Clone,
    ) -> Option<usize> {
        let count = ids.clone().count();
        let first = if self.read.is_empty() || start >= self.end {
            0
        } else if let Some(last) = ids
            .clone()
            .enumerate()
            .filter(|(_, id)| self.read.iter().any(|read| read == id))
            .map(|(index, _)| index)
            .last()
        {
            last + 1
        } else if start == 0 {
            // Nothing earlier to back up to: the rows read went away, so the rows from the old
            // end on are the ones not yet shown.
            usize::try_from(self.end).map_or(count, |end| end.min(count))
        } else {
            self.back = OVERLAP.max(self.back.saturating_mul(2));
            return None;
        };
        let received = u32::try_from(count).unwrap_or(u32::MAX);
        self.end = start.saturating_add(advance.map_or(received, |advance| advance.max(received)));
        let skip = count.saturating_sub(KEPT_IDS);
        self.read = ids.skip(skip).map(str::to_owned).collect();
        self.back = 0;
        Some(first)
    }

    /// The offset just past the last row read.
    pub fn end(&self) -> u32 {
        self.end
    }
}

/// The address an RFC 8288 `Link` header names as `rel="next"`, as written.
pub fn next_link(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(LINK)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|entry| {
            let (target, parameters) = entry.trim().split_once('>')?;
            let target = target.strip_prefix('<')?;
            parameters
                .split(';')
                .filter_map(|parameter| parameter.trim().split_once('='))
                .any(|(name, value)| {
                    name.trim().eq_ignore_ascii_case("rel")
                        && value
                            .trim()
                            .trim_matches('"')
                            .split_ascii_whitespace()
                            .any(|rel| rel.eq_ignore_ascii_case("next"))
                })
                .then_some(target)
        })
}
