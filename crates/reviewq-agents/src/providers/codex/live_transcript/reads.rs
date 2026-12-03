use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_core::transcripts::document::scan::{self, ScanQuery};
use reviewq_core::transcripts::document::{
    Index, MAX_INDEX_BYTES, Position as DocumentPosition, Query, SourcePages, Window, WindowResult,
};
use reviewq_core::transcripts::{
    Content, ContentReference, LiveContentRef, Plan, Position, TranscriptSession, VisibleItem,
    VisiblePage, VisiblePartKind,
};
use reviewq_protocol::api::markdown::MarkdownScan;
use reviewq_protocol::ids::{InputId, ReportHash, TranscriptItemId, TurnId};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::providers::codex::Codex;
use crate::providers::codex::live_transcript::visible;
use crate::providers::codex::session::Item;

pub(in crate::providers::codex) struct PreparedDocument {
    index: Index,
    hash: ReportHash,
    touched: Instant,
}

pub(in crate::providers::codex) struct ItemWindow<'a> {
    pub(in crate::providers::codex) forward: bool,
    pub(in crate::providers::codex) cursor: Option<&'a str>,
    pub(in crate::providers::codex) anchor: Option<&'a InputId>,
    pub(in crate::providers::codex) limit: u16,
    pub(in crate::providers::codex) defer: bool,
    /// Read as `read_refusable` reads: every error reply but a passing failure is `NotFound`,
    /// and a session a frame over the limit ended is `PayloadTooLarge`.
    pub(in crate::providers::codex) decisive: bool,
}

impl Codex {
    pub(in crate::providers::codex) async fn item_page(
        &self,
        thread: &str,
        turn: &TurnId,
        forward: bool,
        cursor: Option<&str>,
        anchor: Option<&InputId>,
        limit: u16,
    ) -> Result<ItemPage, Error> {
        self.read_item_window(
            thread,
            turn,
            ItemWindow {
                forward,
                cursor,
                anchor,
                limit,
                defer: false,
                decisive: false,
            },
        )
        .await
    }

    pub(in crate::providers::codex) async fn read_item_window(
        &self,
        thread: &str,
        turn: &TurnId,
        window: ItemWindow<'_>,
    ) -> Result<ItemPage, Error> {
        let ItemWindow {
            forward,
            cursor,
            anchor,
            limit,
            defer,
            decisive,
        } = window;
        if cursor.is_some() && anchor.is_some() {
            return Err(Error::CursorExpired);
        }
        let cursor = cursor
            .map(|value| json!(value))
            .or_else(|| anchor.map(|item| json!({"type":"item","itemId":item.as_str()})));
        let mut params = json!({
            "threadId":thread,"turnId":turn.as_str(),"cursor":cursor,
            "sortDirection":if forward {"asc"} else {"desc"},"limit":limit,
        });
        if defer {
            params["deferOutput"] = json!({"commandExecution":true,"mcpToolCall":true});
        }
        let page: ItemPage = if decisive {
            self.connection
                .read_refusable("thread/items/list", params)
                .await?
        } else {
            self.connection
                .read("thread/items/list", params, None)
                .await?
        };
        if page.data.len() > usize::from(limit)
            || page.data.iter().any(|item| item.turn_id != turn.as_str())
            || [&page.next_cursor, &page.backwards_cursor]
                .iter()
                .any(|cursor| {
                    cursor
                        .as_ref()
                        .is_some_and(|value| value.is_empty() || value.len() > 2048)
                })
        {
            return Err(Error::Unavailable);
        }
        Ok(page)
    }

    pub(in crate::providers::codex) async fn read_item_content(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        offset: u64,
        limit: u32,
    ) -> Result<Content, Error> {
        if !(4..=65_536).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let (generation, text) = self.read_item_text(session, reference, false).await?;
        let start = usize::try_from(offset).map_err(|_| Error::InvalidRequest)?;
        if start > text.len() || !text.is_char_boundary(start) {
            return Err(Error::InvalidRequest);
        }
        let end = text.floor_char_boundary(start.saturating_add(limit as usize).min(text.len()));
        Ok(Content {
            generation,
            text: text[start..end].to_owned(),
            next_offset: (end < text.len()).then_some(end as u64),
        })
    }

