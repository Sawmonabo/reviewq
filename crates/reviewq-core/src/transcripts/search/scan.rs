//! Find literal occurrences in the verified display projection of a transcript file.

use std::collections::VecDeque;
use std::fs::{self, Metadata};
use std::io::{Read, Write};
use std::ops::Range;
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use reviewq_protocol::ids::InputId;
use reviewq_utils::wait::Budget;
use sha2::{Digest, Sha256};

use super::index::Acceleration;
use super::large::{self, LargeRecords};
use super::matches::Matches;
use super::{MAX_SEARCH_HITS, SearchPage, SearchPoint, SearchQuery, SourceObservation, document};
use crate::Error;
use crate::providers::agents::identity::SessionTarget;
use crate::transcripts::content::FileContentRef;
use crate::transcripts::file::documents::Documents;
use crate::transcripts::file::reader::Lines;
use crate::transcripts::file::records::{
    self, BodyField, ReadMode, Record, RecordScope, StringSpan,
};
use crate::transcripts::file::{Cancel, FileSource, json_string, position, read, reader};
use crate::transcripts::page::VisiblePartKind;
use crate::transcripts::source::FilePosition;
use crate::transcripts::tools::stream_value;

const RECORDS_PER_PAGE: usize = 64;
const PARTS_PER_PAGE: usize = 64;
const BYTES_PER_PAGE: u64 = 2 * 1024 * 1024;
pub(super) const DECODE_BLOCK: usize = 16 * 1024;
pub(super) const BODY_STEP: u64 = 512 * 1024;
pub(super) const CONTENT_BYTES: u64 = 65_536;

/// A user's search of one session: whose session it is, what it looks for, and the budget
/// its waits for a document spend.
pub struct Request {
    pub owner: SessionTarget,
    pub query: SearchQuery,
    pub waits: Budget,
}

pub fn read(
    source: &FileSource,
    request: &Request,
    cancel: &AtomicBool,
    large: &mut LargeRecords,
    documents: &Arc<Documents>,
    acceleration: Option<&Acceleration>,
) -> Result<SearchPage, Error> {
    let Request {
        owner,
        query,
        waits,
    } = request;
    let mut budget = reader::READ_BUDGET;
    let metadata = source.file.metadata().map_err(|_| Error::Unavailable)?;
    let complete = reader::end_of_line(&source.file, metadata.len(), &mut budget, cancel)?;
    let observation = observed(source, &metadata, complete);
    let generation = position::generation(source)?;
    if query
        .from
        .as_ref()
        .is_some_and(|cursor| cursor.observation != observation)
    {
        return Err(Error::CursorExpired);
    }
    let mut lines = Lines::new(&source.file, cancel);
    let mut index = acceleration.and_then(|acceleration| {
        acceleration.use_index(source, owner, &observation, query, documents)
    });
    let mut proof = source.format.tool_proof(&source.file, cancel);
    let mut next = match &query.from {
        Some(cursor) => Some(cursor.point),
        None if query.reverse && complete > 0 => {
            Some(first(lines.previous(complete - 1, &mut budget)?, true))
        }
        None if complete > 0 => Some(first(0, false)),
        None => None,
    };
    let mut output = SearchPage {
        generation,
        observation,
        hits: Vec::with_capacity(MAX_SEARCH_HITS),
        next: None,
        partial: complete < metadata.len(),
    };
    let mut scanned = 0;
    for _ in 0..RECORDS_PER_PAGE {
        let Some(mut at) = next.take() else { break };
        if let Some(candidates) = index
            .as_ref()
            .filter(|index| at.record < index.covered_through())
        {
            match candidates.next(at.record, query.reverse) {
                Ok(Some(candidate)) if candidate != at.record => {
                    at = first(candidate, query.reverse)
                }
                Ok(Some(_)) => (),
                Ok(None) if query.reverse || candidates.covered_through() == complete => break,
                Ok(None) => at = first(candidates.covered_through(), query.reverse),
                Err(_) => index = None,
            }
        }
        if at.record >= complete || !position::boundary(&source.file, at.record)? {
            return Err(Error::CursorExpired);
        }
        let prepared = large.take(owner, &output.observation, at.record);
        let end = if let Some(window) = &prepared {
            window.end
        } else {
            lines.next(at.record, complete, &mut budget)?
        };
        let prepared = if prepared.is_some() {
            prepared
        } else {
            match records::read_record(
                source.format,
                lines.input(at.record, end),
                RecordScope {
                    session: &source.session_id,
                    root: source.root_session.as_ref(),
                },
                ReadMode::Search,
            ) {
                Ok(Some(mut record)) => {
                    proof.project(source, at.record..end, complete, &mut record);
                    let position = position::file_position(&source.file, at.record, complete)?;
                    Some(RecordWindow {
                        end,
                        record,
                        position,
                        staged: None,
                        string: None,
                        stage_unavailable: false,
                    })
                }
                Ok(None) => None,
                Err(_) => {
                    Cancel::check(cancel)?;
                    output.partial = true;
                    None
                }
            }
        };
        if let Some(mut window) = prepared {
            output.partial |= window.record.next_part.is_some();
            next = match_record(
                MatchSource {
                    source,
                    owner,
                    lines: &lines,
                    cancel,
                    waits,
                    large,
                    documents,
                },
                &mut window,
                at,
                query,
                &mut output,
            )?;
            Cancel::check(cancel)?;
            verify_observation(source, &output.observation)?;
            large.remember(owner, &output.observation, window);
            if next.is_some() {
                break;
            }
        }
        next = match query.reverse {
            true if at.record > 0 => Some(first(lines.previous(at.record - 1, &mut budget)?, true)),
            false if end < complete => Some(first(end, false)),
            _ => None,
        };
        scanned += end - at.record;
        // Deliver useful suggestions before scanning through the remaining conversation.
        if output.hits.len() == MAX_SEARCH_HITS
            || scanned >= BYTES_PER_PAGE
            || (!output.hits.is_empty() && scanned >= 128 * 1024)
        {
            break;
        }
    }
    verify_observation(source, &output.observation)?;
    output.next = next;
    Ok(output)
}

