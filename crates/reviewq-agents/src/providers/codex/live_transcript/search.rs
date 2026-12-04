use std::collections::VecDeque;

use reviewq_core::Error;
use reviewq_core::markdown::displayed_markdown;
use reviewq_core::search::{FoldedText, Literal, TextMatch};
use reviewq_core::transcripts::document::{Position as DocumentPosition, Query as DocumentQuery};
use reviewq_core::transcripts::search::document::{occurrences, project};
use reviewq_core::transcripts::search::scanned::{self, PageAsk};
use reviewq_core::transcripts::search::{
    DocumentMatch, DocumentMatchMode, MAX_SEARCH_HITS, ScannedPlace, SearchHit,
};
use reviewq_core::transcripts::search::{
    LiveSearchItem, LiveSearchPage, LiveSearchPoint, LiveSearchQuery,
};
use reviewq_core::transcripts::{
    LiveContentRef, Position, TranscriptSession, VisibleItem, VisibleKind, VisiblePartKind,
};
use reviewq_protocol::ids::{InputId, ReportHash};
use reviewq_protocol::tools::deadlines::LONG;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;

use crate::providers::codex::Codex;
use crate::providers::codex::live_transcript::reads::digest;

const INPUT_ITEMS: u16 = 4;
const BODY_BLOCK: usize = 16 * 1024;
static READS: Semaphore = Semaphore::const_new(2);

impl Codex {
    pub(in crate::providers::codex) async fn search_rpc_history(
        &self,
        session: TranscriptSession,
        query: LiveSearchQuery,
    ) -> Result<LiveSearchPage, Error> {
        let _slot =
            reviewq_utils::wait::permit_until(&READS, tokio::time::Instant::now() + LONG).await?;
        let observation = self.read_history_stamp(session.clone(), true).await?;
        let at = if let Some((saved, position)) = query.from {
            if saved != observation {
                return Err(Error::CursorExpired);
            }
            position
        } else {
            at_page(Position {
                ascending: !query.reverse,
                ..Position::default()
            })
        };
        let mut limit = at
            .entry
            .as_ref()
            .map_or(INPUT_ITEMS, |entry| entry.page_size);
        let projected = loop {
            let result = self
                .read_history_projected(session.clone(), at.page.clone(), limit, false)
                .await;
            match result {
                Err(Error::Unavailable) if at.entry.is_none() && limit > 1 => limit /= 2,
                result => break result?,
            }
        };
        let page = projected.page;
        if page.generation != observation.generation {
            return Err(Error::CursorExpired);
        }
        let mut entries = page.entries.iter().collect::<Vec<_>>();
        if query.reverse {
            entries.reverse();
        }
        let start = at
            .entry
            .as_ref()
            .map(|entry| {
                entries
                    .iter()
                    .position(|item| item.id == entry.id)
                    .ok_or(Error::CursorExpired)
            })
            .transpose()?
            .unwrap_or(0);
        let continuation = if query.reverse {
            page.older
        } else {
            page.newer
        };
        if continuation.as_ref() == Some(&at.page) {
            return Err(Error::CursorExpired);
        }
        let mut output = LiveSearchPage {
            observation,
            hits: Vec::with_capacity(MAX_SEARCH_HITS),
            next: continuation.map(at_page),
            partial: projected.partial,
        };
        for entry in &entries[start..] {
            if let Some(next) = search_entry(
                self,
                entry,
                &at,
                limit,
                &query.literal,
                query.reverse,
                &mut output,
            )
            .await?
            {
                output.next = Some(next);
                break;
            }
        }
        if self.read_history_stamp(session, true).await? != output.observation {
            return Err(Error::CursorExpired);
        }
        Ok(output)
    }
}

struct Body<'a> {
    part: Option<u16>,
    text: &'a str,
    markdown: bool,
    tool: Option<&'a InputId>,
}

impl Body<'_> {
    fn key(&self) -> u16 {
        self.part.map_or(0, |part| part + 1)
    }
}

