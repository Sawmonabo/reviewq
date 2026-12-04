//! The search of Codex's record of a conversation for the item that holds a written step's
//! delivery ID. For a message, one read takes a bounded piece of it, and its place is kept
//! between reads in the message's `NextRead`. Turns are listed one at a time without their
//! items, and a turn's items are read a page at a time with the output of tool calls left out,
//! so no page carries a tool's output, however large. A launch's input can only be in the
//! conversation's first turn, so its search is one read of that turn, whatever the length.

use reviewq_core::Error;
use reviewq_core::sessions::{ArrivedInput, NextRead};
use reviewq_protocol::ids::{DeliveryId, TurnId};

use crate::providers::codex::Codex;
use crate::providers::codex::live_transcript::reads::ItemWindow;
use crate::providers::codex::session::{Item, Turn, TurnState};

/// How many pages one read takes at most: turns of one each, or items of one turn.
const PAGES_PER_READ: usize = 16;
/// How many items one page holds, until a reply too large for the connection halves it.
const ITEMS_PER_PAGE: u16 = 64;
/// How many of the first turn's items a launch's search reads: its input is the turn's first
/// item, and the rest allow for any item Codex records before it.
const FIRST_ITEMS: u16 = 8;

/// Where in Codex's record the search looks.
#[derive(Clone, Copy)]
pub(in crate::providers::codex) enum Searched {
    /// A message's: the known turn, else every turn since the write, newest first.
    Since,
    /// A launch's: the conversation's first turn, oldest first, in one read. The launch wrote
    /// into a conversation that held no turn, so no later turn holds its input.
    FirstTurn,
}

/// What one piece of the search found.
pub(super) enum Found {
    /// The item that holds the delivery ID.
    Item(ArrivedInput),
    /// All of what the search looks through was read without the item: the known turn's items
    /// after it ended, with whether it was interrupted, or every turn since the write.
    Absent { interrupted: bool },
    /// Not all of it is read yet; the search goes on at the place kept.
    Unfinished,
}

/// What a read of one turn's items gave.
enum Items {
    Holds(ArrivedInput),
    /// Every item was read, without the one that holds the delivery ID.
    Without,
    /// Codex refused the turn from its first item: it does not hold it.
    Gone,
    /// The read's pages ran out first; the place is kept.
    Partial,
    /// A single item at the place was too large for the connection. ReviewQ's input is far
    /// smaller, so it is not that item, and the turn is not read past it for this message.
    Stuck,
}

impl Codex {
    /// One piece of the search for `delivery`'s item in `thread`, going on from `next`, which it
    /// moves on: in the known `turn`, which holds the item if it arrived, else through every
    /// turn since the write at `written_at_ms`, newest first. `first_look` reads one page.
    pub(super) async fn search(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: Option<&TurnId>,
        written_at_ms: Option<i64>,
        first_look: bool,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        let mut left = if first_look { 1 } else { PAGES_PER_READ };
        match turn {
            Some(turn) => {
                self.search_turn(thread, delivery, turn, &mut left, next)
                    .await
            }
            None => {
                self.search_turns(thread, delivery, written_at_ms, &mut left, next)
                    .await
            }
        }
    }

    /// A launch's search: the conversation's first turn, and whether it holds `delivery`'s
    /// input, from one header and one page of its first items, oldest first, however many turns
    /// came after it. The input is absent once that turn ended without it, or once the first
    /// turn is not the `turn` Codex's reply named. A conversation with no turn yet holds it
    /// nowhere, unless Codex's reply named a turn its record does not show yet.
    pub(super) async fn search_first_turn(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: Option<&TurnId>,
    ) -> Result<Found, Error> {
        let Some((first, input)) = self.first_turn_input(thread, delivery).await? else {
            return Ok(match turn {
                Some(_) => Found::Unfinished,
                None => Found::Absent { interrupted: false },
            });
        };
        Ok(match input {
            Some(input) => Found::Item(input),
            None if turn.is_some_and(|turn| turn.as_str() != first.id) => {
                Found::Absent { interrupted: false }
            }
            None if first.status == TurnState::InProgress => Found::Unfinished,
            None => Found::Absent {
                interrupted: first.status == TurnState::Interrupted,
            },
        })
    }

