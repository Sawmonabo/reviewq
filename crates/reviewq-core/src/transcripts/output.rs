//! Items and parts of a transcript put on the wire: the byte budget of a page and its cuts,
//! the parts of one item, and the inline displays the service adds to them.

use std::collections::HashSet;

use reviewq_protocol::api::transcripts::{
    TranscriptAvailability, TranscriptItem, TranscriptPage, TranscriptPageEncodeError,
    TranscriptPageResponse, TranscriptPart, TranscriptPartPage, TranscriptPartPageResponse,
    TranscriptText, TranscriptWindow,
};
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::{InputId, RunId, SessionKey, TranscriptGeneration, TranscriptItemId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::time::Instant;

use super::content::{self, ContentReference, FileContentRef};
use super::cursors::{self, Address, Cursor, PAGE_CURSOR, parse, parts_cursor};
use super::file::records::ProvenCall;
use super::navigation::item_reference;
use super::page::{VisibleItem, VisibleKind, VisiblePage, VisiblePart, VisiblePartKind};
use super::positions::Lookback;
use super::source::{Bookmark, Position};
use super::{Transcripts, questions, tools};
use crate::actor::Actor;
use crate::providers::agents::transcript::TranscriptFormat;
use crate::sessions::display_message_id;
use crate::{Core, Error};

/// Drawings the service adds to a part it sends whole, inside the page's byte budget.
pub trait InlineDisplay: Send + Sync {
    /// Adds the display of one item's part, or of the item itself when `part` is `None`.
    fn add(
        &self,
        projected: &mut TranscriptPart,
        item: &VisibleItem,
        generation: &str,
        part: Option<&VisiblePart>,
    );

    /// Adds the display of one part read from the parts of an item of the agent's file.
    fn add_part(&self, projected: &mut TranscriptPart, file: &FileContentRef, part: &VisiblePart);
}

/// Which end of a page gives way when the page is over its byte budget.
pub(super) enum Trim<'a> {
    FromStart,
    FromEnd,
    Around(&'a InputId),
}

pub(super) struct Projection<'a> {
    pub(super) core: &'a Core,
    pub(super) format: &'a dyn TranscriptFormat,
    pub(super) run: &'a RunId,
    pub(super) session: &'a SessionKey,
    pub(super) display: Option<&'a dyn InlineDisplay>,
}

impl Transcripts<'_> {
    /// The next parts of one item of the agent's file, from the parts cursor a page gave.
    pub async fn parts(
        &self,
        actor: Actor,
        (run, session): (RunId, SessionKey),
        cursor: &str,
        display: Option<&dyn InlineDisplay>,
    ) -> Result<TranscriptPartPageResponse, Error> {
        let deadline = Instant::now() + LONG;
        let core = self.core;
        let address: Address = core.decode_cursor(cursors::PARTS_CURSOR, cursor)?;
        if address.run != run.as_str() || address.session != session.as_str() {
            return Err(Error::CursorExpired);
        }
        let source = self
            .session(actor.clone(), run.clone(), session.clone())
            .await?;
        let reference = FileContentRef {
            generation: address.generation,
            entry: parse(&address.item)?,
            part: None,
            position: address.point.into(),
        };
        let mut viewed = self
            .files()
            .parts(source.value.clone(), reference.clone(), address.first)
            .await?;
        let held = std::mem::take(&mut viewed.held);
        let (shown, lookback) = self
            .restore(&source.value, &reference.generation, held, deadline)
            .await;
        for (_, part) in shown {
            let at = viewed
                .parts
                .partition_point(|other| other.index < part.index);
            viewed.parts.insert(at, part);
        }
        if self
            .session(actor.clone(), run.clone(), session.clone())
            .await?
            .value
            != source.value
        {
            return Err(Error::CursorExpired);
        }
        let next_cursor = viewed
            .next
            .map(|first| parts_cursor(core, &run, &session, &reference, first))
            .transpose()?;
        let format = self
            .files()
            .format(source.value.binding.identity().provider())?;
        let calls = page_calls(viewed.parts.iter());
        let parts = viewed
            .parts
            .iter()
            .map(|part| {
                let mut projected = visible_part(core, format, &run, &session, part)?;
                if let Some(display) = display {
                    display.add_part(&mut projected, &reference, part);
                }
                add_call(format, &mut projected, &calls, &lookback.proven);
                Ok::<_, Error>(projected)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Success {
            data: TranscriptPartPage {
                entry_id: TranscriptItemId::new(reference.entry.as_str())
                    .map_err(|_| Error::Internal)?,
                parts,
                next_cursor,
            },
            cursor: source.cursor,
        })
    }
}

