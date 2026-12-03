//! Moving between the prompts of a transcript: the overview of prompt groups and the
//! previews of one group, and the locator of one item a page read opens.

use reviewq_protocol::api::transcripts::navigation::{
    self as wire, NavigationPage, TranscriptNavigation,
};
use reviewq_protocol::api::transcripts::{TranscriptAvailability, TranscriptText};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{
    InputId, RunId, SessionKey, TranscriptCursor, TranscriptGeneration, TranscriptItemId, TurnId,
};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;

use super::Transcripts;
use super::cursors::{
    self, AROUND_CURSOR, ItemLocator, MAX_ENVELOPE, OVERVIEW_CURSOR, OverviewCursor,
    PREVIEWS_CURSOR, PromptCursor, parse,
};
use super::overview::PromptOverviewCheckpoint;
use super::session::TranscriptSession;
use super::source::{Bookmark, SourceAnchor};
use crate::actor::Actor;
use crate::{Core, Error};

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

/// A navigation read: the overview from its start or from an overview cursor, or the
/// previews of one group from its cursor.
pub struct NavigationRequest {
    pub cursor: Option<String>,
    pub overview_cursor: Option<String>,
    pub max_groups: Option<u16>,
    pub limit: Option<u16>,
}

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

impl Transcripts<'_> {
    /// The overview of the session's prompt groups, or the previews of one group, on the wire.
    pub async fn navigation(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        query: NavigationRequest,
    ) -> Result<Vec<u8>, Error> {
        let source = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let core = self.core;
        let mut groups = query.max_groups.unwrap_or(32);
        let nav = if let Some(token) = query.overview_cursor {
            if query.cursor.is_some() || query.max_groups.is_some() || query.limit.is_some() {
                return Err(Error::InvalidRequest);
            }
            let cursor: OverviewCursor = core.decode_cursor(OVERVIEW_CURSOR, &token)?;
            if cursor.run != run.as_str()
                || cursor.session != session.as_str()
                || !(1..=64).contains(&cursor.groups)
            {
                return Err(Error::CursorExpired);
            }
            groups = cursor.groups;
            NavigationQuery::Overview {
                groups,
                start: Some((
                    PromptPosition {
                        next_ordinal: cursor.next_ordinal,
                        bookmark: cursor.point.open()?,
                    },
                    cursor.generation,
                )),
            }
        } else if let Some(token) = query.cursor {
            if query.max_groups.is_some() || !(1..=50).contains(&query.limit.unwrap_or(30)) {
                return Err(Error::InvalidRequest);
            }
            let cursor: PromptCursor = core.decode_cursor(PREVIEWS_CURSOR, &token)?;
            if cursor.run != run.as_str() || cursor.session != session.as_str() {
                return Err(Error::CursorExpired);
            }
            NavigationQuery::Previews {
                start: PromptPosition {
                    next_ordinal: cursor.next_ordinal,
                    bookmark: cursor.point.open()?,
                },
                first: cursor.wanted,
                limit: query.limit.unwrap_or(30),
                generation: cursor.generation,
            }
        } else {
            if query.limit.is_some() || !(1..=64).contains(&groups) {
                return Err(Error::InvalidRequest);
            }
            NavigationQuery::Overview {
                groups,
                start: None,
            }
        };
        let (result, reset) = match self.live_navigation(&source.value, nav).await {
            Ok(result) => (result, false),
            Err(Error::CursorExpired) => (
                self.live_navigation(
                    &source.value,
                    NavigationQuery::Overview {
                        groups,
                        start: None,
                    },
                )
                .await?,
                true,
            ),
            Err(error) => return Err(error),
        };
        if self
            .session(actor, run.clone(), session.clone())
            .await?
            .value
            != source.value
        {
            return Err(Error::CursorExpired);
        }
        let make_cursor = |generation: &str, wanted, position: &PromptPosition| {
            let value = PromptCursor {
                run: run.to_string(),
                session: session.to_string(),
                generation: generation.to_owned(),
                next_ordinal: position.next_ordinal,
                wanted,
                point: cursors::Bookmark::from_bookmark(
                    &position.bookmark,
                    &run,
                    &session,
                    generation,
                ),
            };
            cursors::seal(core, PREVIEWS_CURSOR, &value)
        };
        let encode =
            |generation: &str, complete: bool, page: NavigationPage| -> Result<Vec<u8>, Error> {
                let response = Success {
                    data: TranscriptNavigation {
                        run_id: run.clone(),
                        session_key: session.clone(),
                        generation: TranscriptGeneration::new(generation)
                            .map_err(|_| Error::Internal)?,
                        availability: TranscriptAvailability::Available,
                        reset,
                        complete,
                        page,
                    },
                    cursor: source.cursor,
                };
                serde_json::to_vec(&response).map_err(|_| Error::Internal)
            };
        let bytes = match result {
            Navigation::Overview {
                generation,
                total,
                complete,
                groups: windows,
                next,
                ..
            } => {
                let next_window_cursor = next
                    .map(|position| {
                        let cursor = OverviewCursor {
                            run: run.to_string(),
                            session: session.to_string(),
                            generation: generation.clone(),
                            groups,
                            next_ordinal: position.next_ordinal,
                            point: cursors::Bookmark::from_bookmark(
                                &position.bookmark,
                                &run,
                                &session,
                                &generation,
                            ),
                        };
                        cursors::seal(core, OVERVIEW_CURSOR, &cursor)
                    })
                    .transpose()?;
                let groups = windows
                    .into_iter()
                    .map(|group| {
                        Ok(wire::PromptGroup {
                            first: valid_count(group.first)?,
                            last: valid_count(group.last)?,
                            cursor: make_cursor(&generation, group.first, &group.start)?,
                        })
                    })
                    .collect::<Result<_, Error>>()?;
                encode(
                    &generation,
                    complete,
                    NavigationPage::Overview {
                        total: valid_count(total)?,
                        groups,
                        next_window_cursor,
                    },
                )?
            }
            Navigation::Previews {
                generation,
                complete,
                items,
                next,
            } => {
                let mut count = items.len();
                loop {
                    let views = items
                        .iter()
                        .take(count)
                        .map(|item| {
                            let locator = ItemLocator {
                                run: run.to_string(),
                                session: session.to_string(),
                                generation: generation.clone(),
                                entry: item.entry.to_string(),
                                exact_turn: None,
                                point: cursors::Bookmark::from_bookmark(
                                    &item.anchor,
                                    &run,
                                    &session,
                                    &generation,
                                ),
                            };
                            Ok(wire::PromptPreview {
                                ordinal: valid_count(item.ordinal)?,
                                entry_id: TranscriptItemId::new(item.entry.as_str())
                                    .map_err(|_| Error::Internal)?,
                                timestamp: item.at_ms.and_then(Timestamp::from_unix_milliseconds),
                                text: TranscriptText::new(item.text.as_str())
                                    .ok_or(Error::Internal)?,
                                locator: cursors::seal(core, AROUND_CURSOR, &locator)?,
                            })
                        })
                        .collect::<Result<_, Error>>()?;
                    let continuation = if count < items.len() {
                        Some(&items[count - 1].after)
                    } else {
                        next.as_ref()
                    };
                    let next_cursor = continuation
                        .map(|position| make_cursor(&generation, position.next_ordinal, position))
                        .transpose()?;
                    let encoded = encode(
                        &generation,
                        complete && continuation.is_none(),
                        NavigationPage::Previews {
                            items: views,
                            next_cursor,
                        },
                    )?;
                    if encoded.len() <= MAX_ENVELOPE || count <= 1 {
                        break encoded;
                    }
                    count = count.div_ceil(2);
                }
            }
        };
        if bytes.len() > MAX_ENVELOPE {
            return Err(Error::PayloadTooLarge);
        }
        Ok(bytes)
    }

    /// The navigation read from the agent's file, through and into the stored overview
    /// checkpoint, or else from the agent's live transcript.
    async fn live_navigation(
        &self,
        source: &TranscriptSession,
        query: NavigationQuery,
    ) -> Result<Navigation, Error> {
        let window = match &query {
            NavigationQuery::Overview {
                groups: 32,
                start: None,
            } => Some((0, 1, None, None)),
            NavigationQuery::Overview {
                groups: 32,
                start: Some((start, generation)),
            } => match &start.bookmark {
                Bookmark::File(point) => Some((
                    point.offset,
                    start.next_ordinal,
                    Some(point.clone()),
                    Some(generation.as_str()),
                )),
                Bookmark::Live(_) => None,
            },
            _ => None,
        };
        let _build = if window.is_some() {
            Some(
                self.core
                    .0
                    .transcripts
                    .watchers
                    .claim_overview(source)
                    .await?,
            )
        } else {
            None
        };
        let prior = if let Some((offset, _, _, _)) = window.as_ref() {
            self.overview(source.clone(), *offset).await?
        } else {
            None
        };
        if let (Some((_, first, point, generation)), Some(checkpoint)) = (&window, &prior)
            && checkpoint.first_ordinal == *first
            && generation.is_none_or(|generation| generation == checkpoint.anchor.generation)
        {
            match self
                .files()
                .extend_overview(source.clone(), checkpoint.clone(), point.clone())
                .await
            {
                Ok(Some(updated)) => {
                    if updated.anchor != checkpoint.anchor {
                        self.remember_overview(
                            source.clone(),
                            Some(checkpoint.anchor.clone()),
                            updated.clone(),
                        )
                        .await?;
                    }
                    return Ok(updated.navigation());
                }
                Ok(None) | Err(Error::CursorExpired) => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(result) = self
            .files()
            .navigation(source.clone(), query.clone())
            .await?
        {
            if let (
                Some((start_offset, first_ordinal, pinned, _)),
                Navigation::Overview {
                    source: Some(anchor),
                    total,
                    groups,
                    next,
                    ..
                },
            ) = (window, &result)
                && !prior.as_ref().is_some_and(|saved| {
                    pinned.is_some()
                        && saved.anchor.generation == anchor.generation
                        && saved.anchor.file.high_water > anchor.file.high_water
                })
            {
                self.remember_overview(
                    source.clone(),
                    prior.map(|saved| saved.anchor),
                    PromptOverviewCheckpoint {
                        start_offset,
                        first_ordinal,
                        anchor: anchor.clone(),
                        total: *total,
                        groups: groups.clone(),
                        next: next.clone(),
                    },
                )
                .await?;
            }
            return Ok(result);
        }
        self.live()?
            .ok_or(Error::Unavailable)?
            .navigation(source.clone(), query)
            .await
    }
}

/// The sealed locator of one item, for a page read around it.
pub fn item_reference(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    generation: &str,
    id: &InputId,
    point: &Bookmark,
    exact_turn: Option<&TurnId>,
) -> Result<TranscriptCursor, Error> {
    let locator = ItemLocator {
        run: run.to_string(),
        session: session.to_string(),
        generation: generation.to_owned(),
        entry: id.to_string(),
        exact_turn: exact_turn.map(ToString::to_string),
        point: cursors::Bookmark::from_bookmark(point, run, session, generation),
    };
    cursors::seal(core, AROUND_CURSOR, &locator)
}

/// The generation, bookmark and exact turn a sealed item locator holds, for `entry`.
pub(super) fn open_anchor(
    core: &Core,
    run: &RunId,
    session: &SessionKey,
    entry: &InputId,
    token: &str,
) -> Result<(String, Bookmark, Option<TurnId>), Error> {
    let locator: ItemLocator = core.decode_cursor(AROUND_CURSOR, token)?;
    if locator.run != run.as_str()
        || locator.session != session.as_str()
        || locator.entry != entry.as_str()
    {
        return Err(Error::CursorExpired);
    }
    Ok((
        locator.generation,
        locator.point.open()?,
        locator.exact_turn.as_deref().map(parse).transpose()?,
    ))
}

fn valid_count(value: u64) -> Result<SafeCount, Error> {
    SafeCount::new(value).ok_or(Error::Internal)
}
