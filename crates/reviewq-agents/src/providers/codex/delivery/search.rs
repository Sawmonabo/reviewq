//! The search of Codex's record of a conversation for the item that holds a written message's
//! delivery ID, at any distance: one read takes a bounded piece of it, and its place is kept
//! between reads in the message's `NextRead`.

use reviewq_core::Error;
use reviewq_core::sessions::{ArrivedInput, NextRead};
use reviewq_protocol::ids::{DeliveryId, TurnId};

use crate::providers::codex::Codex;
use crate::providers::codex::session::{Item, Turn, TurnState};

/// How many pages one read takes at most: turns of one each, or items of the known turn.
const PAGES_PER_READ: usize = 16;
/// How many items of the known turn one page holds.
const ITEMS_PER_PAGE: u16 = 64;

/// What one piece of the search found.
pub(super) enum Found {
    /// The item that holds the delivery ID.
    Item(ArrivedInput),
    /// All of what the search looks through was read without the item: the known turn's items
    /// after it ended, with whether it was interrupted, or every turn of the conversation.
    Absent { interrupted: bool },
    /// Not all of it is read yet; the search goes on at the place kept.
    Unfinished,
}

impl Codex {
    /// One piece of the search for `delivery`'s item in `thread`, going on from `next`, which it
    /// moves on: in the known `turn`, which holds the item if it arrived, else through every
    /// turn, newest first. `first_look` reads one page. A failed read leaves the place where it
    /// was, or, when the read went on from a kept place, starts the search afresh.
    pub(super) async fn search(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: Option<&TurnId>,
        first_look: bool,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        let pages = if first_look { 1 } else { PAGES_PER_READ };
        match turn {
            Some(turn) => self.search_turn(thread, delivery, turn, pages, next).await,
            None => self.search_turns(thread, delivery, pages, next).await,
        }
    }

    /// The known turn's items, oldest first, from the kept place. The turn's state is read
    /// first, so a read to the end of its items after it ended holds all of them. The place
    /// stays at the last page, which the next read takes again, as the running turn grows.
    async fn search_turn(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        turn: &TurnId,
        pages: usize,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        // A place kept for another turn, or for the search of every turn, starts afresh.
        if next.head.as_deref() != Some(turn.as_str()) {
            restart(next);
            next.head = Some(turn.to_string());
        }
        // Only the newest turn runs, so a known turn that is not the newest has ended.
        let mut newest = self.turns(thread, None, false, 1, false).await?;
        let ended = match newest.data.pop() {
            Some(row) if row.id == turn.as_str() => (row.status != TurnState::InProgress)
                .then_some(row.status == TurnState::Interrupted),
            Some(_) => Some(false),
            None => None,
        };
        let mut cursor = next.cursor.clone();
        for _ in 0..pages {
            let page = match self
                .item_page(thread, turn, true, cursor.as_deref(), None, ITEMS_PER_PAGE)
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    if cursor.is_some() {
                        restart(next);
                        next.head = Some(turn.to_string());
                    }
                    return Err(error);
                }
            };
            for entry in &page.data {
                if let Some(input) = holds(&entry.item, delivery, turn) {
                    return Ok(Found::Item(input));
                }
            }
            match page.next_cursor.filter(|_| !page.data.is_empty()) {
                Some(more) => {
                    cursor = Some(more);
                    next.cursor.clone_from(&cursor);
                }
                None => {
                    return Ok(match ended {
                        Some(interrupted) => Found::Absent { interrupted },
                        None => Found::Unfinished,
                    });
                }
            }
        }
        Ok(Found::Unfinished)
    }

    /// Every turn, newest first: the turns added since the newest one covered, down to it, and
    /// then on into older turns from the kept place, until the conversation's start. When more
    /// turns came than one read takes, the search starts again from the newest, so it covers
    /// every turn at any distance.
    async fn search_turns(
        &self,
        thread: &str,
        delivery: &DeliveryId,
        pages: usize,
        next: &mut NextRead,
    ) -> Result<Found, Error> {
        let mut left = pages;
        if let Some(head) = next.head.clone() {
            let (mut cursor, mut first) = (None::<String>, None);
            loop {
                if left == 0 {
                    restart(next);
                    next.head = first;
                    next.cursor = cursor;
                    return Ok(Found::Unfinished);
                }
                left -= 1;
                let mut page = self
                    .turns(thread, cursor.as_deref(), false, 1, true)
                    .await?;
                let Some(row) = page.data.pop() else {
                    break;
                };
                first.get_or_insert_with(|| row.id.clone());
                if let Some(input) = turn_holds(&row, delivery) {
                    return Ok(Found::Item(input));
                }
                if row.id == head {
                    break;
                }
                match page
                    .next_cursor
                    .filter(|more| Some(more) != cursor.as_ref())
                {
                    Some(more) => cursor = Some(more),
                    None => break,
                }
            }
            if first.is_some() {
                next.head = first;
            }
        }
        let mut cursor = next.cursor.clone();
        while !next.complete && left > 0 {
            left -= 1;
            let mut page = match self.turns(thread, cursor.as_deref(), false, 1, true).await {
                Ok(page) => page,
                Err(error) => {
                    if cursor.is_some() {
                        restart(next);
                    }
                    return Err(error);
                }
            };
            let Some(row) = page.data.pop() else {
                next.complete = true;
                break;
            };
            if next.head.is_none() {
                next.head = Some(row.id.clone());
            }
            if let Some(input) = turn_holds(&row, delivery) {
                return Ok(Found::Item(input));
            }
            match page
                .next_cursor
                .filter(|more| Some(more) != cursor.as_ref())
            {
                Some(more) => {
                    cursor = Some(more);
                    next.cursor.clone_from(&cursor);
                }
                None => {
                    next.complete = true;
                    next.cursor = None;
                }
            }
        }
        Ok(if next.complete {
            Found::Absent { interrupted: false }
        } else {
            Found::Unfinished
        })
    }
}

/// Starts the search afresh, keeping the error reply the reads follow.
fn restart(next: &mut NextRead) {
    *next = NextRead {
        reply: next.reply.take(),
        ..NextRead::default()
    };
}

/// Where `row` holds `delivery`'s item.
fn turn_holds(row: &Turn, delivery: &DeliveryId) -> Option<ArrivedInput> {
    let turn = row.id.parse().ok()?;
    row.items
        .iter()
        .find_map(|item| holds(item, delivery, &turn))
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
