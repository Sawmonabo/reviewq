use std::sync::atomic::AtomicBool;

use reviewq_protocol::ids::InputId;

use super::positions::{Covered, Held, Tested};
use super::reader::{Lines, MAX_RECORDS, READ_BUDGET};
use super::records::{self, ReadMode, RecordScope, Window};
use super::{FileSource, position, read, reader};
use crate::Error;
use crate::transcripts::{
    Bookmark, ContentReference, FileContentRef, FilePosition, Head, Navigation, NavigationQuery,
    Plan, Position, PromptGroup, PromptOverviewCheckpoint, PromptPosition, PromptPreview,
    SourceAnchor, VisibleKind, VisiblePage, VisiblePart, VisiblePartKind, tools,
};

const MAX_CHECKPOINTS: usize = 4096;

/// How the plan walk ended: the plan it found, or where it stopped and the error today's
/// read gives there.
pub enum PlanWalk {
    Found(Plan),
    Stopped {
        generation: String,
        at: u64,
        error: Error,
    },
}

pub fn around(
    source: &FileSource,
    entry: &InputId,
    anchor: Option<SourceAnchor>,
    limit: u16,
    cancel: &AtomicBool,
) -> Result<(VisiblePage, Held), Error> {
    if !(1..=100).contains(&limit) {
        return Err(Error::InvalidRequest);
    }
    let current = head(source, None, cancel)?.anchor;
    let complete = current.file.high_water;
    let mut budget = READ_BUDGET;
    let mut question_budget = source.format.question_turn_bytes();
    let matches_entry = |start, end, question_budget: &mut u64| {
        record(source, start, end, 0, cancel).is_some_and(|mut record| {
            record.id == *entry
                && source.format.bind_question_turn(
                    &mut record,
                    source,
                    start,
                    question_budget,
                    cancel,
                )
        })
    };
    let at = if let Some(anchor) = anchor {
        if anchor.generation != current.generation {
            return Err(Error::CursorExpired);
        }
        position::verify_position(&source.file, &anchor.file, complete)?;
        let start = anchor.file.offset;
        let end = reader::next_line(&source.file, start, complete, &mut budget, cancel)?;
        if !matches_entry(start, end, &mut question_budget) {
            return Err(Error::CursorExpired);
        }
        anchor.file
    } else {
        let mut offset = 0;
        let mut found = None;
        for _ in 0..MAX_RECORDS {
            if offset >= complete || budget == 0 {
                break;
            }
            let ending = reader::next_line(&source.file, offset, complete, &mut budget, cancel)?;
            if matches_entry(offset, ending, &mut question_budget) {
                found = Some(position::file_position(&source.file, offset, complete)?);
                break;
            }
            offset = ending;
        }
        found.ok_or(if offset < complete {
            Error::Unavailable
        } else {
            Error::NotFound
        })?
    };
    let before = limit / 2;
    let older = if before == 0 {
        None
    } else {
        Some(read::page(
            source,
            Position {
                file: Some(at.clone()),
                ..Position::default()
            },
            before,
            cancel,
        )?)
    };
    let count = older.as_ref().map_or(0, |page| page.0.entries.len() as u16);
    let (mut newer, mut held) = read::page(
        source,
        Position {
            file: Some(at),
            ascending: true,
            ..Position::default()
        },
        limit - count,
        cancel,
    )?;
    if !newer.entries.iter().any(|record| record.id == *entry) {
        return Err(Error::CursorExpired);
    }
    if let Some((mut older, earlier)) = older {
        older.entries.append(&mut newer.entries);
        newer.entries = older.entries;
        newer.older = older.older;
        held.join(earlier);
    }
    Ok((newer, held))
}

pub fn head(
    source: &FileSource,
    previous: Option<&SourceAnchor>,
    cancel: &AtomicBool,
) -> Result<Head, Error> {
    let length = source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len();
    let mut budget = READ_BUDGET;
    let complete = reader::end_of_line(&source.file, length, &mut budget, cancel)?;
    let generation = position::generation(source)?;
    let reset = previous.is_some_and(|previous| {
        previous.generation != generation
            || position::verify_position(&source.file, &previous.file, complete).is_err()
    });
    let position = position::file_position(&source.file, complete, complete)?;
    Ok(Head {
        path: reviewq_utils::fs::AbsolutePath::from_canonical(source.path.clone())
            .map_err(|_| Error::Forbidden)?,
        anchor: SourceAnchor {
            generation,
            file: position,
        },
        reset,
    })
}