pub fn confirm(
    source: &FileSource,
    observation: &SourceObservation,
    reference: &FileContentRef,
) -> Result<(), Error> {
    verify_observation(source, observation)?;
    read::verify_content(source, reference)
}

fn first(record: u64, reverse: bool) -> SearchPoint {
    if reverse {
        SearchPoint {
            record,
            part: u16::MAX,
            window: None,
            byte: u64::MAX,
        }
    } else {
        SearchPoint {
            record,
            part: 0,
            window: None,
            byte: 0,
        }
    }
}

pub fn observed(source: &FileSource, stamp: &Metadata, high_water: u64) -> SourceObservation {
    let mut version = Sha256::new();
    version.update(source.fingerprint);
    version.update(stamp.dev().to_be_bytes());
    version.update(stamp.ino().to_be_bytes());
    version.update(stamp.len().to_be_bytes());
    version.update(stamp.mtime().to_be_bytes());
    version.update(stamp.mtime_nsec().to_be_bytes());
    version.update(stamp.ctime().to_be_bytes());
    version.update(stamp.ctime_nsec().to_be_bytes());
    SourceObservation {
        high_water,
        version: version.finalize().into(),
    }
}

pub fn verify_observation(source: &FileSource, expected: &SourceObservation) -> Result<(), Error> {
    let descriptor = source.file.metadata().map_err(|_| Error::Unavailable)?;
    let path = fs::symlink_metadata(&source.path).map_err(|_| Error::CursorExpired)?;
    if !path.is_file()
        || observed(source, &descriptor, expected.high_water) != *expected
        || observed(source, &path, expected.high_water) != *expected
    {
        return Err(Error::CursorExpired);
    }
    Ok(())
}

pub(super) struct Body {
    pub(super) field: BodyField,
    pub(super) part: Option<u16>,
    pub(super) tool_call: Option<InputId>,
    pub(super) markdown: bool,
    pub(super) bytes: u64,
    pub(super) string_span: Option<StringSpan>,
}

impl Body {
    pub(super) fn key(&self) -> u16 {
        self.part.map_or(0, |index| index + 1)
    }

