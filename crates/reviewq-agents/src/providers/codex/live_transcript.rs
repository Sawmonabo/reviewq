use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::providers::agents::transcript::LiveTranscript;
use reviewq_core::transcripts::{
    Position, TranscriptSession, TurnWindow, VisibleItem, VisibleKind, VisiblePage, VisiblePart,
    VisiblePartKind,
};
use reviewq_protocol::ids::{InputId, TranscriptItemId, TurnId};
use reviewq_utils::fs::AbsolutePath;
use serde_json::json;
use sha2::{Digest, Sha256};

use self::reads::ItemWindow;
use super::Codex;
use super::session::{Content, Item, Thread, Turns};

pub(super) mod navigation;
pub(super) mod reads;
pub(super) mod search;
pub(super) mod signals;
pub(super) mod turn_lookup;

pub(super) struct ProjectedHistory {
    pub(super) page: VisiblePage,
    pub(super) partial: bool,
}

impl LiveTranscript for Codex {
    fn page(
        &self,
        session: TranscriptSession,
        position: Position,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(self.read_history(session, position, limit))
    }

    fn content(
        &self,
        session: TranscriptSession,
        reference: reviewq_core::transcripts::LiveContentRef,
        offset: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Content, Error>> {
        Box::pin(self.read_item_content(session, reference, offset, limit))
    }

    fn document(
        &self,
        session: TranscriptSession,
        reference: reviewq_core::transcripts::LiveContentRef,
        query: reviewq_core::transcripts::document::Query,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::document::Window, Error>> {
        Box::pin(self.read_item_document(session, reference, query))
    }

    fn scan(
        &self,
        session: TranscriptSession,
        reference: reviewq_core::transcripts::LiveContentRef,
        query: reviewq_core::transcripts::document::scan::ScanQuery,
    ) -> BoxFuture<'_, Result<reviewq_protocol::api::markdown::MarkdownScan, Error>> {
        Box::pin(self.read_item_scan(session, reference, query))
    }

    fn stamp(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::LiveStamp, Error>> {
        Box::pin(self.read_history_stamp(session, false))
    }

    fn search_stamp(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::LiveStamp, Error>> {
        Box::pin(self.read_history_stamp(session, true))
    }

    fn search(
        &self,
        session: TranscriptSession,
        query: reviewq_core::transcripts::search::LiveSearchQuery,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::search::LiveSearchPage, Error>> {
        Box::pin(self.search_rpc_history(session, query))
    }

    fn signals(
        &self,
        session: TranscriptSession,
        file: Option<(AbsolutePath, reviewq_core::transcripts::SourceAnchor)>,
        generation: String,
    ) -> BoxFuture<
        '_,
        Result<
            Option<tokio::sync::broadcast::Receiver<reviewq_core::transcripts::LiveSignal>>,
            Error,
        >,
    > {
        Box::pin(self.open_history_signals(session, file, generation))
    }

    fn plan(
        &self,
        session: TranscriptSession,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Plan, Error>> {
        Box::pin(self.read_current_plan(session))
    }

    fn navigation(
        &self,
        session: TranscriptSession,
        query: reviewq_core::transcripts::NavigationQuery,
    ) -> BoxFuture<'_, Result<reviewq_core::transcripts::Navigation, Error>> {
        Box::pin(self.read_prompt_navigation(session, query))
    }

    fn around(
        &self,
        session: TranscriptSession,
        item: TranscriptItemId,
        anchor: Option<(Position, String)>,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage, Error>> {
        Box::pin(self.read_around_item(session, item, anchor, limit))
    }
}

impl Codex {
    pub(super) async fn turns(
        &self,
        thread: &str,
        cursor: Option<&str>,
        ascending: bool,
        limit: u16,
        full: bool,
    ) -> Result<Turns, Error> {
        let sort = if ascending { "asc" } else { "desc" };
        let view = if full { "full" } else { "notLoaded" };
        let turns: Turns = self.connection.read(
            "thread/turns/list",
            json!({"threadId":thread,"cursor":cursor,"sortDirection":sort,"limit":limit,"itemsView":view}),
            None,
        ).await?;
        if turns.data.len() > usize::from(limit)
            || turns
                .next_cursor
                .as_ref()
                .is_some_and(|value| value.len() > 2048)
            || turns
                .backwards_cursor
                .as_ref()
                .is_some_and(|value| value.len() > 2048)
        {
            return Err(Error::Unavailable);
        }
        Ok(turns)
    }

    pub(super) async fn read_history(
        &self,
        target: TranscriptSession,
        position: Position,
        limit: u16,
    ) -> Result<VisiblePage, Error> {
        Ok(self
            .read_history_projected(target, position, limit, true)
            .await?
            .page)
    }

    pub(super) async fn read_history_projected(
        &self,
        target: TranscriptSession,
        mut position: Position,
        limit: u16,
        previews: bool,
    ) -> Result<ProjectedHistory, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let thread = self.bound_history_thread(&target).await?;
        if position.file.is_some() {
            return Err(Error::CursorExpired);
        }
        let generation = self.history_generation(&thread).await?;
        let from_tail = position == Position::default();
        let mut turns = self
            .turns(
                &thread.id,
                position.cursor.as_deref(),
                position.ascending,
                1,
                false,
            )
            .await?;
        if let Some(skip) = position.skip_turn.take() {
            let turn = turns.data.first().ok_or(Error::CursorExpired)?;
            if turn.id != skip.as_str() {
                return Err(Error::CursorExpired);
            }
            let next = turns.next_cursor.take().ok_or(Error::CursorExpired)?;
            position.cursor = Some(next);
            turns = self
                .turns(
                    &thread.id,
                    position.cursor.as_deref(),
                    position.ascending,
                    1,
                    false,
                )
                .await?;
        }
        let Some(turn) = turns.data.pop() else {
            return Ok(ProjectedHistory {
                page: VisiblePage {
                    generation,
                    entries: Vec::new(),
                    older: None,
                    newer: None,
                    within: None,
                },
                partial: false,
            });
        };
        let id: TurnId = turn.id.parse().map_err(|_| Error::Unavailable)?;
        let (mut older, mut newer) = turn_neighbors(&position, &id, turns, from_tail);
        let in_turn = position.within.take();
        if in_turn.as_ref().is_some_and(|window| window.turn != id) {
            return Err(Error::CursorExpired);
        }
        let forward = in_turn
            .as_ref()
            .map_or(position.ascending, |window| window.forward);
        let cursor = in_turn
            .as_ref()
            .and_then(|window| window.item_cursor.as_deref());
        let anchor = in_turn
            .as_ref()
            .and_then(|window| window.item_anchor.as_ref());
        let mut items = match self
            .item_page(&thread.id, &id, forward, cursor, anchor, limit.min(32))
            .await
        {
            Err(Error::Unavailable) if !previews && limit == 1 => {
                // Metadata-only tool paging can supply the next exact cursor even
                // when the individually requested saved tool output exceeds the wire cap.
                let window = ItemWindow {
                    forward,
                    cursor,
                    anchor,
                    limit,
                    defer: true,
                    decisive: false,
                };
                match self.read_item_window(&thread.id, &id, window).await {
                    Ok(items) => items,
                    Err(Error::Unavailable | Error::NotFound) => {
                        return Ok(ProjectedHistory {
                            page: VisiblePage {
                                generation,
                                entries: Vec::new(),
                                older,
                                newer,
                                within: Some((position, id)),
                            },
                            partial: true,
                        });
                    }
                    Err(error) => return Err(error),
                }
            }
            items => items?,
        };
        let partial = items.data.iter().any(|item| item.output_deferred);
        let mut entries = items
            .data
            .into_iter()
            .filter(|item| !item.output_deferred)
            .filter_map(|item| {
                visible(
                    item.item,
                    &thread.id,
                    &id,
                    item.started_at_ms,
                    item.completed_at_ms,
                )
                .map(|entry| {
                    entry.map(|entry| {
                        if previews {
                            reads::preview(entry, &generation)
                        } else {
                            entry
                        }
                    })
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        if !forward {
            entries.reverse();
        }
        let next = items
            .next_cursor
            .take()
            .map(|cursor| within(&position, &id, cursor, forward));
        let backwards = in_turn
            .and_then(|_| items.backwards_cursor.take())
            .map(|cursor| within(&position, &id, cursor, !forward));
        if forward {
            newer = next.or(newer);
            older = backwards.or(older);
        } else {
            older = next.or(older);
            newer = backwards.or(newer);
        }
        Ok(ProjectedHistory {
            page: VisiblePage {
                generation,
                entries,
                older,
                newer,
                within: Some((position, id)),
            },
            partial,
        })
    }

    pub(super) async fn history_generation(&self, thread: &Thread) -> Result<String, Error> {
        let mut hash = Sha256::new();
        hash.update(self.home.as_path().as_os_str().as_bytes());
        hash.update([0]);
        hash.update(thread.id.as_bytes());
        if let Some(path) = &thread.path
            && let Ok(canonical) = tokio::fs::canonicalize(path).await
        {
            if !canonical.starts_with(self.home.as_path()) {
                return Err(Error::Forbidden);
            }
            let metadata = tokio::fs::metadata(&canonical)
                .await
                .map_err(|_| Error::Unavailable)?;
            if !metadata.is_file() {
                return Err(Error::Unavailable);
            }
            hash.update(metadata.dev().to_be_bytes());
            hash.update(metadata.ino().to_be_bytes());
        }
        Ok(hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
}

pub(super) fn visible(
    item: Item,
    thread: &str,
    turn: &TurnId,
    started: Option<i64>,
    completed: Option<i64>,
) -> Option<Result<VisibleItem, Error>> {
    let mut parts = Vec::new();
    let mut delivery_id = None;
    let (id, text, kind, at_ms) = match item {
        Item::UserMessage {
            id,
            client_id,
            content,
        } => {
            delivery_id = client_id.and_then(|value| value.parse().ok());
            let text = content
                .into_iter()
                .filter_map(|part| match part {
                    Content::Text { text } => Some(text),
                    Content::Other => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            (id, text, VisibleKind::User, started)
        }
        Item::AgentMessage { id, text, .. } => (id, text, VisibleKind::Assistant, completed),
        Item::Plan { id, text } => {
            parts.push(VisiblePart {
                index: 0,
                kind: VisiblePartKind::Plan,
                text_bytes: text.len() as u64,
                text,
                content: None,
            });
            (id, String::new(), VisibleKind::Assistant, completed)
        }
        Item::CommandExecution {
            id,
            command,
            status,
            aggregated_output,
            ..
        } => {
            parts = rpc_tool(&id, "CommandExecution", status, command, aggregated_output)?;
            (id, String::new(), VisibleKind::Assistant, completed)
        }
        Item::McpToolCall {
            id,
            server,
            tool,
            status,
            arguments,
            result,
        } => {
            if server.len() + tool.len() > 128
                || server.chars().chain(tool.chars()).any(char::is_control)
            {
                return None;
            }
            let name = format!("mcp__{server}__{tool}");
            let arguments = arguments.map(|value| value.to_string()).unwrap_or_default();
            parts = rpc_tool(
                &id,
                &name,
                status,
                arguments,
                result.map(|value| value.to_string()),
            )?;
            (id, String::new(), VisibleKind::Assistant, completed)
        }
        Item::CollabAgentToolCall {
            id,
            tool,
            status,
            sender_thread_id,
        } if tool == "wait" && sender_thread_id.as_deref() == Some(thread) => {
            // Codex's RPC item reports its lifecycle state. Its invocation
            // arguments and function output are only available in the rollout.
            parts = rpc_tool(&id, "wait_agent", status, String::new(), None)?;
            (
                id,
                String::new(),
                VisibleKind::Assistant,
                completed.or(started),
            )
        }
        Item::CollabAgentToolCall { .. } | Item::Other => return None,
    };
    Some(
        id.parse()
            .map(|id| VisibleItem {
                id,
                turn: Some(turn.clone()),
                delivery_id,
                at_ms,
                kind,
                text,
                content: None,
                text_bytes: None,
                parts,
                next_part: None,
            })
            .map_err(|_| Error::Unavailable),
    )
}

fn turn_neighbors(
    position: &Position,
    id: &TurnId,
    turns: Turns,
    from_tail: bool,
) -> (Option<Position>, Option<Position>) {
    let next = turns.next_cursor.map(|cursor| Position {
        cursor: Some(cursor),
        ascending: position.ascending,
        ..Position::default()
    });
    let previous = if from_tail {
        None
    } else {
        turns.backwards_cursor.map(|cursor| Position {
            cursor: Some(cursor),
            ascending: !position.ascending,
            skip_turn: Some(id.clone()),
            within: None,
            file: None,
        })
    };
    if position.ascending {
        (previous, next)
    } else {
        (next, previous)
    }
}

fn within(position: &Position, turn: &TurnId, item_cursor: String, forward: bool) -> Position {
    let mut result = position.clone();
    result.within = Some(TurnWindow {
        turn: turn.clone(),
        forward,
        item_cursor: Some(item_cursor),
        item_anchor: None,
    });
    result
}

fn rpc_tool(
    id: &str,
    name: &str,
    status: String,
    argument: String,
    result: Option<String>,
) -> Option<Vec<VisiblePart>> {
    let call: InputId = id.parse().ok()?;
    let state = crate::providers::codex::transcript::status_state(Some(&status));
    let mut parts = vec![VisiblePart {
        index: 0,
        kind: VisiblePartKind::ToolCall {
            call: call.clone(),
            name: name.to_owned(),
            label: reviewq_core::transcripts::tools::label(name),
            state,
        },
        text_bytes: argument.len() as u64,
        text: argument,
        content: None,
    }];
    if let Some(text) = result.filter(|value| !value.is_empty()) {
        parts.push(VisiblePart {
            index: 1,
            kind: VisiblePartKind::ToolResult { call, state },
            text_bytes: text.len() as u64,
            text,
            content: None,
        });
    }
    Some(parts)
}
