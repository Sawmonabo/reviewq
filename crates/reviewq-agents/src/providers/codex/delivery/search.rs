//! The search of Codex's record of a conversation for the item that holds a written step's
//! delivery ID. For a message, one read takes a bounded piece of it, and its place is kept
//! between reads in the message's `NextRead`. Turns are listed one at a time without their
//! items, and a turn's items are read a page at a time with the output of tool calls left out,
//! so no page carries a tool's output, however large. A single item too large for the
//! connection is read past from the turn's end. A launch's input can only be in the
//! conversation's first turn, so its search is one read of that turn, whatever the length.

use reviewq_core::Error;
use reviewq_core::sessions::{ArrivedInput, NextRead};
use reviewq_protocol::ids::{DeliveryId, TurnId};

use crate::providers::codex::Codex;
use crate::providers::codex::live_transcript::reads::{ItemPage, ItemWindow};
use crate::providers::codex::session::{Item, Turn, TurnState};

/// How many pages one read takes at most: turns of one each, or items of one turn.
const PAGES_PER_READ: usize = 16;
/// How many items one page holds, until a reply too large for the connection halves it.
const ITEMS_PER_PAGE: u16 = 64;
/// How many of the first turn's items a launch's search reads: its input is the turn's first
/// item, and the rest allow for any item Codex records before it.
const FIRST_ITEMS: u16 = 8;
/// What the kept place says of a turn after its ID, past a line break, which no turn ID holds.
/// In `part`: the turn's items are read from its end backward, since one going forward was too
/// large for the connection.
const FROM_END: &str = "\nfrom-end";
/// In `part`: going both ways, the read of the turn's items stopped at an item too large for
/// the connection, so what lies between those items is not read. In `head`: a turn the walk
/// covered is such a turn.
const UNREADABLE: &str = "\nunreadable";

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
    /// The same, except for items too large for the connection and any between them, which
    /// were not read: nothing proves the item is absent.
    Unproved { interrupted: bool },
    /// Not all of it is read yet; the search goes on at the place kept.
    Unfinished,
}

/// What a read of one turn's items gave.
enum Items {
    Holds(ArrivedInput),
    /// Every item was read, without the one that holds the delivery ID.
    Without,
    /// Codex refused the turn, which has ended, from its first item or from its end: it does
    /// not hold it.
    Gone,
    /// The read's pages ran out first, or the running turn waits at an item too large for the
    /// connection or at a refusal; the place is kept.
    Partial,
    /// Every item was read without the one that holds the delivery ID, except, going both
    /// ways, an item too large for the connection and any between it and the other.
    Unreadable,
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
        let turn = &turn;
        let page = |limit| self.turn_page(thread, turn, true, None, limit);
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

    /// One page of at most `limit` of `turn`'s items from `cursor`, oldest first when `forward`
    /// and from the turn's end backward otherwise, with the
    /// output of tool calls left out. A refusal of that page is decided by the same page with
    /// the output, so a Codex that refuses to leave it out still reads, and only a refusal of the
    /// plain page, `NotFound`, says Codex does not hold the turn, or not the place.
    pub(in crate::providers::codex) async fn turn_page(
        &self,
        thread: &str,
        turn: &TurnId,
        forward: bool,
        cursor: Option<&str>,
        limit: u16,
    ) -> Result<ItemPage, Error> {
        let window = |defer| ItemWindow {
            forward,
            cursor,
            anchor: None,
            limit,
            defer,
            decisive: true,
        };
        match self.read_item_window(thread, turn, window(true)).await {
            Err(Error::NotFound) => self.read_item_window(thread, turn, window(false)).await,
            read => read,
        }
    }