pub fn read(
    source: &FileSource,
    query: NavigationQuery,
    cancel: &AtomicBool,
) -> Result<Navigation, Error> {
    let anchor = head(source, None, cancel)?.anchor;
    let complete = anchor.file.high_water;
    match query {
        NavigationQuery::Overview { groups, start } => {
            let start = if let Some((start, generation)) = start {
                if generation != anchor.generation {
                    return Err(Error::CursorExpired);
                }
                let point = start.bookmark.clone().into_file()?;
                position::verify_position(&source.file, &point, complete)?;
                start
            } else {
                PromptPosition {
                    next_ordinal: 1,
                    bookmark: Bookmark::File(position::file_position(&source.file, 0, complete)?),
                }
            };
            overview(source, anchor.generation, groups, start, cancel)
        }
        NavigationQuery::Previews {
            start,
            first,
            limit,
            generation,
        } => {
            if generation != anchor.generation
                || !(1..=50).contains(&limit)
                || first < start.next_ordinal
            {
                return Err(Error::CursorExpired);
            }
            let point = start.bookmark.clone().into_file()?;
            position::verify_position(&source.file, &point, complete)?;
            previews(source, generation, start, first, limit, cancel)
        }
    }
}

pub fn extend(
    source: &FileSource,
    mut checkpoint: PromptOverviewCheckpoint,
    pinned_start: Option<FilePosition>,
    cancel: &AtomicBool,
) -> Result<PromptOverviewCheckpoint, Error> {
    let observed = head(source, Some(&checkpoint.anchor), cancel)?;
    if observed.reset {
        return Err(Error::CursorExpired);
    }
    let file = &source.file;
    let complete = observed.anchor.file.high_water;
    let end = if let Some(point) = pinned_start {
        if point.offset != checkpoint.start_offset {
            return Err(Error::CursorExpired);
        }
        position::verify_position(file, &point, complete)?;
        point.high_water
    } else {
        complete
    };
    let from = checkpoint.anchor.file.high_water;
    if end < from {
        return Err(Error::CursorExpired);
    }
    for group in &checkpoint.groups {
        let point = group.start.bookmark.clone().into_file()?;
        position::verify_position(file, &point, end)?;
    }
    if end == from {
        return Ok(checkpoint);
    }
    checkpoint.anchor.file = position::file_position(file, end, end)?;
    if let Some(next) = &mut checkpoint.next {
        // An incomplete scan has already published a full window. Widen its
        // continuation across an append without revisiting the completed prefix.
        let saved = next.bookmark.clone().into_file()?;
        position::verify_position(file, &saved, from)?;
        next.bookmark = Bookmark::File(position::file_position(file, saved.offset, end)?);
        return Ok(checkpoint);
    }
    let resume = PromptPosition {
        next_ordinal: checkpoint.total.checked_add(1).ok_or(Error::Internal)?,
        bookmark: Bookmark::File(position::file_position(file, from, end)?),
    };
    let Navigation::Overview {
        total,
        groups,
        next,
        ..
    } = overview(
        source,
        checkpoint.anchor.generation.clone(),
        32,
        resume,
        cancel,
    )?
    else {
        return Err(Error::Internal);
    };
    checkpoint.groups.extend(groups);
    checkpoint.total = total;
    checkpoint.next = next;
    if checkpoint.groups.len() > 32 {
        checkpoint.groups = checkpoint
            .groups
            .chunks(2)
            .map(|pair| {
                let mut group = pair[0].clone();
                group.last = pair.last().expect("nonempty chunk").last;
                group
            })
            .collect();
    }
    let scanned = checkpoint
        .next
        .as_ref()
        .map(|point| point.bookmark.clone().into_file().map(|point| point.offset))
        .transpose()?
        .unwrap_or(end);
    for group in &mut checkpoint.groups {
        let saved = group.start.bookmark.clone().into_file()?;
        position::verify_position(file, &saved, scanned)?;
        group.start.bookmark =
            Bookmark::File(position::file_position(file, saved.offset, scanned)?);
    }
    Ok(checkpoint)
}