struct RpcMatches<'a> {
    point: LiveSearchPoint,
    reference: LiveContentRef,
    literal: &'a Literal,
    available: usize,
    reverse: bool,
    markdown: bool,
    document: Option<DocumentMatch>,
    ranged: bool,
    output_bytes: u64,
    tool: Option<&'a InputId>,
    hits: VecDeque<SearchHit<LiveContentRef, LiveSearchPoint>>,
}

impl RpcMatches<'_> {
    fn collect(&mut self, text: &str) -> bool {
        if self.document.is_some() {
            let (matches, partial) = occurrences(
                text,
                self.literal,
                self.point.byte,
                self.reverse,
                self.available,
            );
            for span in matches {
                let found = &text[span.start.byte..span.end.byte];
                self.hits
                    .push_back(self.witness(text, found, span, span.start.byte as u64, 0));
            }
            return partial;
        }
        let mut partial = false;
        let mut byte = 0;
        let mut utf16 = 0;
        while byte < text.len() {
            let mut end = if self.markdown {
                text.len()
            } else {
                text.floor_char_boundary((byte + BODY_BLOCK).min(text.len()))
            };
            let mut folded = FoldedText::new(&text[byte..end]);
            let done = end == text.len();
            let mut cut = if done {
                reviewq_core::search::TextPoint {
                    byte: end - byte,
                    utf16: text[byte..end].encode_utf16().count(),
                }
            } else {
                folded.settled_prefix(self.literal.folded().len())
            };
            if cut.byte == 0 {
                end = text.floor_char_boundary((byte + 65_536).min(text.len()));
                folded = FoldedText::new(&text[byte..end]);
                cut = folded.settled_prefix(self.literal.folded().len());
                if cut.byte == 0 {
                    utf16 += text[byte..end].encode_utf16().count();
                    byte = end;
                    partial = true;
                    continue;
                }
            }
            let window = &text[byte..end];
            for span in folded
                .occurrences(self.literal)
                .take_while(|span| span.start.byte < cut.byte)
            {
                let anchor = (byte + span.start.byte) as u64;
                if if self.reverse {
                    anchor >= self.point.byte
                } else {
                    anchor < self.point.byte
                } {
                    continue;
                }
                let witness = &window[span.start.byte..span.end.byte];
                if witness.len() > 1024 {
                    partial = true;
                    continue;
                }
                if self.reverse && self.hits.len() == self.available {
                    self.hits.pop_front();
                }
                self.hits
                    .push_back(self.witness(window, witness, span, anchor, utf16 as u64));
                if !self.reverse && self.hits.len() == self.available {
                    return partial;
                }
            }
            byte += cut.byte;
            utf16 += cut.utf16;
            if self.reverse && (byte as u64) >= self.point.byte {
                break;
            }
        }
        partial
    }

    fn witness(
        &self,
        window: &str,
        found: &str,
        span: TextMatch,
        anchor: u64,
        utf16: u64,
    ) -> SearchHit<LiveContentRef, LiveSearchPoint> {
        let mut point = self.point.clone();
        point.byte = anchor;
        let before = &window[..span.start.byte];
        let from = before.char_indices().rev().nth(31).map_or(0, |(at, _)| at);
        SearchHit {
            reference: self.reference.clone(),
            point,
            tool_call: self.tool.cloned(),
            before: before[from..].to_owned(),
            matched: found.to_owned(),
            after: window[span.end.byte..].chars().take(32).collect(),
            output_offset: if self.ranged { anchor } else { 0 },
            output_bytes: self.output_bytes,
            start_utf16: if self.ranged {
                0
            } else {
                utf16 + span.start.utf16 as u64
            },
            end_utf16: if self.ranged {
                (span.end.utf16 - span.start.utf16) as u64
            } else {
                utf16 + span.end.utf16 as u64
            },
            markdown: self.markdown,
            document: self.document.clone(),
            ordinal: if self.markdown {
                before
                    .char_indices()
                    .filter(|(i, _)| window[*i..].starts_with(found))
                    .count() as u64
            } else {
                0
            },
        }
    }
}

