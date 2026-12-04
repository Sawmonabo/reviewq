//! Where the next page of a project's merge requests, oldest update first, starts.

use reviewq_protocol::ids::provider::MergeRequestIid;
use serde::{Deserialize, Serialize};

use crate::Error;

#[cfg(test)]
mod tests;

/// Where the next read of a merge request list starts, when the Git host lists it oldest update
/// first from a time and newest ID first within one moment. Each read asks for the rows from
/// just before the newest update the last read held, not for the next page number: a merge
/// request updated or closed mid-read leaves its place in the list, and with page numbers the
/// row after it would slide onto a page already read and be skipped.
///
/// Rows of one moment that more than a page holds are passed over by count. A row of the
/// counted ones that leaves the moment, or one that joins it, moves the rows after it, so each
/// read in counted mode also reads the one row before where it started: when that row is not
/// the last one read, the count no longer holds and the moment is read again from its start.
/// Each such repeat needs a row to leave the moment, which a row does once as its update time
/// only grows, or to join it, which only an update the Git host stamped then and is still saving
/// does, so the repeats end.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct UpdateSeek {
    since: Option<i64>,
    skip: u32,
    /// The IID of the last row read in counted mode.
    last: Option<MergeRequestIid>,
    /// After a page past the body limit: the size of that page, and how many more rows the
    /// read passes in smaller pages before it asks for that size again.
    smaller: Option<(u32, u32)>,
}

impl UpdateSeek {
    /// A read from `since`, or from the oldest update.
    pub fn new(since: Option<i64>) -> Self {
        Self {
            since,
            skip: 0,
            last: None,
            smaller: None,
        }
    }

    /// A read from `since` again, keeping the smaller pages this read still passes.
    pub fn restart(self, since: Option<i64>) -> Self {
        Self {
            smaller: self.smaller,
            ..Self::new(since)
        }
    }

    /// The time the next read starts from, inclusive.
    pub fn since(&self) -> Option<i64> {
        self.since
    }

    /// How many rows of the list from [`Self::since`] are already read.
    pub fn skip(&self) -> u32 {
        self.skip
    }

    /// The size of the page that was past the body limit, and how many more rows the read
    /// passes in smaller pages before it asks for that size again.
    pub fn smaller(&self) -> Option<(u32, u32)> {
        self.smaller
    }

    /// The offset of the row the reader reads after its page in counted mode, and the IID that
    /// row must have.
    pub fn boundary(&self) -> Option<(u32, &MergeRequestIid)> {
        let last = self.last.as_ref()?;
        Some((self.skip.checked_sub(1)?, last))
    }

    /// Whether `at_boundary`, the IID read at [`Self::boundary`] after the page, shows the rows
    /// counted have moved: the moment is then read again, so the read is not at its end yet.
    pub fn moved(&self, at_boundary: Option<&MergeRequestIid>) -> bool {
        self.boundary()
            .is_some_and(|(_, iid)| at_boundary != Some(iid))
    }

    /// Where the read after one from here starts when its page held no row though the Git host
    /// said the list goes on: past the `places` that page spans, with [`Self::smaller`] as the
    /// reader left it for this page. Rows are then counted from no known row, so no boundary
    /// is checked after the next page. Each such page moves the read on, so a run of them ends
    /// where the Git host stops paging.
    #[must_use]
    pub fn passed(self, places: u32, smaller: Option<(u32, u32)>) -> Self {
        Self {
            since: self.since,
            skip: self.skip.saturating_add(places),
            last: None,
            smaller: smaller.map(|(size, left)| (size, left.saturating_sub(places))),
        }
    }

    /// Where the read after one from here starts, given its rows' update times in list order,
    /// the IID of the last of them, the IID found at [`Self::boundary`] after them, and
    /// [`Self::smaller`] as the reader left it for this page. Rows out of order, or with one
    /// from before where they were asked to start, are not the list that was asked for:
    /// `Conflict`.
    pub fn next(
        self,
        times: impl IntoIterator<Item = i64>,
        last: Option<MergeRequestIid>,
        at_boundary: Option<MergeRequestIid>,
        smaller: Option<(u32, u32)>,
    ) -> Result<Self, Error> {
        let mut newest = None;
        let mut read = 0_u32;
        // Rows not read before: a page from just before the last read's newest update holds
        // that update's rows again.
        let mut fresh = 0_u32;
        for at in times {
            if at < newest.or(self.since).unwrap_or(i64::MIN) {
                return Err(Error::Conflict);
            }
            newest = Some(at);
            read = read.saturating_add(1);
            if self.skip > 0 || self.since.is_none_or(|since| at > since.saturating_add(1)) {
                fresh = fresh.saturating_add(1);
            }
        }
        let smaller = smaller.map(|(size, left)| (size, left.saturating_sub(fresh)));
        if self.moved(at_boundary.as_ref()) {
            return Ok(Self {
                smaller,
                ..Self::new(self.since)
            });
        }
        // A millisecond before, so a row the Git host shows rounded up is read again, not skipped.
        Ok(match newest.map(|at| at.saturating_sub(1)) {
            Some(next) if self.since.is_none_or(|since| next > since) => Self {
                smaller,
                ..Self::new(Some(next))
            },
            _ => Self {
                since: self.since,
                skip: self.skip.saturating_add(read),
                last: last.or(self.last),
                smaller,
            },
        })
    }
}