    pub(super) fn document(&self) -> bool {
        self.tool_call.is_none() && self.bytes > CONTENT_BYTES
    }

    pub(super) fn source_range(&self, record: Range<u64>) -> Result<Option<StringSpan>, Error> {
        self.string_span
            .as_ref()
            .map(|value| {
                let start = record
                    .start
                    .checked_add(value.span.start)
                    .ok_or(Error::CursorExpired)?;
                let end = record
                    .start
                    .checked_add(value.span.end)
                    .ok_or(Error::CursorExpired)?;
                if start >= end || end > record.end {
                    return Err(Error::CursorExpired);
                }
                Ok(StringSpan {
                    span: start..end,
                    string: value.string,
                })
            })
            .transpose()
    }
}

pub(super) fn bodies(source: &FileSource, record: &Record) -> Result<Vec<Body>, Error> {
    if record.parts.is_empty() {
        return Ok(vec![Body {
            field: BodyField::CombinedText(record.text_blocks.clone()),
            part: None,
            tool_call: None,
            markdown: record.bytes <= CONTENT_BYTES,
            bytes: record.bytes,
            string_span: record.string_span.clone(),
        }]);
    }
    record
        .parts
        .iter()
        .filter(|part| part.body.bytes > 0)
        .map(|part| {
            let tool_call = match &part.kind {
                VisiblePartKind::ToolCall { call, .. }
                | VisiblePartKind::ToolResult { call, .. } => Some(call.clone()),
                _ => None,
            };
            Ok(Body {
                field: read::part_field(source, record, part)?,
                part: Some(part.index),
                markdown: tool_call.is_none() && part.body.bytes <= CONTENT_BYTES,
                tool_call,
                bytes: part.body.bytes,
                string_span: part.body.string_span.clone(),
            })
        })
        .collect()
}

pub(super) struct RecordWindow {
    pub(super) end: u64,
    pub(super) record: Record,
    pub(super) position: FilePosition,
    pub(super) staged: Option<large::StagedBody>,
    pub(super) string: Option<json_string::JsonString>,
    pub(super) stage_unavailable: bool,
}

pub(super) struct MatchSource<'a, 'b> {
    pub(super) source: &'a FileSource,
    pub(super) owner: &'a SessionTarget,
    pub(super) lines: &'a Lines<'b>,
    pub(super) cancel: &'a AtomicBool,
    pub(super) waits: &'a Budget,
    pub(super) large: &'a mut LargeRecords,
    pub(super) documents: &'a Documents,
}

fn match_record(
    mut reader: MatchSource<'_, '_>,
    window: &mut RecordWindow,
    at: SearchPoint,
    query: &SearchQuery,
    output: &mut SearchPage,
) -> Result<Option<SearchPoint>, Error> {
    let mut bodies = bodies(reader.source, &window.record)?;
    if query.reverse {
        bodies.reverse();
    }
    let mut repeated_bytes = 0;
    let mut parts = 0;
    for body in bodies {
        let key = body.key();
        if if query.reverse {
            key > at.part
        } else {
            key < at.part
        } {
            continue;
        }
        Cancel::check(reader.cancel)?;
        let point = SearchPoint {
            record: at.record,
            part: key,
            window: if at.part == key { at.window } else { None },
            byte: 0,
        };
        let reference = FileContentRef {
            generation: output.generation.clone(),
            entry: window.record.id.clone(),
            part: body.part,
            position: window.position.clone(),
        };
        let boundary = if at.part == key {
            at.byte
        } else if query.reverse {
            u64::MAX
        } else {
            0
        };
        let available = MAX_SEARCH_HITS - output.hits.len();
        if available == 0 || parts == PARTS_PER_PAGE {
            return Ok(Some(SearchPoint {
                byte: boundary,
                ..point
            }));
        }
        parts += 1;
        let span = at.record..window.end;
        let field = body.source_range(span.clone())?;
        let mut matches = Matches {
            query: &query.literal,
            reverse: query.reverse,
            reference,
            body: &body,
            document: None,
            point,
            boundary,
            range: 0..u64::MAX,
            available,
            hits: VecDeque::new(),
            bytes: Vec::new(),
            decoded: 0,
            start_utf16: 0,
            next: None,
            partial: false,
            stopped: false,
        };
        if !body.document() || !document::scan(&mut matches, &reader)? {
            scan_body(
                &mut matches,
                &mut reader,
                window,
                span,
                field,
                &mut repeated_bytes,
            )?;
        }
        if query.reverse && matches.hits.len() == available {
            let earliest = matches.hits.front().ok_or(Error::Internal)?.point;
            matches.next = Some(earliest);
        }
        output.partial |= matches.partial;
        if query.reverse {
            output.hits.extend(matches.hits.into_iter().rev());
        } else {
            output.hits.extend(matches.hits);
        }
        if matches.next.is_some() {
            return Ok(matches.next);
        }
    }
    Ok(None)
}

