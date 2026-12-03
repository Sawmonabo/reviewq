//! Pages, parts and the final response read from a transcript file.

use std::sync::atomic::{AtomicBool, Ordering};

use reviewq_protocol::ids::InputId;

use super::locate::FileSource;
use super::position::{boundary, file_position, generation, readable_prefix, verify_position};
use super::positions::{Held, HeldCall};
use super::reader::{Lines, MAX_RECORDS, READ_BUDGET, end_of_line, input, io_error, next_line};
use super::records::{self, ReadMode, RecordScope, Window};
use crate::Error;
use crate::transcripts::content::{ContentReference, FileContentRef};
use crate::transcripts::page::{
    VisibleItem, VisiblePage, VisiblePart, VisiblePartKind, VisibleParts,
};
use crate::transcripts::result::FinalResponse;
use crate::transcripts::source::{FilePosition, Position};

pub struct ContentSource {
    pub end: u64,
    pub bytes: u64,
    pub field: records::BodyField,
}

/// Where a full-output read takes its text from, or the call of the held result it names.
pub enum Prepared {
    Source(ContentSource),
    Held(HeldCall),
}

/// A document's row end, its body length and where each of its strings lies.
pub type DocumentSource = (u64, u64, Vec<(u64, records::StringSpan)>);

pub fn page(
    source: &FileSource,
    position: Position,
    limit: u16,
    cancelled: &AtomicBool,
) -> Result<(VisiblePage, Held), Error> {
    if position.cursor.is_some() || position.within.is_some() || position.skip_turn.is_some() {
        return Err(Error::CursorExpired);
    }
    let file = &source.file;
    let length = file.metadata().map_err(io_error)?.len();
    let mut budget = READ_BUDGET;
    let complete = end_of_line(file, length, &mut budget, cancelled)?;
    let generation = generation(source)?;
    let had_position = position.file.is_some();
    let initial = match position.file {
        Some(witness) => {
            verify_position(file, &witness, complete)?;
            witness.offset
        }
        None if position.ascending => 0,
        None => complete,
    };
    let mut offset = initial;
    let mut entries = Vec::with_capacity(usize::from(limit));
    let mut held = Held::default();
    let mut tool_proof = source.format.tool_proof(file, cancelled);
    let mut question_budget = source.format.question_turn_bytes();
    let mut lines = Lines::new(file, cancelled);
    for _ in 0..MAX_RECORDS {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Unavailable);
        }
        if !position.ascending && offset == 0 || position.ascending && offset == complete {
            break;
        }
        let (start, end) = if position.ascending {
            (offset, lines.next(offset, complete, &mut budget)?)
        } else {
            (lines.previous(offset - 1, &mut budget)?, offset)
        };
        if end == start {
            break;
        }
        if let Some(mut record) = records::read_record(
            source.format,
            lines.input(start, end),
            RecordScope {
                session: &source.session_id,
                root: source.root_session.as_ref(),
            },
            ReadMode::Window(Window {
                start: 0,
                limit: 2_052,
                part: None,
            }),
        )? && source.format.bind_question_turn(
            &mut record,
            source,
            start,
            &mut question_budget,
            cancelled,
        ) {
            tool_proof.entry(source, start..end, complete, &mut record);
            let text = readable_prefix(&record.text)?
                .chars()
                .take(512)
                .collect::<String>();
            let pointer = file_position(file, start, complete)?;
            held.keep(&mut record, &generation, &pointer)?;
            let parts = visible_parts(record.parts, &generation, &record.id, &pointer)?;
            entries.push(VisibleItem {
                id: record.id.clone(),
                turn: record.turn,
                delivery_id: record.delivery_id,
                at_ms: record.at_ms,
                kind: record.kind,
                text,
                text_bytes: Some(record.bytes),
                parts,
                next_part: record.next_part,
                content: Some(ContentReference::File(FileContentRef {
                    generation: generation.clone(),
                    entry: record.id,
                    part: None,
                    position: pointer,
                })),
            });
        }

        offset = if position.ascending { end } else { start };
        if entries.len() == usize::from(limit) || budget == 0 {
            break;
        }
    }
    if !position.ascending {
        entries.reverse();
    }
    let older_offset = if position.ascending { initial } else { offset };
    let newer_offset = if position.ascending { offset } else { initial };
    let seek = |offset, ascending| {
        Ok::<_, Error>(Position {
            file: Some(file_position(file, offset, complete)?),
            ascending,
            ..Position::default()
        })
    };
    let page = VisiblePage {
        generation,
        entries,
        older: (older_offset > 0)
            .then(|| seek(older_offset, false))
            .transpose()?,
        newer: (had_position && newer_offset < complete)
            .then(|| seek(newer_offset, true))
            .transpose()?,
        within: None,
    };
    Ok((page, held))
}