/// A page on the wire within `budget`'s byte limit: items leave from the end `trim` names,
/// then the parts of a single item, until the page fits. An item whose results wait for
/// their call's position carries its locator, and a result whose call is not on the page
/// carries the call's tool and detail.
pub(super) fn encode(
    projection: &Projection<'_>,
    event: EventCursor,
    budget: (u16, usize),
    (history, lookback): (VisiblePage, &Lookback),
    reset: bool,
    trim: Trim<'_>,
) -> Result<Vec<u8>, Error> {
    let (core, run, session) = (projection.core, projection.run, projection.session);
    let cursor = |position: Option<Position>| {
        position
            .map(|position| {
                let witness = Cursor::new(run, session, &history.generation, budget, position);
                cursors::seal(core, PAGE_CURSOR, &witness)
            })
            .transpose()
    };
    let mut first = 0;
    let mut last = history.entries.len();
    let mut part_limit = usize::MAX;
    let pinned = match trim {
        Trim::Around(id) => history.entries.iter().position(|entry| &entry.id == id),
        _ => None,
    };
    loop {
        let kept = || history.entries[first..last].iter();
        let calls = page_calls(kept().flat_map(|entry| entry.parts.iter().take(part_limit)));
        let data = TranscriptPage {
            run_id: run.clone(),
            session_key: session.clone(),
            generation: TranscriptGeneration::new(history.generation.as_str())
                .map_err(|_| Error::Internal)?,
            availability: TranscriptAvailability::Available,
            reset,
            retry_after_ms: None,
            window: TranscriptWindow::new(
                kept()
                    .map(|entry| {
                        let mut item =
                            encode_item(projection, entry, &history.generation, part_limit)?;
                        for part in &mut item.parts {
                            add_call(projection.format, part, &calls, &lookback.proven);
                        }
                        item.pending_locator =
                            pending_locator(projection, entry, &history.generation, lookback)?;
                        Ok::<_, Error>(item)
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                cursor(history.older_after_trim(first))?,
                cursor(history.newer_after_trim(last))?,
            )
            .ok_or(Error::Internal)?,
        };
        let result = TranscriptPageResponse::new(data, event).encode_bounded(budget.1);
        match result {
            Ok(bytes) => return Ok(bytes),
            Err(TranscriptPageEncodeError::TooLarge) if last - first > 1 => {
                let remove = (last - first).div_ceil(4);
                if let Some(anchor) = pinned
                    && last - anchor - 1 > anchor - first
                {
                    last -= remove.min(last - anchor - 1);
                } else if let Some(anchor) = pinned {
                    first += remove.min(anchor - first);
                } else if matches!(trim, Trim::FromStart) {
                    last -= remove.min(last - first - 1);
                } else {
                    first += remove.min(last - first - 1);
                }
            }
            Err(TranscriptPageEncodeError::TooLarge) => {
                let count = history
                    .entries
                    .get(first)
                    .filter(|entry| {
                        entry
                            .content
                            .as_ref()
                            .and_then(ContentReference::file)
                            .is_some()
                    })
                    .map_or(0, |entry| entry.parts.len().min(part_limit));
                if count <= 1 {
                    return Err(Error::PayloadTooLarge);
                }
                part_limit = count.div_ceil(2);
            }
            Err(TranscriptPageEncodeError::Serialization(_)) => return Err(Error::Internal),
        }
    }
}

/// One item on the wire, with at most `part_limit` of its parts.
pub(super) fn encode_item(
    projection: &Projection<'_>,
    entry: &VisibleItem,
    generation: &str,
    part_limit: usize,
) -> Result<TranscriptItem, Error> {
    let (core, run, session) = (projection.core, projection.run, projection.session);
    let end = entry
        .text
        .char_indices()
        .nth(512)
        .map_or(entry.text.len(), |(offset, _)| offset);
    let text = TranscriptText::new(&entry.text[..end]).ok_or(Error::Internal)?;
    let mut part = match entry.kind {
        VisibleKind::User => TranscriptPart::UserPrompt {
            index: None,
            text,
            content_ref: None,
            display: None,
            text_bytes: None,
        },
        VisibleKind::Assistant => TranscriptPart::AssistantText {
            index: None,
            text,
            content_ref: None,
            display: None,
            text_bytes: None,
        },
    };
    let next = entry
        .parts
        .get(part_limit)
        .map(|part| part.index)
        .or(entry.next_part);
    let parts_cursor = match next {
        Some(first) => {
            let file = entry
                .content
                .as_ref()
                .and_then(ContentReference::file)
                .ok_or(Error::Internal)?;
            Some(parts_cursor(core, run, session, file, first)?)
        }
        None => None,
    };
    Ok(TranscriptItem {
        parts_cursor,
        entry_id: TranscriptItemId::new(entry.id.as_str()).map_err(|_| Error::Internal)?,
        message_id: entry
            .delivery_id
            .as_ref()
            .map(|id| display_message_id(run, session, id.as_str()))
            .transpose()?,
        turn_id: entry.turn.clone(),
        timestamp: entry.at_ms.and_then(Timestamp::from_unix_milliseconds),
        parts: if entry.parts.is_empty() {
            if end == entry.text.len()
                && let Some(display) = projection.display
            {
                display.add(&mut part, entry, generation, None);
            }
            vec![part]
        } else {
            entry
                .parts
                .iter()
                .take(part_limit)
                .map(|part| {
                    let mut projected = visible_part(core, projection.format, run, session, part)?;
                    if let Some(display) = projection.display {
                        display.add(&mut projected, entry, generation, Some(part));
                    }
                    Ok::<_, Error>(projected)
                })
                .collect::<Result<_, _>>()?
        },
        content_ref: entry
            .content
            .as_ref()
            .filter(|_| entry.text_bytes.is_some_and(|count| count > end as u64))
            .map(|source| content::reference(core, run, session, source))
            .transpose()?,
        text_bytes: entry.text_bytes.and_then(SafeCount::new),
        pending_locator: None,
    })
}

/// One part on the wire.
pub(super) fn visible_part(
    core: &Core,
    format: &dyn TranscriptFormat,
    run: &RunId,
    session: &SessionKey,
    part: &VisiblePart,
) -> Result<TranscriptPart, Error> {
    let text = TranscriptText::new(part.text.as_str()).ok_or(Error::Internal)?;
    let content_ref = part
        .content
        .as_ref()
        .map(|source| content::reference(core, run, session, source))
        .transpose()?;
    Ok(match &part.kind {
        VisiblePartKind::UserQuestion {
            request,
            questions,
            outcome,
        } => questions::question_part(part.index, request, questions, outcome.as_ref())?,
        VisiblePartKind::Text(VisibleKind::User) => TranscriptPart::UserPrompt {
            index: SafeCount::new(u64::from(part.index)),
            text,
            content_ref,
            display: None,
            text_bytes: part
                .content
                .as_ref()
                .and_then(|_| SafeCount::new(part.text_bytes)),
        },
        VisiblePartKind::Text(VisibleKind::Assistant) => TranscriptPart::AssistantText {
            index: SafeCount::new(u64::from(part.index)),
            text,
            content_ref,
            display: None,
            text_bytes: part
                .content
                .as_ref()
                .and_then(|_| SafeCount::new(part.text_bytes)),
        },
        VisiblePartKind::ToolCall {
            call,
            name,
            label,
            state,
        } => TranscriptPart::ToolCall {
            index: SafeCount::new(u64::from(part.index)),
            call_id: TranscriptItemId::new(call.as_str()).map_err(|_| Error::Internal)?,
            name: name.clone(),
            label,
            tool_kind: format.tool_kind(name),
            state: *state,
            detail: format.tool_detail(name, &part.text),
            text,
            content_ref,
        },
        VisiblePartKind::ToolResult { call, state } => TranscriptPart::ToolResult {
            index: SafeCount::new(u64::from(part.index)),
            call_id: TranscriptItemId::new(call.as_str()).map_err(|_| Error::Internal)?,
            state: *state,
            text,
            content_ref,
            name: None,
            label: None,
            tool_kind: None,
            detail: None,
        },
        VisiblePartKind::Plan => TranscriptPart::Plan {
            index: SafeCount::new(u64::from(part.index)),
            text,
            content_ref,
            display: None,
            text_bytes: part
                .content
                .as_ref()
                .and_then(|_| SafeCount::new(part.text_bytes)),
        },
    })
}

/// The IDs of the tool calls among `parts`.
fn page_calls<'a>(parts: impl Iterator<Item = &'a VisiblePart>) -> HashSet<&'a str> {
    parts
        .filter_map(|part| match &part.kind {
            VisiblePartKind::ToolCall { call, .. } => Some(call.as_str()),
            _ => None,
        })
        .collect()
}