    /// The conversation's first turn, as its header shows it, with `delivery`'s input when the
    /// turn's first items hold it; `None` when the conversation holds no turn. One header and
    /// one page of items, with the output of tool calls left out. A page too large for the
    /// connection is asked again as the turn's first item alone, which is the launch's input
    /// when the turn holds it, far smaller than the limit; a first item too large is not it.
    pub(in crate::providers::codex) async fn first_turn_input(
        &self,
        thread: &str,
        delivery: &DeliveryId,
    ) -> Result<Option<(Turn, Option<ArrivedInput>)>, Error> {
        let Some(first) = self.turns(thread, None, true, 1, false).await?.data.pop() else {
            return Ok(None);
        };
        let turn: TurnId = first.id.parse().map_err(|_| Error::Unavailable)?;
        let window = |limit, defer| ItemWindow {
            forward: true,
            cursor: None,
            anchor: None,
            limit,
            defer,
            decisive: true,
        };
        let turn = &turn;
        let page = |limit| async move {
            match self
                .read_item_window(thread, turn, window(limit, true))
                .await
            {
                Err(Error::NotFound) => {
                    self.read_item_window(thread, turn, window(limit, false))
                        .await
                }
                read => read,
            }
        };
        let page = match page(FIRST_ITEMS).await {
            Err(Error::PayloadTooLarge) => match page(1).await {
                Err(Error::PayloadTooLarge) => return Ok(Some((first, None))),
                read => read,
            },
            read => read,
        }?;
        let input = page
            .data
            .iter()
            .find_map(|entry| holds(&entry.item, delivery, turn));
        Ok(Some((first, input)))
    }

    /// The known turn's items, oldest first, from the kept place. The turn's state is read
    /// first, so a read to the end of its items after it ended holds all of them. The place
    /// stays at the last page, which the next read takes again, as the running turn grows. A
    /// turn that is not running and that Codex refuses is one it no longer holds, as after a
    /// rollback: the item is absent.
    async fn search_turn(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: &TurnId,
        left: &mut usize,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        if next.part.as_deref() != Some(turn.as_str()) {
            restart(next);
            next.part = Some(turn.to_string());
        }
        // Only the newest turn runs, so a known turn that is not the newest has ended.
        let mut newest = self.turns(thread, None, false, 1, false).await?;
        let (ended, runs) = match newest.data.pop() {
            Some(row) if row.id == turn.as_str() => (
                (row.status != TurnState::InProgress)
                    .then_some(row.status == TurnState::Interrupted),
                row.status == TurnState::InProgress,
            ),
            Some(_) => (Some(false), false),
            None => (None, false),
        };
        Ok(
            match self
                .turn_items(
                    thread,
                    turn,
                    delivery,
                    &mut next.items,
                    &mut next.page,
                    left,
                )
                .await?
            {
                Items::Holds(input) => Found::Item(input),
                Items::Without | Items::Stuck => match ended {
                    Some(interrupted) => Found::Absent { interrupted },
                    None => Found::Unfinished,
                },
                Items::Gone if !runs => Found::Absent { interrupted: false },
                Items::Gone | Items::Partial => Found::Unfinished,
            },
        )
    }

    /// Every turn since the write, newest first, down to the first that ended before it: only
    /// one turn runs at a time, so it and every older turn ended before the message was
    /// written. Without a write time the walk goes on to the conversation's start. Once a walk
    /// reached its end, a later read walks only the turns that came since, down to the newest
    /// it covered; one that runs out of pages first becomes a walk of its own.
    async fn search_turns(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        written_at_ms: Option<i64>,
        left: &mut usize,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        let since = next.complete;
        let floor = since.then(|| next.head.clone()).flatten();
        let mut walk = next.clone();
        if since {
            restart(&mut walk);
        }
        let walked = self
            .walk(
                thread,
                delivery,
                written_at_ms,
                floor.as_deref(),
                left,
                &mut walk,
            )
            .await;
        match &walked {
            Ok(Found::Absent { .. }) => {
                let head = walk.head.take().or(floor);
                restart(next);
                next.head = head;
                next.complete = true;
            }
            Ok(Found::Item(_) | Found::Unfinished) => *next = walk,
            // A walk of the turns since that read none keeps the walk that reached its end.
            Err(_) if !since || walk.head.is_some() => *next = walk,
            Err(_) => {}
        }
        walked
    }