fn at_page(page: Position) -> LiveSearchPoint {
    LiveSearchPoint {
        page,
        entry: None,
        part: 0,
        window: None,
        byte: 0,
    }
}

async fn search_entry(
    codex: &Codex,
    entry: &VisibleItem,
    at: &LiveSearchPoint,
    page_size: u16,
    literal: &Literal,
    reverse: bool,
    output: &mut LiveSearchPage,
) -> Result<Option<LiveSearchPoint>, Error> {
    let turn = entry.turn.as_ref().ok_or(Error::Unavailable)?;
    let mut bodies = if entry.parts.is_empty() {
        vec![Body {
            part: None,
            text: &entry.text,
            markdown: true,
            tool: None,
        }]
    } else {
        entry
            .parts
            .iter()
            .map(|part| {
                let tool = match &part.kind {
                    VisiblePartKind::ToolCall { call, .. }
                    | VisiblePartKind::ToolResult { call, .. } => Some(call),
                    _ => None,
                };
                Body {
                    part: Some(part.index),
                    text: &part.text,
                    markdown: tool.is_none(),
                    tool,
                }
            })
            .collect()
    };
    if reverse {
        bodies.reverse();
    }
    let witness = LiveSearchItem {
        id: entry.id.clone(),
        hash: visible_digest(entry),
        page_size,
    };
    let same_entry = at.entry.as_ref().is_some_and(|saved| saved.id == entry.id);
    if same_entry && at.entry.as_ref() != Some(&witness) {
        return Err(Error::CursorExpired);
    }
    for body in bodies {
        let key = body.key();
        if same_entry
            && if reverse {
                key > at.part
            } else {
                key < at.part
            }
        {
            continue;
        }
        let boundary = if same_entry && key == at.part {
            at.byte
        } else if reverse {
            u64::MAX
        } else {
            0
        };
        let mut point = LiveSearchPoint {
            page: at.page.clone(),
            entry: Some(witness.clone()),
            part: key,
            window: if same_entry && key == at.part {
                at.window
            } else {
                None
            },
            byte: boundary,
        };
        let available = MAX_SEARCH_HITS - output.hits.len();
        if available == 0 {
            return Ok(Some(point));
        }
        let reference = LiveContentRef {
            generation: output.observation.generation.clone(),
            turn: turn.clone(),
            entry: entry.id.clone(),
            part: body.part,
            hash: digest(body.text),
        };
        let mut document = None;
        let mut next_window = None;
        let mut markdown = body.markdown;
        let projected = if markdown
            && body.text.len() > 65_536
            && entry.kind != VisibleKind::User
            && entry.at_ms.is_none()
        {
            // Codex's window requires a completed item. Its literal output
            // remains readable through the original scoped content operation.
            markdown = false;
            None
        } else if markdown && body.text.len() > 65_536 {
            let offset = point.window.unwrap_or_else(|| {
                if reverse {
                    body.text.len() as u64 - 1
                } else {
                    0
                }
            });
            let projection = project(
                codex
                    .project_item_document(
                        body.text.to_owned(),
                        reference.hash.clone(),
                        DocumentQuery {
                            position: DocumentPosition::AtByte(offset),
                            expected: Some(reference.hash.clone()),
                        },
                        true,
                    )
                    .await?,
            );
            if projection.literal_body {
                // Past the reader's limits: matched in the text its windows show.
                let found = scanned::page(
                    &mut None,
                    body.text.len() as u64,
                    &mut |bytes| {
                        body.text
                            .as_bytes()
                            .get(bytes.start as usize..bytes.end as usize)
                            .map(<[u8]>::to_vec)
                            .ok_or(Error::CursorExpired)
                    },
                    &PageAsk {
                        query: literal,
                        at: point.window.map(|window| (window, point.byte)),
                        reverse,
                        available,
                        budget: u64::MAX,
                    },
                )?;
                if let Some(found) = found {
                    output.partial |= found.partial;
                    let hits = found.hits.into_iter().map(|(hit, (window, index))| {
                        scanned_hit(
                            (&reference, &point, body.tool),
                            (&projection.proof.hash, body.text.len() as u64),
                            hit,
                            (window, index),
                        )
                    });
                    if reverse {
                        output.hits.extend(hits.rev());
                    } else {
                        output.hits.extend(hits);
                    }
                    if let Some((window, byte)) = found.next {
                        return Ok(Some(LiveSearchPoint {
                            window: Some(window),
                            byte,
                            ..point
                        }));
                    }
                    continue;
                }
                output.partial = true;
                markdown = false;
                None
            } else {
                if point
                    .window
                    .is_some_and(|at| at != projection.proof.byte_start)
                {
                    return Err(Error::CursorExpired);
                }
                point.window = Some(projection.proof.byte_start);
                markdown = projection.proof.mode != DocumentMatchMode::Source;
                document = Some(projection.proof);
                next_window = if reverse {
                    projection.previous
                } else {
                    projection.next
                };
                projection.text
            }
        } else if markdown {
            displayed_markdown(body.text)
        } else {
            None
        };
        let text = if let Some(projected) = projected.as_deref() {
            projected
        } else if markdown || document.is_some() {
            output.partial = true;
            ""
        } else {
            body.text
        };
        let ranged = !markdown && document.is_none() && body.text.len() > 65_536;
        let mut matcher = RpcMatches {
            point,
            reference,
            literal,
            available,
            reverse,
            markdown,
            document,
            ranged,
            output_bytes: body.text.len() as u64,
            tool: body.tool,
            hits: VecDeque::new(),
        };
        let partial = matcher.collect(text);
        output.partial |= partial;
        let next = if matcher.hits.len() == available {
            let hit = if reverse {
                matcher.hits.front()
            } else {
                matcher.hits.back()
            }
            .ok_or(Error::Internal)?;
            let mut point = hit.point.clone();
            if !reverse {
                point.byte += 1;
            }
            Some(point)
        } else {
            next_window.map(|window| LiveSearchPoint {
                window: Some(window),
                byte: if reverse { u64::MAX } else { 0 },
                ..matcher.point.clone()
            })
        };
        if reverse {
            output.hits.extend(matcher.hits.into_iter().rev());
        } else {
            output.hits.extend(matcher.hits);
        }
        if next.is_some() {
            return Ok(next);
        }
    }
    Ok(None)
}