    pub(in crate::providers::codex) async fn read_item_document(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        query: Query,
    ) -> Result<Window, Error> {
        let hash = reference.hash.clone();
        if query
            .expected
            .as_ref()
            .is_some_and(|expected| *expected != hash)
        {
            return Err(Error::CursorExpired);
        }
        let (_, text) = self.read_item_text(session, reference, true).await?;
        self.project_item_document(text, hash, query, false).await
    }

    /// Windows of one item's text past the reader's limits: the item read whole and cut from
    /// its first byte on a blocking thread that holds nothing else.
    pub(in crate::providers::codex) async fn read_item_scan(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        query: ScanQuery,
    ) -> Result<MarkdownScan, Error> {
        let hash = reference.hash.clone();
        if query.expected != hash {
            return Err(Error::CursorExpired);
        }
        let (_, text) = self.read_item_text(session, reference, true).await?;
        tokio::task::spawn_blocking(move || scan::whole(&text, &hash, &query))
            .await
            .map_err(|_| Error::Unavailable)?
    }

    pub(in crate::providers::codex) async fn project_item_document(
        &self,
        text: String,
        hash: ReportHash,
        query: Query,
        include_context: bool,
    ) -> Result<Window, Error> {
        let mut cache = self.document.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || {
            if cache.as_ref().is_none_or(|cached| {
                cached.hash != hash || cached.touched.elapsed() >= Duration::from_secs(30)
            }) {
                let mut pages = SourcePages::for_bytes(text.len() as u64);
                pages.push(&text);
                *cache = Some(PreparedDocument {
                    index: Index::new(
                        hash.clone(),
                        pages,
                        (text.len() <= MAX_INDEX_BYTES).then_some(text.as_str()),
                    ),
                    hash,
                    touched: Instant::now(),
                });
            }
            let cached = cache.as_mut().ok_or(Error::Internal)?;
            cached.touched = Instant::now();
            let source = |range: std::ops::Range<u64>| {
                Ok(text
                    .as_bytes()
                    .get(range.start as usize..range.end as usize)
                    .ok_or(Error::CursorExpired)?
                    .to_vec())
            };
            let window = cached.index.read(query, source)?;
            if include_context
                && matches!(
                    window.result,
                    WindowResult::Source {
                        canonical: true,
                        ..
                    }
                )
            {
                return cached.index.read(
                    Query {
                        position: DocumentPosition::Canonical,
                        expected: Some(window.hash),
                    },
                    source,
                );
            }
            Ok(window)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn read_item_text(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        settled: bool,
    ) -> Result<(String, String), Error> {
        let thread = self.bound_history_thread(&session).await?;
        let generation = self.history_generation(&thread).await?;
        if generation != reference.generation {
            return Err(Error::CursorExpired);
        }
        let item = self
            .exact_item(&thread.id, &reference.turn, &reference.entry)
            .await?;
        if settled
            && item.completed_at_ms.is_none()
            && !matches!(item.item, Item::UserMessage { .. })
        {
            return Err(Error::NotFound);
        }
        let mut entry = visible(
            item.item,
            &thread.id,
            &reference.turn,
            item.started_at_ms,
            item.completed_at_ms,
        )
        .transpose()?
        .filter(|entry| entry.id == reference.entry)
        .ok_or(Error::CursorExpired)?;
        let text = if let Some(index) = reference.part {
            let part = entry
                .parts
                .get_mut(usize::from(index))
                .ok_or(Error::CursorExpired)?;
            if settled && !matches!(part.kind, VisiblePartKind::Text(_) | VisiblePartKind::Plan) {
                return Err(Error::NotFound);
            }
            std::mem::take(&mut part.text)
        } else {
            entry.text
        };
        if digest(&text) != reference.hash {
            return Err(Error::CursorExpired);
        }
        Ok((generation, text))
    }

    pub(in crate::providers::codex) async fn exact_item(
        &self,
        thread: &str,
        turn: &TurnId,
        entry: &InputId,
    ) -> Result<ItemEntry, Error> {
        let response: ItemResponse = self
            .connection
            .read(
                "thread/items/read",
                json!({
                    "threadId": thread, "turnId": turn.as_str(), "itemIds": [entry.as_str()],
                }),
                None,
            )
            .await?;
        let [item]: [ItemEntry; 1] = response.data.try_into().map_err(|_| Error::NotFound)?;
        if item.turn_id != turn.as_str() {
            return Err(Error::Conflict);
        }
        Ok(item)
    }

    pub(in crate::providers::codex) async fn read_around_item(
        &self,
        session: TranscriptSession,
        id: TranscriptItemId,
        anchor: Option<(Position, String)>,
        limit: u16,
    ) -> Result<VisiblePage, Error> {
        if let Some((position, generation)) = anchor {
            let mut limit_in = 32;
            let mut page = loop {
                match self
                    .read_history(session.clone(), position.clone(), limit_in)
                    .await
                {
                    Err(Error::Unavailable) if limit_in > 1 => limit_in /= 2,
                    result => break result?,
                }
            };
            let index = page
                .entries
                .iter()
                .position(|entry| entry.id.as_str() == id.as_str())
                .filter(|_| page.generation == generation)
                .ok_or(Error::CursorExpired)?;
            let first = index.saturating_sub(usize::from(limit / 2));
            let end = first
                .saturating_add(usize::from(limit))
                .min(page.entries.len());
            page.older = page.older_after_trim(first);
            page.newer = page.newer_after_trim(end);
            page.entries = page
                .entries
                .into_iter()
                .skip(first)
                .take(end - first)
                .collect();
            return Ok(page);
        }
        let mut position = Position::default();
        for _ in 0..24 {
            let page = self
                .read_history(session.clone(), position.clone(), limit)
                .await?;
            if page
                .entries
                .iter()
                .any(|entry| entry.id.as_str() == id.as_str())
            {
                return Ok(page);
            }
            let Some(next) = page.older.filter(|next| next != &position) else {
                return Err(Error::NotFound);
            };
            position = next;
        }
        Err(Error::Unavailable)
    }

    pub(in crate::providers::codex) async fn read_history_stamp(
        &self,
        session: TranscriptSession,
        find: bool,
    ) -> Result<reviewq_core::transcripts::LiveStamp, Error> {
        let thread = self.bound_history_thread(&session).await?;
        let generation = self.history_generation(&thread).await?;
        let page = self.turns(&thread.id, None, false, 1, false).await?;
        let Some(turn) = page.data.first() else {
            return Ok(reviewq_core::transcripts::LiveStamp {
                generation,
                tail: None,
            });
        };
        let id = turn.id.parse().map_err(|_| Error::Unavailable)?;
        let (latest, gap) = match self.item_page(&thread.id, &id, false, None, None, 1).await {
            Err(Error::Unavailable) if find => {
                let window = ItemWindow {
                    forward: false,
                    cursor: None,
                    anchor: None,
                    limit: 1,
                    defer: true,
                    decisive: false,
                };
                match self.read_item_window(&thread.id, &id, window).await {
                    Ok(page) => (Some(page), true),
                    Err(Error::Unavailable | Error::NotFound) => (None, true),
                    Err(error) => return Err(error),
                }
            }
            latest => (Some(latest?), false),
        };
        let visible = latest
            .into_iter()
            .flat_map(|page| page.data)
            .find_map(|item| {
                visible(
                    item.item,
                    &thread.id,
                    &id,
                    item.started_at_ms,
                    item.completed_at_ms,
                )
            })
            .transpose()?;
        let tail = if let Some(item) = visible {
            let mut hash = Sha256::new();
            hash.update([u8::from(gap)]);
            for field in [
                turn.id.as_str(),
                turn.status.as_str(),
                item.id.as_str(),
                item.text.as_str(),
            ] {
                hash.update((field.len() as u64).to_be_bytes());
                hash.update(field.as_bytes());
            }
            for part in item.parts {
                if let VisiblePartKind::ToolCall { state, .. }
                | VisiblePartKind::ToolResult { state, .. } = part.kind
                {
                    hash.update([state as u8]);
                }
                hash.update((part.text.len() as u64).to_be_bytes());
                hash.update(part.text.as_bytes());
            }
            ReportHash::from_sha256(hash.finalize().into()).to_string()
        } else {
            format!(
                "{}:{}:{}",
                turn.id,
                turn.status.as_str(),
                if gap { "unavailable" } else { "empty" }
            )
        };
        Ok(reviewq_core::transcripts::LiveStamp {
            generation,
            tail: Some(tail),
        })
    }

    pub(in crate::providers::codex) async fn read_current_plan(
        &self,
        session: TranscriptSession,
    ) -> Result<Plan, Error> {
        let mut position = Position::default();
        for _ in 0..24 {
            let page = self
                .read_history(session.clone(), position.clone(), 30)
                .await?;
            let plan = page.entries.into_iter().rev().find_map(|entry| {
                entry
                    .parts
                    .into_iter()
                    .rev()
                    .find(|part| matches!(part.kind, VisiblePartKind::Plan))
                    .map(|part| (entry.id, part))
            });
            if plan.is_some() || page.older.is_none() {
                return Ok(Plan {
                    generation: page.generation,
                    entry: plan,
                    tasks: None,
                });
            }
            position = page
                .older
                .filter(|next| next != &position)
                .ok_or(Error::CursorExpired)?;
        }
        Err(Error::Unavailable)
    }
}

#[derive(Deserialize)]
struct ItemResponse {
    data: Vec<ItemEntry>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::providers::codex) struct ItemEntry {
    turn_id: String,
    pub(in crate::providers::codex) item: Item,
    #[serde(default)]
    pub(in crate::providers::codex) output_deferred: bool,
    pub(in crate::providers::codex) started_at_ms: Option<i64>,
    pub(in crate::providers::codex) completed_at_ms: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::providers::codex) struct ItemPage {
    pub(in crate::providers::codex) data: Vec<ItemEntry>,
    pub(in crate::providers::codex) next_cursor: Option<String>,
    pub(in crate::providers::codex) backwards_cursor: Option<String>,
}

pub(in crate::providers::codex) fn preview(
    mut entry: VisibleItem,
    generation: &str,
) -> VisibleItem {
    let Some(turn) = entry.turn.as_ref() else {
        return entry;
    };
    let entry_id = &entry.id;
    let reference = |body: &str, part| {
        ContentReference::Live(LiveContentRef {
            generation: generation.to_owned(),
            turn: turn.clone(),
            entry: entry_id.clone(),
            part,
            hash: digest(body),
        })
    };
    entry.text_bytes = Some(entry.text.len() as u64);
    if let Some((end, _)) = entry.text.char_indices().nth(512) {
        entry.content = Some(reference(&entry.text, None));
        entry.text.truncate(end);
    }
    for (index, part) in entry.parts.iter_mut().enumerate() {
        let cap = part.text.floor_char_boundary(part.text.len().min(256));
        if part.text.len() > cap {
            part.content = Some(reference(&part.text, Some(index as u16)));
            part.text.truncate(cap);
        }
    }
    entry
}

pub(in crate::providers::codex) fn digest(value: &str) -> ReportHash {
    ReportHash::from_sha256(Sha256::digest(value.as_bytes()).into())
}