/// The newest plan entry, read back from the complete end within today's bounds.
pub fn plan(source: &FileSource, cancel: &AtomicBool) -> Result<PlanWalk, Error> {
    let anchor = head(source, None, cancel)?.anchor;
    let complete = anchor.file.high_water;
    let mut offset = complete;
    let mut budget = READ_BUDGET;
    let stop = |at, error| {
        Ok(PlanWalk::Stopped {
            generation: anchor.generation.clone(),
            at,
            error,
        })
    };
    for _ in 0..MAX_RECORDS {
        if offset == 0 {
            break;
        }
        if budget == 0 {
            return stop(offset, Error::Unavailable);
        }
        let start = match reader::end_of_line(&source.file, offset - 1, &mut budget, cancel) {
            Ok(start) => start,
            Err(Error::PayloadTooLarge) => return stop(offset, Error::PayloadTooLarge),
            Err(error) => return Err(error),
        };
        if let Some(entry) =
            plan_entry(source, start..offset, complete, &anchor.generation, cancel)?
        {
            return Ok(PlanWalk::Found(Plan {
                generation: anchor.generation,
                tasks: None,
                entry: Some(entry),
            }));
        }
        offset = start;
    }
    if offset != 0 {
        return stop(offset, Error::Unavailable);
    }
    Ok(PlanWalk::Found(Plan {
        generation: anchor.generation,
        entry: None,
        tasks: None,
    }))
}

/// Tests the stored plan rows at `offsets`, newest first, inside `range` with today's plan
/// test.
pub fn plan_at(
    source: &FileSource,
    generation: &str,
    range: &Covered,
    offsets: &[u64],
    cancel: &AtomicBool,
) -> Result<Tested<(InputId, VisiblePart)>, Error> {
    let anchor = head(source, None, cancel)?.anchor;
    if anchor.generation != generation || !range.holds(source) {
        return Ok(Tested::Changed);
    }
    let complete = anchor.file.high_water;
    for &start in offsets {
        if !(range.start..range.end).contains(&start) || !position::boundary(&source.file, start)? {
            continue;
        }
        let mut budget = READ_BUDGET;
        let end = reader::next_line(&source.file, start, range.end, &mut budget, cancel)?;
        if let Some(entry) = plan_entry(source, start..end, complete, generation, cancel)? {
            return Ok(Tested::Found(entry));
        }
    }
    Ok(Tested::Refused)
}

/// The newest plan part of the row at `span`, at any block index: past the part window, the
/// newest plan call is read again on its own.
fn plan_entry(
    source: &FileSource,
    span: std::ops::Range<u64>,
    complete: u64,
    generation: &str,
    cancel: &AtomicBool,
) -> Result<Option<(InputId, VisiblePart)>, Error> {
    let window = Window {
        start: 0,
        limit: 2048,
        part: None,
    };
    let read = |window| {
        records::read_record(
            source.format,
            reader::input(&source.file, span.start, span.end, cancel),
            RecordScope {
                session: &source.session_id,
                root: source.root_session.as_ref(),
            },
            ReadMode::Plan(window),
        )
        .ok()
        .flatten()
    };
    let Some(mut record) = read(window) else {
        return Ok(None);
    };
    if let Some(index) = record.late_plan {
        let Some(late) = read(Window {
            part: Some(index),
            ..tools::part_window(window, index)
        }) else {
            return Ok(None);
        };
        record = late;
        record.parts.retain(|part| part.index == index);
    }
    let Some(part) = record
        .parts
        .into_iter()
        .rev()
        .find(|part| matches!(part.kind, VisiblePartKind::Plan))
    else {
        return Ok(None);
    };
    let position = position::file_position(&source.file, span.start, complete)?;
    let text = position::readable_prefix(&part.body.picked)?.to_owned();
    let content = (part.body.bytes > text.len() as u64).then(|| {
        ContentReference::File(FileContentRef {
            entry: record.id.clone(),
            part: Some(part.index),
            generation: generation.to_owned(),
            position,
        })
    });
    Ok(Some((
        record.id,
        VisiblePart {
            index: part.index,
            kind: part.kind,
            text_bytes: part.body.bytes,
            text,
            content,
        },
    )))
}