/// A hit the scanned mode found in a body past the reader's limits.
fn scanned_hit(
    (reference, point, tool): (&LiveContentRef, &LiveSearchPoint, Option<&InputId>),
    (hash, bytes): (&ReportHash, u64),
    hit: reviewq_core::markdown::WindowHit,
    (window, index): (u64, u64),
) -> SearchHit<LiveContentRef, LiveSearchPoint> {
    SearchHit {
        reference: reference.clone(),
        point: LiveSearchPoint {
            window: Some(window),
            byte: index,
            ..point.clone()
        },
        tool_call: tool.cloned(),
        before: hit.before,
        matched: hit.matched,
        after: hit.after,
        output_offset: 0,
        output_bytes: bytes,
        start_utf16: hit.displayed_start,
        end_utf16: hit.displayed_end,
        markdown: true,
        document: Some(DocumentMatch {
            hash: hash.clone(),
            byte_start: hit.window_start,
            mode: DocumentMatchMode::Scanned,
            scanned: Some(ScannedPlace {
                next_window_start: hit.next_window_start,
                source_start: hit.source_start,
                source_end: hit.source_end,
            }),
        }),
        ordinal: 0,
    }
}

fn visible_digest(entry: &VisibleItem) -> ReportHash {
    let mut hash = Sha256::new();
    let fields = std::iter::once(entry.text.as_str())
        .chain(entry.parts.iter().map(|part| part.text.as_str()));
    for text in fields {
        hash.update((text.len() as u64).to_be_bytes());
        hash.update(text.as_bytes());
    }
    ReportHash::from_sha256(hash.finalize().into())
}
