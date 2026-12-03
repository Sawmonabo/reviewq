//! A page of a transcript: its visible items, each with its parts, and the positions of the
//! pages before and after it; the page read, from a cursor or around one item.

use reviewq_protocol::api::transcripts::{Direction, TranscriptToolState};
use reviewq_protocol::ids::{DeliveryId, InputId, RunId, SessionKey, TranscriptItemId, TurnId};
use reviewq_protocol::tools::deadlines::LONG;
use tokio::time::Instant;

use super::Transcripts;
use super::content::ContentReference;
use super::cursors::{Cursor, DEFAULT_JUMP_LIMIT, DEFAULT_PAGE_LIMIT, PAGE_CURSOR, parse};
use super::file::positions::Held;
use super::navigation::open_anchor;
use super::output::{self, InlineDisplay, Projection, Trim};
use super::positions::Lookback;
use super::questions::QuestionOutcome;
use super::session::TranscriptSession;
use super::source::{Bookmark, Position, SourceAnchor};
use crate::Error;
use crate::actor::Actor;
use crate::sessions::Question;

/// A page read: from a cursor, or around one item, at most `limit` items.
pub struct PageRequest {
    pub limit: Option<u16>,
    pub cursor: Option<String>,
    pub around_id: Option<String>,
    pub locator: Option<String>,
    pub direction: Option<Direction>,
}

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
    /// The tool results the read kept aside, and the calls its shown results answer.
    pub held: Held,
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

impl Transcripts<'_> {
    /// A page of the session's transcript on the wire, within `byte_limit`. A cursor that no
    /// longer matches the transcript gives its first page with `reset`.
    pub async fn page(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        query: PageRequest,
        byte_limit: usize,
        display: Option<&dyn InlineDisplay>,
    ) -> Result<Vec<u8>, Error> {
        let deadline = Instant::now() + LONG;
        let limit = query.limit.unwrap_or(DEFAULT_PAGE_LIMIT);
        if !(1..=100).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let around: Option<InputId> = query.around_id.as_deref().map(parse).transpose()?;
        if (around.is_some() && (query.cursor.is_some() || query.direction.is_some()))
            || (query.locator.is_some() && around.is_none())
        {
            return Err(Error::InvalidRequest);
        }
        let core = self.core;
        let cursor = query
            .cursor
            .as_deref()
            .map(|token| core.decode_cursor::<Cursor>(PAGE_CURSOR, token))
            .transpose()?;
        let requested_newer = query
            .direction
            .map(|value| matches!(value, Direction::Newer));
        let cursor_newer = cursor.as_ref().map(|cursor| {
            cursor
                .within
                .as_ref()
                .map_or(cursor.ascending, |within| within.forward)
        });
        if cursor.as_ref().is_some_and(|cursor| {
            cursor.run != run.as_str()
                || cursor.session != session.as_str()
                || cursor.limit != limit
                || cursor.byte_limit != byte_limit
                || requested_newer.is_some_and(|value| Some(value) != cursor_newer)
        }) {
            return Err(Error::CursorExpired);
        }
        let lead = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let projection = Projection {
            core,
            format: self
                .files()
                .format(lead.value.binding.identity().provider())?,
            run: &run,
            session: &session,
            display,
        };
        let newer = requested_newer.or(cursor_newer).unwrap_or(false);
        let first = Position {
            ascending: newer,
            ..Position::default()
        };
        let position = cursor
            .as_ref()
            .map(Cursor::position)
            .transpose()?
            .unwrap_or_else(|| first.clone());
        if let Some(around) = around {
            let opened = query
                .locator
                .as_deref()
                .map(|token| open_anchor(core, &run, &session, &around, token))
                .transpose()?;
            let (anchor, exact_turn) = match opened {
                Some((generation, bookmark, turn)) => (Some((generation, bookmark)), turn),
                None => (None, None),
            };
            // A marker jump needs the target and its immediate surroundings. Keep
            // adjacent-page cursors at the regular limit so scrolling refills normally.
            let jump_limit = if anchor.is_some() && query.limit.is_none() {
                DEFAULT_JUMP_LIMIT
            } else {
                limit
            };
            let current = around_page(
                self,
                lead.value.clone(),
                &around,
                anchor.clone(),
                jump_limit,
            )
            .await;
            let ((mut result, held), reset) = match current {
                Ok(current) => (current, false),
                Err(Error::CursorExpired) if anchor.is_some() && exact_turn.is_none() => (
                    around_page(self, lead.value.clone(), &around, None, jump_limit).await?,
                    true,
                ),
                Err(error) => return Err(error),
            };
            if let Some(turn) = exact_turn
                && !result.entries.iter().any(|entry| {
                    entry.id == around
                        && entry.turn.as_ref() == Some(&turn)
                        && entry
                            .parts
                            .iter()
                            .any(|part| matches!(&part.kind, VisiblePartKind::UserQuestion { .. }))
                })
            {
                return Err(Error::CursorExpired);
            }
            let lookback = self.fill(&lead.value, &mut result, held, deadline).await;
            self.bind_observed_turns(actor.clone(), lead.value, &mut result)
                .await?;
            return output::encode(
                &projection,
                lead.cursor,
                (limit, byte_limit),
                (result, &lookback),
                reset,
                Trim::Around(&around),
            );
        }
        let mut reset = false;
        let history = page_at(self, lead.value.clone(), position, limit).await;
        let (mut history, held) = match history {
            Ok(page)
                if cursor
                    .as_ref()
                    .is_none_or(|cursor| cursor.generation == page.0.generation) =>
            {
                page
            }
            Ok(_) | Err(Error::CursorExpired) if cursor.is_some() => {
                reset = true;
                page_at(self, lead.value.clone(), first, limit).await?
            }
            Err(error) => return Err(error),
            Ok(page) => page,
        };
        let lookback = self.fill(&lead.value, &mut history, held, deadline).await;
        self.bind_observed_turns(actor.clone(), lead.value, &mut history)
            .await?;
        output::encode(
            &projection,
            lead.cursor,
            (limit, byte_limit),
            (history, &lookback),
            reset,
            if newer {
                Trim::FromStart
            } else {
                Trim::FromEnd
            },
        )
    }

    /// Step 2 for the results the page's read kept aside: puts back those whose stored call
    /// proves them, in their entry's part order.
    async fn fill(
        &self,
        session: &TranscriptSession,
        page: &mut VisiblePage,
        held: Held,
        deadline: Instant,
    ) -> Lookback {
        let (shown, lookback) = self
            .restore(session, &page.generation, held, deadline)
            .await;
        for (start, part) in shown {
            if let Some(entry) = page.entries.iter_mut().find(|entry| {
                entry
                    .content
                    .as_ref()
                    .and_then(ContentReference::file)
                    .is_some_and(|file| file.position.offset == start)
            }) {
                let at = entry
                    .parts
                    .partition_point(|other| other.index < part.index);
                entry.parts.insert(at, part);
            }
        }
        lookback
    }

    /// Gives each user item the service delivered the turn it started, or checks the session
    /// is unchanged when the page has no such item.
    async fn bind_observed_turns(
        &self,
        actor: Actor,
        source: TranscriptSession,
        page: &mut VisiblePage,
    ) -> Result<(), Error> {
        let inputs = page
            .entries
            .iter()
            .filter(|item| item.kind == VisibleKind::User && item.turn.is_none())
            .map(|item| item.id.clone())
            .collect::<Vec<_>>();
        if inputs.is_empty() {
            let current = self
                .session(
                    actor,
                    source.target.run_id().clone(),
                    source.target.session_key().clone(),
                )
                .await?;
            if current.value != source {
                return Err(Error::CursorExpired);
            }
            return Ok(());
        }
        let known = self.user_turns(actor, source, inputs).await?;
        for item in &mut page.entries {
            if item.kind == VisibleKind::User && item.turn.is_none() {
                item.turn = known.get(&item.id).cloned();
            }
        }
        Ok(())
    }
}