fn overview(
    source: &FileSource,
    generation: String,
    groups: u16,
    start: PromptPosition,
    cancel: &AtomicBool,
) -> Result<Navigation, Error> {
    if !(1..=64).contains(&groups) {
        return Err(Error::InvalidRequest);
    }
    let position = start.bookmark.into_file()?;
    let end = position.high_water;
    let mut offset = position.offset;
    let previous = start
        .next_ordinal
        .checked_sub(1)
        .ok_or(Error::CursorExpired)?;
    let mut cursor = previous;
    let mut stride = 1_u64;
    let mut checkpoints = Vec::<(u64, u64)>::new();
    let mut budget = READ_BUDGET;
    let mut lines = Lines::new(&source.file, cancel);
    for _ in 0..MAX_RECORDS {
        if offset >= end || budget == 0 {
            break;
        }
        let next = match lines.next(offset, end, &mut budget) {
            Err(Error::PayloadTooLarge) if offset > position.offset => break,
            result => result?,
        };
        if project(source, lines.input(offset, next), 0)
            .is_some_and(|record| record.kind == VisibleKind::User)
        {
            cursor += 1;
            if (cursor - 1 - previous) % stride == 0 {
                checkpoints.push((cursor, offset));
                if checkpoints.len() >= MAX_CHECKPOINTS {
                    stride *= 2;
                    checkpoints.retain(|(ordinal, _)| (ordinal - 1 - previous) % stride == 0);
                }
            }
        }
        offset = next;
    }
    let mut output = Vec::new();
    if cursor > previous {
        let width = (cursor - previous).div_ceil(u64::from(groups));
        let mut points = checkpoints.into_iter().peekable();
        let mut sample = points.next().ok_or(Error::Internal)?;
        let mut first = start.next_ordinal;
        while first <= cursor {
            while points.peek().is_some_and(|(ordinal, _)| *ordinal <= first) {
                sample = points.next().ok_or(Error::Internal)?;
            }
            let last = (first + width - 1).min(cursor);
            output.push(PromptGroup {
                first,
                last,
                start: PromptPosition {
                    next_ordinal: sample.0,
                    bookmark: Bookmark::File(position::file_position(
                        &source.file,
                        sample.1,
                        offset,
                    )?),
                },
            });
            first = last + 1;
        }
    }
    let anchor = SourceAnchor {
        generation: generation.clone(),
        file: position::file_position(&source.file, end, end)?,
    };
    Ok(Navigation::Overview {
        generation,
        source: Some(anchor),
        total: cursor,
        complete: offset == end,
        groups: output,
        next: (offset < end)
            .then(|| {
                Ok::<_, Error>(PromptPosition {
                    next_ordinal: cursor + 1,
                    bookmark: Bookmark::File(position::file_position(&source.file, offset, end)?),
                })
            })
            .transpose()?,
    })
}

fn previews(
    source: &FileSource,
    generation: String,
    start: PromptPosition,
    first: u64,
    limit: u16,
    cancel: &AtomicBool,
) -> Result<Navigation, Error> {
    let position = start.bookmark.into_file()?;
    let end = position.high_water;
    let mut offset = position.offset;
    let mut ordinal = start.next_ordinal;
    let mut items = Vec::with_capacity(usize::from(limit));
    let mut budget = READ_BUDGET;
    let mut lines = Lines::new(&source.file, cancel);
    for _ in 0..MAX_RECORDS {
        if offset >= end || budget == 0 || items.len() == usize::from(limit) {
            break;
        }
        let next = lines.next(offset, end, &mut budget)?;
        if let Some(record) = project(
            source,
            lines.input(offset, next),
            if ordinal >= first { 644 } else { 0 },
        ) && record.kind == VisibleKind::User
        {
            if ordinal >= first {
                items.push(PromptPreview {
                    ordinal,
                    entry: record.id,
                    at_ms: record.at_ms,
                    text: position::readable_prefix(&record.text)?
                        .chars()
                        .take(160)
                        .collect(),
                    anchor: Bookmark::File(position::file_position(&source.file, offset, end)?),
                    after: PromptPosition {
                        next_ordinal: ordinal + 1,
                        bookmark: Bookmark::File(position::file_position(&source.file, next, end)?),
                    },
                });
            }
            ordinal += 1;
        }
        offset = next;
    }
    let next = (offset < end)
        .then(|| {
            Ok::<_, Error>(PromptPosition {
                next_ordinal: ordinal,
                bookmark: Bookmark::File(position::file_position(&source.file, offset, end)?),
            })
        })
        .transpose()?;
    Ok(Navigation::Previews {
        generation,
        complete: next.is_none(),
        items,
        next,
    })
}

fn record(
    source: &FileSource,
    start: u64,
    end: u64,
    limit: usize,
    cancel: &AtomicBool,
) -> Option<records::Record> {
    project(
        source,
        reader::input(&source.file, start, end, cancel),
        limit,
    )
}

fn project(
    source: &FileSource,
    input: impl std::io::Read,
    limit: usize,
) -> Option<records::Record> {
    records::read_record(
        source.format,
        input,
        RecordScope {
            session: &source.session_id,
            root: source.root_session.as_ref(),
        },
        ReadMode::Window(Window {
            start: 0,
            limit,
            part: None,
        }),
    )
    .ok()
    .flatten()
}