    /// The known turn's items, oldest first, from the kept place. The turn's state is read
    /// first, so a read to the end of its items after it ended holds all of them. The place
    /// stays at the last page, which the next read takes again, as the running turn grows. A
    /// turn that is not running and that Codex refuses is one it no longer holds, as after a
    /// rollback: the item is absent. A turn with items too large to read is not proved.
    async fn search_turn(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: &TurnId,
        left: &mut usize,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        if next.part.as_deref().map(turn_of) != Some(turn.as_str()) {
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
                .turn_items(thread, turn, delivery, Some(runs), next, left)
                .await?
            {
                Items::Holds(input) => Found::Item(input),
                Items::Without => match ended {
                    Some(interrupted) => Found::Absent { interrupted },
                    None => Found::Unfinished,
                },
                Items::Unreadable => Found::Unproved {
                    interrupted: ended.unwrap_or(false),
                },
                Items::Gone => Found::Absent { interrupted: false },
                Items::Partial => Found::Unfinished,
            },
        )
    }

    /// Every turn since the write, newest first, down to the first that ended before it: only
    /// one turn runs at a time, so it and every older turn ended before the message was
    /// written. Without a write time the walk goes on to the conversation's start. Once a walk
    /// reached its end, a later read walks only the turns that came since, down to the newest
    /// it covered; one that runs out of pages first becomes a walk of its own. A walk that
    /// covered a turn with items too large to read hands that on to the walks after it, and
    /// does not prove the item absent.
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
        let unreadable = floor
            .as_deref()
            .is_some_and(|head| head.ends_with(UNREADABLE));
        let mut walk = next.clone();
        if since {
            restart(&mut walk);
        }
        let walked = self
            .walk(
                thread,
                delivery,
                written_at_ms,
                floor.as_deref().map(turn_of),
                left,
                &mut walk,
            )
            .await;
        if unreadable && let Some(head) = &mut walk.head {
            set_mark(head, UNREADABLE);
        }
        match &walked {
            Ok(Found::Absent { .. }) => {
                let head = walk.head.take().or(floor);
                restart(next);
                next.head = head;
                next.complete = true;
            }
            Ok(_) => *next = walk,
            // A walk of the turns since that read none keeps the walk that reached its end.
            Err(_) if !since || walk.head.is_some() => *next = walk,
            Err(_) => {}
        }
        match walked {
            Ok(Found::Absent { interrupted })
                if next
                    .head
                    .as_deref()
                    .is_some_and(|head| head.ends_with(UNREADABLE)) =>
            {
                Ok(Found::Unproved { interrupted })
            }
            walked => walked,
        }
    }

    /// The walk of `search_turns` from `walk`, which it moves on: the turn being read, then each
    /// older turn, until `floor`, a turn that ended before `written_at_ms`, or the start. A
    /// turn with items too large to read marks the walk's head, which it names before any turn
    /// it reads.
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
                let items = match turn_of(&part).parse::<TurnId>() {
                    Ok(turn) => {
                        // Only the newest turn runs, and a turn below the walk's head is not it.
                        let runs = match walk.head.as_deref() {
                            Some(head) if turn_of(head) != turn.as_str() => Some(false),
                            _ => None,
                        };
                        self.turn_items(thread, &turn, delivery, runs, walk, left)
                            .await?
                    }
                    Err(_) => Items::Without,
                };
                match items {
                    Items::Holds(input) => return Ok(Found::Item(input)),
                    Items::Partial => return Ok(Found::Unfinished),
                    Items::Unreadable => {
                        if let Some(head) = &mut walk.head {
                            set_mark(head, UNREADABLE);
                        }
                    }
                    Items::Without | Items::Gone => {}
                }
                walk.part = None;
                walk.items = None;
                walk.page = None;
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

    /// `turn`'s items from the place kept in `place`'s `part`, `items` and `page`, which it
    /// moves on, at most `left` pages. They are read oldest first in pages of `page` items, which
    /// a reply too large for the connection halves for the next read. When a single item is,
    /// the read goes on from the turn's end backward, halving the same way, once the turn has
    /// ended: while it runs, more items may still come after that item, so the read waits there.
    /// Once a single item going backward is too large as well, the turn is unreadable, for good
    /// and with no further request: between those two items nothing is read. ReviewQ's input is
    /// not such an item: its text and quote are at most 48,000 bytes each, at most seven bytes a
    /// byte once escaped twice, about 0.7 MB, a third of `FRAME_LIMIT`. `runs` says whether the
    /// turn runs, when the caller knows; else the newest turn's header tells, read when needed.
    /// Each page is a `turn_page`. When Codex refuses the page at the turn's first item or its
    /// end, the turn is gone once it has ended, and read again while it runs. A place Codex
    /// refuses reads the turn again from where that direction starts at the next read.
    async fn turn_items(
        &self,
        thread: &str,
        turn: &TurnId,
        delivery: &DeliveryId,
        mut runs: Option<bool>,
        place: &mut NextRead,
        left: &mut usize,
    ) -> Result<Items, Error> {
        loop {
            let kept = place.part.as_deref().unwrap_or_default();
            if kept.ends_with(UNREADABLE) {
                return Ok(Items::Unreadable);
            }
            let from_end = kept.ends_with(FROM_END);
            let limit = place.page.unwrap_or(ITEMS_PER_PAGE);
            if limit == 0 {
                if from_end {
                    mark_part(place, UNREADABLE);
                    return Ok(Items::Unreadable);
                }
                if self.turn_runs(thread, turn, &mut runs).await? {
                    return Ok(Items::Partial);
                }
                mark_part(place, FROM_END);
                continue;
            }
            if *left == 0 {
                return Ok(Items::Partial);
            }
            *left -= 1;
            let read = self
                .turn_page(thread, turn, !from_end, place.items.as_deref(), limit)
                .await;
            let found = match read {
                Ok(found) => found,
                Err(Error::NotFound) if place.items.is_none() => {
                    return Ok(if self.turn_runs(thread, turn, &mut runs).await? {
                        Items::Partial
                    } else {
                        Items::Gone
                    });
                }
                Err(Error::NotFound) => {
                    place.items = None;
                    return Err(Error::NotFound);
                }
                Err(Error::PayloadTooLarge) => {
                    place.page = Some(limit / 2);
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
                Some(more) => place.items = Some(more),
                None => return Ok(Items::Without),
            }
        }
    }

    /// Whether `turn` runs: as `known` says, else from the newest turn's header, which it keeps
    /// in `known`. Only the newest turn runs.
    async fn turn_runs(
        &self,
        thread: &str,
        turn: &TurnId,
        known: &mut Option<bool>,
    ) -> Result<bool, Error> {
        if let Some(runs) = *known {
            return Ok(runs);
        }
        let mut newest = self.turns(thread, None, false, 1, false).await?;
        let runs = newest
            .data
            .pop()
            .is_some_and(|row| row.id == turn.as_str() && row.status == TurnState::InProgress);
        *known = Some(runs);
        Ok(runs)
    }
}

/// Starts the search afresh, keeping the error reply the reads follow.
fn restart(next: &mut NextRead) {
    *next = NextRead {
        reply: next.reply.take(),
        ..NextRead::default()
    };
}

/// Marks the turn `place` reads with `mark`, and reads it afresh from where `mark` says.
fn mark_part(place: &mut NextRead, mark: &str) {
    if let Some(part) = &mut place.part {
        set_mark(part, mark);
    }
    place.items = None;
    place.page = None;
}

/// Puts `mark` after the turn ID `kept` names, in place of any mark it had.
fn set_mark(kept: &mut String, mark: &str) {
    kept.truncate(turn_of(kept).len());
    kept.push_str(mark);
}

/// The turn ID a kept `part` or `head` names, without its mark.
fn turn_of(kept: &str) -> &str {
    kept.split_once('\n').map_or(kept, |(turn, _)| turn)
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