pub fn final_response(source: &FileSource, cancelled: &AtomicBool) -> Result<FinalResponse, Error> {
    let mut budget = READ_BUDGET;
    let length = source.file.metadata().map_err(io_error)?.len();
    let complete = end_of_line(&source.file, length, &mut budget, cancelled)?;
    let generation = generation(source)?;
    let mut lines = Lines::new(&source.file, cancelled);
    let mut offset = complete;
    let mut entry = None;
    for _ in 0..MAX_RECORDS {
        if offset == 0 {
            break;
        }
        let start = lines.previous(offset - 1, &mut budget)?;
        let record = records::read_record(
            source.format,
            lines.input(start, offset),
            RecordScope {
                session: &source.session_id,
                root: source.root_session.as_ref(),
            },
            ReadMode::Window(Window {
                start: 0,
                limit: 2_052,
                part: None,
            }),
        )?;
        offset = start;
        if let Some(record) = record.filter(|record| record.final_response && record.bytes > 0) {
            let position = file_position(&source.file, start, complete)?;
            entry = Some(VisibleItem {
                id: record.id.clone(),
                turn: record.turn,
                delivery_id: record.delivery_id,
                at_ms: record.at_ms,
                kind: record.kind,
                text: readable_prefix(&record.text)?.chars().take(512).collect(),
                text_bytes: Some(record.bytes),
                parts: Vec::new(),
                next_part: None,
                content: Some(ContentReference::File(FileContentRef {
                    generation: generation.clone(),
                    entry: record.id,
                    part: None,
                    position,
                })),
            });
            break;
        }
    }
    if entry.is_none() && offset != 0 {
        return Err(Error::Unavailable);
    }
    let failure = source.format.terminal_failure(source, complete, cancelled);
    Ok(FinalResponse {
        generation,
        entry,
        failure,
    })
}

pub fn parts(
    source: &FileSource,
    reference: FileContentRef,
    first: u16,
    cancelled: &AtomicBool,
) -> Result<VisibleParts, Error> {
    verify_content(source, &reference)?;
    let start = reference.position.offset;
    let mut budget = READ_BUDGET;
    let end = next_line(
        &source.file,
        start,
        reference.position.high_water,
        &mut budget,
        cancelled,
    )?;
    if end == start || !boundary(&source.file, end)? {
        return Err(Error::CursorExpired);
    }
    let mut record = records::read_record(
        source.format,
        input(&source.file, start, end, cancelled),
        RecordScope {
            session: &source.session_id,
            root: source.root_session.as_ref(),
        },
        ReadMode::Parts { first },
    )?
    .filter(|record| record.id == reference.entry)
    .ok_or(Error::CursorExpired)?;
    source.format.tool_proof(&source.file, cancelled).entry(
        source,
        start..end,
        reference.position.high_water,
        &mut record,
    );
    if record.agent_wait {
        record.parts.retain(|part| part.index >= first);
    }
    let mut held = Held::default();
    held.keep(&mut record, &reference.generation, &reference.position)?;
    let parts = visible_parts(
        record.parts,
        &reference.generation,
        &record.id,
        &reference.position,
    )?;
    verify_content(source, &reference)?;
    Ok(VisibleParts {
        parts,
        next: record.next_part,
        held,
    })
}

pub fn verify_content(source: &FileSource, reference: &FileContentRef) -> Result<(), Error> {
    if generation(source)? != reference.generation {
        return Err(Error::CursorExpired);
    }
    verify_position(
        &source.file,
        &reference.position,
        source.file.metadata().map_err(io_error)?.len(),
    )
}

