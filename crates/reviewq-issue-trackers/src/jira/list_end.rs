//! Where each of Jira's lists goes on after a page, and where it ends: the one rule every list
//! reader of Jira's client calls, for lists paged by offset and by token.

use std::hash::{DefaultHasher, Hash, Hasher};

use reviewq_core::Error;
use reviewq_utils::text::bounded_line;
use serde::{Deserialize, Serialize};

/// The longest next page token ReviewQ passes back to Jira.
const MAX_PAGE_TOKEN_BYTES: usize = 4096;
/// How many empty pages in a row a token list follows while Jira still sends a token. Past
/// them the route gives no more rows, as when Jira repeats a token.
const EMPTY_RUN: u16 = 100;

/// What one page of a Jira list says of the list after it.
pub(super) enum PageEnd<'a> {
    /// A page of a list paged by offset, asked from `start`, after which the place reaches
    /// `reached`, with Jira's `isLast` and `total` when it sent them.
    Offset {
        start: u32,
        reached: u32,
        empty: bool,
        is_last: Option<bool>,
        total: Option<u64>,
    },
    /// A page of comments: `received` rows from `start`, of Jira's `total`.
    Counted {
        start: u32,
        received: u32,
        total: u32,
    },
    /// A page of a list paged by token, with the token Jira sent for the next one and the
    /// tokens the route sent before.
    Token {
        next: Option<String>,
        empty: bool,
        trail: &'a mut TokenTrail,
    },
}

/// Where a Jira list goes on after a page.
pub(super) enum Next {
    /// The list ended.
    End,
    /// At the offset the reader's place reached.
    Offset,
    /// At the token Jira sent.
    Token(String),
    /// Jira repeated a token, or sent [`EMPTY_RUN`] empty pages in a row with one: the route
    /// gives no more rows, though Jira did not end it.
    Stopped,
}

/// The tokens one route of a token list sent, kept in constant room: Brent's cycle check holds
/// one token's hash and two counters, so a route that repeats any earlier token is seen within
/// twice the repeat's length, and a place stays the same size at any list size.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct TokenTrail {
    /// The hash of the token the check compares later ones with.
    saved: Option<u64>,
    /// How many tokens the check compares with `saved` before it saves a later one.
    power: u32,
    /// How many tokens came since `saved`.
    steps: u32,
    /// How many empty pages came in a row.
    empty: u16,
}

impl TokenTrail {
    /// Notes `token`, sent with a page that was `empty`: false when the route has stopped.
    fn goes_on(&mut self, token: &str, empty: bool) -> bool {
        let mut hasher = DefaultHasher::new();
        token.hash(&mut hasher);
        let hash = hasher.finish();
        if self.saved == Some(hash) {
            return false;
        }
        if self.steps == self.power {
            self.saved = Some(hash);
            self.power = self.power.saturating_mul(2).max(1);
            self.steps = 0;
        }
        self.steps = self.steps.saturating_add(1);
        self.empty = if empty {
            self.empty.saturating_add(1)
        } else {
            0
        };
        self.empty <= EMPTY_RUN
    }
}

/// Where the list goes on after `page`. An offset list ends where `isLast` is true, or where
/// it is absent and the page is empty, or where an empty page starts past `total`, or where an
/// empty page does not move the place. A comment list ends where the rows reach `total` or a
/// page brings none. A token list ends where Jira sends no token; an empty page with one is
/// followed. A token longer than ReviewQ passes back is `Unavailable`.
pub(super) fn next_piece(page: PageEnd<'_>) -> Result<Next, Error> {
    Ok(match page {
        PageEnd::Offset {
            start,
            reached,
            empty,
            is_last,
            total,
        } => {
            let ended = is_last.unwrap_or(empty)
                || empty
                    && (reached <= start || total.is_some_and(|total| u64::from(start) > total));
            if ended { Next::End } else { Next::Offset }
        }
        PageEnd::Counted {
            start,
            received,
            total,
        } => {
            if received > 0 && start.saturating_add(received) < total {
                Next::Offset
            } else {
                Next::End
            }
        }
        PageEnd::Token { next, empty, trail } => match next {
            None => Next::End,
            Some(token) if !bounded_line(&token, MAX_PAGE_TOKEN_BYTES) => {
                return Err(Error::Unavailable);
            }
            Some(token) if trail.goes_on(&token, empty) => Next::Token(token),
            Some(_) => Next::Stopped,
        },
    })
}