    /// The walk of `search_turns` from `walk`, which it moves on: the turn being read, then each
    /// older turn, until `floor`, a turn that ended before `written_at_ms`, or the start.
    async fn walk(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        written_at_ms: Option<i64>,
        floor: Option<&str>,
        left: &mut usize,
        walk: &mut NextRead,
    ) -> Result<Found, Error> {
        loop {
            if let Some(part) = walk.part.clone() {
                let items = match part.parse::<TurnId>() {
                    Ok(turn) => {
                        self.turn_items(
                            thread,
                            &turn,
                            delivery,
                            &mut walk.items,
                            &mut walk.page,
                            left,
                        )
                        .await?
                    }
                    Err(_) => Items::Without,
                };
                match items {
                    Items::Holds(input) => return Ok(Found::Item(input)),
                    Items::Without | Items::Gone | Items::Stuck => {
                        walk.part = None;
                        walk.items = None;
                        walk.page = None;
                    }
                    Items::Partial => return Ok(Found::Unfinished),
                }
            }
            // Past the first turn, no place to go on from is the conversation's start.
            if walk.head.is_some() && walk.cursor.is_none() {
                return Ok(Found::Absent { interrupted: false });
            }
            if *left == 0 {
                return Ok(Found::Unfinished);
            }
            *left -= 1;
            let mut page = match self
                .turns(thread, walk.cursor.as_deref(), false, 1, false)
                .await
            {
                Ok(page) => page,
                // A place Codex refuses starts the walk afresh.
                Err(Error::NotFound) if walk.cursor.is_some() => {
                    restart(walk);
                    return Err(Error::NotFound);
                }
                Err(error) => return Err(error),
            };
            let Some(row) = page.data.pop() else {
                return Ok(Found::Absent { interrupted: false });
            };
            walk.head.get_or_insert_with(|| row.id.clone());
            if floor == Some(row.id.as_str()) || ended_before(&row, written_at_ms) {
                return Ok(Found::Absent { interrupted: false });
            }
            walk.cursor = page
                .next_cursor
                .filter(|more| Some(more) != walk.cursor.as_ref());
            walk.part = Some(row.id);
            walk.items = None;
            walk.page = None;
        }
    }

    /// `turn`'s items, oldest first, from `items`, which it moves on, at most `left` pages of
    /// `page` items, which a reply too large for the connection halves for the next read, down
    /// to one item, and then to none: the turn is stuck there.
    /// Each page leaves the output of tool calls out. A refusal of that page is decided by the
    /// same page with the output, so a Codex that refuses to leave it out still reads, and only
    /// a refusal of the plain page says Codex does not hold the turn. A place Codex refuses
    /// reads the turn again from its first item at the next read.
    async fn turn_items(
        &self,
        thread: &str,
        turn: &TurnId,
        delivery: &DeliveryId,
        items: &mut Option<String>,
        page: &mut Option<u16>,
        left: &mut usize,
    ) -> Result<Items, Error> {
        loop {
            let limit = page.unwrap_or(ITEMS_PER_PAGE);
            if limit == 0 {
                return Ok(Items::Stuck);
            }
            if *left == 0 {
                return Ok(Items::Partial);
            }
            *left -= 1;
            let window = |defer| ItemWindow {
                forward: true,
                cursor: items.as_deref(),
                anchor: None,
                limit,
                defer,
                decisive: true,
            };
            let read = match self.read_item_window(thread, turn, window(true)).await {
                Err(Error::NotFound) => self.read_item_window(thread, turn, window(false)).await,
                read => read,
            };
            let found = match read {
                Ok(found) => found,
                Err(Error::NotFound) if items.is_none() => return Ok(Items::Gone),
                Err(Error::NotFound) => {
                    *items = None;
                    return Err(Error::NotFound);
                }
                Err(Error::PayloadTooLarge) => {
                    *page = Some(limit / 2);
                    return Err(Error::PayloadTooLarge);
                }
                Err(error) => return Err(error),
            };
            for entry in &found.data {
                if let Some(input) = holds(&entry.item, delivery, turn) {
                    return Ok(Items::Holds(input));
                }
            }
            match found.next_cursor.filter(|_| !found.data.is_empty()) {
                Some(more) => *items = Some(more),
                None => return Ok(Items::Without),
            }
        }
    }
}

/// Starts the search afresh, keeping the error reply the reads follow.
fn restart(next: &mut NextRead) {
    *next = NextRead {
        reply: next.reply.take(),
        ..NextRead::default()
    };
}

/// Whether `row` ended before the write at `written_at_ms`. Codex gives the end in whole
/// seconds, so it counts only when the whole second ended before the write.
fn ended_before(row: &Turn, written_at_ms: Option<i64>) -> bool {
    matches!(
        (row.completed_at, written_at_ms),
        (Some(end), Some(written)) if end.saturating_add(1).saturating_mul(1000) <= written
    )
}

/// Where `item` of `turn` is the one that holds `delivery`.
fn holds(item: &Item, delivery: &DeliveryId, turn: &TurnId) -> Option<ArrivedInput> {
    match item {
        Item::UserMessage { id, client_id, .. }
            if client_id.as_deref() == Some(delivery.as_str()) =>
        {
            Some(ArrivedInput {
                turn_id: turn.clone(),
                entry_id: id.parse().ok(),
            })
        }
        _ => None,
    }
}