/// Where the full text `reference` names lies. A tool result its proof keeps aside is read only
/// when step 2 proved its call `restored`; otherwise its call is given back for step 2.
pub fn content_source(
    source: &FileSource,
    reference: &FileContentRef,
    restored: Option<&InputId>,
    cancelled: &AtomicBool,
) -> Result<Prepared, Error> {
    verify_content(source, reference)?;
    let file = &source.file;
    let start = reference.position.offset;
    let mut budget = READ_BUDGET;
    let end = next_line(
        file,
        start,
        reference.position.high_water,
        &mut budget,
        cancelled,
    )?;
    if end == start || !boundary(file, end)? {
        return Err(Error::CursorExpired);
    }
    let mut record = records::read_record(
        source.format,
        input(file, start, end, cancelled),
        RecordScope {
            session: &source.session_id,
            root: source.root_session.as_ref(),
        },
        ReadMode::Window(Window {
            start: 0,
            limit: 0,
            part: reference.part,
        }),
    )?
    .filter(|record| record.id == reference.entry)
    .ok_or(Error::CursorExpired)?;
    source.format.tool_proof(&source.file, cancelled).project(
        source,
        start..end,
        reference.position.high_water,
        &mut record,
    );
    let (bytes, field) = if let Some(index) = reference.part {
        if !record.parts.iter().any(|part| part.index == index)
            && let Some(at) = record.held.iter().position(|held| held.part.index == index)
        {
            let held = record.held.swap_remove(at);
            if restored != Some(&held.call) {
                return Ok(Prepared::Held(HeldCall {
                    parent: held.parent,
                    call: held.call,
                    at: held.at,
                }));
            }
            record.parts.push(held.part);
        }
        let part = record
            .parts
            .iter()
            .find(|part| part.index == index)
            .ok_or(Error::CursorExpired)?;
        (part.body.bytes, part_field(source, &record, part)?)
    } else {
        (
            record.bytes,
            records::BodyField::CombinedText(record.text_blocks),
        )
    };
    Ok(Prepared::Source(ContentSource { end, bytes, field }))
}

pub fn document_source(
    source: &FileSource,
    reference: &FileContentRef,
    cancelled: &AtomicBool,
) -> Result<DocumentSource, Error> {
    let start = reference.position.offset;
    let mut budget = READ_BUDGET;
    let end = next_line(
        &source.file,
        start,
        reference.position.high_water,
        &mut budget,
        cancelled,
    )?;
    if end == start || !boundary(&source.file, end)? {
        return Err(Error::CursorExpired);
    }
    let record = records::read_record(
        source.format,
        input(&source.file, start, end, cancelled),
        RecordScope {
            session: &source.session_id,
            root: source.root_session.as_ref(),
        },
        ReadMode::Document {
            part: reference.part,
        },
    )?
    .filter(|record| record.id == reference.entry)
    .ok_or(Error::CursorExpired)?;
    let original = |part: records::Part| {
        let span = part
            .body
            .string_span
            .filter(|value| value.string)
            .ok_or(Error::NotFound)?;
        Ok::<_, Error>((part.body.bytes, span))
    };
    let (bytes, fields) = if let Some(index) = reference.part {
        let part = record
            .parts
            .into_iter()
            .find(|part| {
                part.index == index
                    && matches!(part.kind, VisiblePartKind::Text(_) | VisiblePartKind::Plan)
            })
            .ok_or(Error::NotFound)?;
        let field = original(part)?;
        (field.0, vec![field])
    } else if let Some(field) = record.string_span.filter(|value| value.string) {
        (record.bytes, vec![(record.bytes, field)])
    } else {
        let parts = record
            .parts
            .into_iter()
            .filter(|part| part.body.bytes > 0 && matches!(part.kind, VisiblePartKind::Text(_)))
            .map(original)
            .collect::<Result<Vec<_>, _>>()?;
        (record.bytes, parts)
    };
    Ok((end, bytes, fields))
}

/// Which field of the row holds a part's body.
pub fn part_field(
    source: &FileSource,
    record: &records::Record,
    part: &records::Part,
) -> Result<records::BodyField, Error> {
    if record.agent_wait {
        let turn = record.turn.clone().ok_or(Error::CursorExpired)?;
        return Ok(records::BodyField::WaitDetail(
            turn,
            part.body.picked.clone(),
        ));
    }
    source.format.body_field(record, part)
}

pub(super) fn visible_parts(
    parts: Vec<records::Part>,
    generation: &str,
    id: &InputId,
    position: &FilePosition,
) -> Result<Vec<VisiblePart>, Error> {
    parts
        .into_iter()
        .map(|part| {
            let text = readable_prefix(&part.body.picked)?.to_owned();
            let content = (part.body.bytes > text.len() as u64).then(|| {
                ContentReference::File(FileContentRef {
                    generation: generation.to_owned(),
                    entry: id.clone(),
                    part: Some(part.index),
                    position: position.clone(),
                })
            });
            Ok(VisiblePart {
                index: part.index,
                kind: part.kind,
                text_bytes: part.body.bytes,
                text,
                content,
            })
        })
        .collect()
}