fn scan_body(
    matches: &mut Matches<'_>,
    reader: &mut MatchSource<'_, '_>,
    window: &mut RecordWindow,
    span: Range<u64>,
    field: Option<StringSpan>,
    repeated_bytes: &mut u64,
) -> Result<(), Error> {
    let MatchSource {
        source,
        lines,
        large,
        cancel,
        ..
    } = reader;
    let body = matches.body;
    let key = body.key();
    if body.bytes > CONTENT_BYTES
        && field.as_ref().is_some_and(|field| field.string)
        && window
            .string
            .as_ref()
            .is_none_or(|string| string.key != key)
    {
        window.string = field.as_ref().and_then(|field| {
            json_string::JsonString::prepare(
                &source.file,
                field.span.clone(),
                key,
                body.bytes,
                cancel,
            )
            .ok()
        });
        Cancel::check(cancel)?;
    }
    let string = window.string.as_ref().filter(|string| string.key == key);
    if string.is_none()
        && body.bytes > CONTENT_BYTES
        && !window.stage_unavailable
        && window
            .staged
            .as_ref()
            .is_none_or(|staged| staged.key != key)
    {
        window.staged.take();
        window.staged = large
            .stage(source, window, body, field.as_ref(), cancel)
            .ok();
        window.stage_unavailable = window.staged.is_none();
        Cancel::check(cancel)?;
    }
    if let Some(string) = string {
        matches.scan_string(&source.file, string, cancel)?;
    } else if let Some(staged) = window.staged.as_ref().filter(|staged| staged.key == key) {
        matches.scan_body(&staged.file, cancel)?;
    } else if let Some(decoded) = field
        .as_ref()
        .filter(|field| field.string && body.bytes <= CONTENT_BYTES)
        .and_then(|field| json_string::small(&source.file, field.span.clone(), body.bytes).ok())
    {
        matches.bytes = decoded.into_bytes();
        matches.complete_body()?;
    } else {
        if *repeated_bytes >= 16 * 1024 * 1024 {
            matches.next = Some(SearchPoint {
                byte: matches.boundary,
                ..matches.point
            });
            return Ok(());
        }
        let input = if let Some(field) = field {
            field.span
        } else {
            span
        };
        *repeated_bytes += input.end - input.start;
        let projected = if body.string_span.is_some() {
            stream_value(lines.input(input.start, input.end), matches)
                .is_ok_and(|bytes| bytes == body.bytes)
        } else {
            project_body(
                source,
                &window.record.id,
                body,
                lines.input(input.start, input.end),
                matches,
            )
        };
        if matches.next.is_none() && !matches.stopped {
            if !projected || matches.decoded + matches.bytes.len() as u64 != body.bytes {
                matches.partial = true;
                return Ok(());
            }
            matches.complete_body()?;
        }
    }
    Ok(())
}

pub(super) fn project_body(
    source: &FileSource,
    record: &InputId,
    body: &Body,
    input: impl Read,
    output: &mut dyn Write,
) -> bool {
    records::read_record(
        source.format,
        input,
        RecordScope {
            session: &source.session_id,
            root: source.root_session.as_ref(),
        },
        ReadMode::Stream {
            field: body.field.clone(),
            out: output,
        },
    )
    .is_ok_and(|current| current.is_some_and(|current| &current.id == record))
}