/// A page from `position`: the agent's file first, then its live transcript.
pub(super) async fn page_at(
    transcripts: &Transcripts<'_>,
    session: TranscriptSession,
    position: Position,
    limit: u16,
) -> Result<(VisiblePage, Held), Error> {
    if let Some(page) = transcripts
        .files()
        .page(session.clone(), position.clone(), limit)
        .await?
    {
        return Ok(page);
    }
    let live = transcripts.live()?.ok_or(Error::Unavailable)?;
    Ok((live.page(session, position, limit).await?, Held::default()))
}

/// A page around one item, from the bookmark the caller holds when it holds one. A live
/// bookmark is honoured only while the session has no file.
async fn around_page(
    transcripts: &Transcripts<'_>,
    session: TranscriptSession,
    id: &InputId,
    anchor: Option<(String, Bookmark)>,
    limit: u16,
) -> Result<(VisiblePage, Held), Error> {
    // The agent's live reader names items by their visible identity.
    let item = TranscriptItemId::new(id.as_str()).map_err(|_| Error::Internal)?;
    if let Some((generation, Bookmark::Live(position))) = anchor.as_ref() {
        if transcripts
            .files()
            .head(session.clone(), None)
            .await?
            .is_some()
        {
            return Err(Error::CursorExpired);
        }
        let page = transcripts
            .live()?
            .ok_or(Error::Unavailable)?
            .around(
                session,
                item,
                Some((position.clone(), generation.clone())),
                limit,
            )
            .await?;
        return Ok((page, Held::default()));
    }
    let file = anchor
        .map(|(generation, bookmark)| {
            Ok::<_, Error>(SourceAnchor {
                generation,
                file: bookmark.into_file()?,
            })
        })
        .transpose()?;
    if let Some(result) = transcripts
        .files()
        .around(session.clone(), id.clone(), file.clone(), limit)
        .await?
    {
        return Ok(result);
    }
    if file.is_some() {
        return Err(Error::CursorExpired);
    }
    let page = transcripts
        .live()?
        .ok_or(Error::Unavailable)?
        .around(session, item, None, limit)
        .await?;
    Ok((page, Held::default()))
}