/// Gives a tool result whose call is not among `calls` the call's tool, label, kind and
/// detail, from the call its proof read. A call drawn as a plan has no ID on the page, so its
/// result is left as it is.
fn add_call(
    format: &dyn TranscriptFormat,
    part: &mut TranscriptPart,
    calls: &HashSet<&str>,
    proven: &[ProvenCall],
) {
    let TranscriptPart::ToolResult {
        call_id,
        name,
        label,
        tool_kind,
        detail,
        ..
    } = part
    else {
        return;
    };
    if calls.contains(call_id.as_str()) {
        return;
    }
    let Some(call) = proven
        .iter()
        .find(|call| call.call.as_str() == call_id.as_str())
        .filter(|call| tools::label(&call.name) != "Plan")
    else {
        return;
    };
    *label = Some(tools::label(&call.name));
    *tool_kind = Some(format.tool_kind(&call.name));
    *name = Some(call.name.clone());
    detail.clone_from(&call.detail);
}

/// The locator of an entry whose held results wait for their call's position.
fn pending_locator(
    projection: &Projection<'_>,
    entry: &VisibleItem,
    generation: &str,
    lookback: &Lookback,
) -> Result<Option<reviewq_protocol::ids::TranscriptCursor>, Error> {
    let Some(file) = entry
        .content
        .as_ref()
        .and_then(ContentReference::file)
        .filter(|file| lookback.pending.contains(&file.position.offset))
    else {
        return Ok(None);
    };
    item_reference(
        projection.core,
        projection.run,
        projection.session,
        generation,
        &entry.id,
        &Bookmark::File(file.position.clone()),
        None,
    )
    .map(Some)
}
