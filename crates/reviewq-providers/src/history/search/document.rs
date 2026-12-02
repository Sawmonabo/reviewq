use std::sync::atomic::AtomicBool;

use reviewq_core::access::AppError;
use reviewq_core::history::FileContentRef;
use reviewq_core::history::document::{Position, Query, WindowResult};
use reviewq_core::history::search::SearchPoint;
use reviewq_core::history::search::document::{Projection, occurrences, project};
use reviewq_core::hosts::identity::SessionTarget;
use reviewq_core::reading::table::paged::MAX_INDEXED_BYTES;
use reviewq_utils::wait::{self, Budget};

use super::{MatchSource, Matches};
use crate::history::documents::{self, Documents};
use crate::history::locator::Source;

pub(super) fn scan(
    matches: &mut Matches<'_>,
    reader: &MatchSource<'_, '_>,
) -> Result<bool, AppError> {
    if matches.body.bytes > MAX_INDEXED_BYTES {
        return Ok(false);
    }
    let offset = matches.point.window.unwrap_or_else(|| {
        if matches.reverse {
            matches.body.bytes - 1
        } else {
            0
        }
    });
    let projection = match read(
        reader.documents,
        reader.owner,
        reader.source,
        &matches.reference,
        offset,
        reader.cancel,
        Reader::Search(reader.waits),
    ) {
        Ok(projection) => projection,
        Err(AppError::NotFound) => {
            matches.partial = true;
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    if projection.literal_body {
        return Ok(false);
    }
    if matches
        .point
        .window
        .is_some_and(|at| at != projection.proof.byte_start)
    {
        return Err(AppError::CursorExpired);
    }
    matches.point.window = Some(projection.proof.byte_start);
    matches.document = Some(projection.proof);
    if let Some(text) = projection.text {
        let (hits, partial) = occurrences(
            &text,
            matches.query,
            matches.boundary,
            matches.reverse,
            matches.available,
        );
        matches.partial |= partial;
        for span in hits {
            let point = SearchPoint {
                byte: span.start.byte as u64,
                ..matches.point
            };
            let witness = &text[span.start.byte..span.end.byte];
            matches
                .hits
                .push_back(matches.hit(&text, span, point, witness));
        }
        if !matches.reverse
            && matches.hits.len() == matches.available
            && let Some(hit) = matches.hits.back()
        {
            matches.next = Some(SearchPoint {
                byte: hit.point.byte + 1,
                ..hit.point
            });
        }
    } else {
        matches.partial = true;
    }
    if matches.next.is_none()
        && let Some(window) = if matches.reverse {
            projection.previous
        } else {
            projection.next
        }
    {
        matches.next = Some(SearchPoint {
            window: Some(window),
            byte: if matches.reverse { u64::MAX } else { 0 },
            ..matches.point
        });
    }
    Ok(true)
}

/// Who reads a document's window.
#[derive(Clone, Copy)]
pub(super) enum Reader<'a> {
    /// A user's search: it waits its turn for the document's place and lock, spending its
    /// wait budget and leaving once it is cancelled, and reads the canonical context of a
    /// match.
    Search(&'a Budget),
    /// The background search index: it skips a document whose place or lock is taken, with
    /// `Busy`, and reads no context.
    Index,
}

pub(super) fn read(
    documents: &Documents,
    owner: &SessionTarget,
    source: &Source,
    reference: &FileContentRef,
    offset: u64,
    cancel: &AtomicBool,
    reader: Reader<'_>,
) -> Result<Projection, AppError> {
    let claim = match reader {
        Reader::Search(budget) => budget.spend(|deadline| {
            documents.claim_blocking(owner.clone(), reference.clone(), deadline, cancel)
        })?,
        Reader::Index => documents.try_claim(owner.clone(), reference.clone())?,
    };
    // Declared after the claim, so the lock is let go of before the document's place.
    let mut cached = match reader {
        Reader::Search(budget) => budget.spend(|deadline| {
            wait::blocking(claim.handle.clone().lock_owned(), deadline, cancel)
        })?,
        Reader::Index => claim
            .handle
            .clone()
            .try_lock_owned()
            .map_err(|_| AppError::Busy)?,
    };
    let window = documents::read(
        &mut cached,
        source,
        reference,
        Query {
            position: Position::AtByte(offset),
            expected: None,
        },
        cancel,
    )?;
    if matches!(reader, Reader::Search(_))
        && matches!(
            window.result,
            WindowResult::Source {
                canonical: true,
                ..
            }
        )
    {
        return documents::read(
            &mut cached,
            source,
            reference,
            Query {
                position: Position::Canonical,
                expected: Some(window.hash),
            },
            cancel,
        )
        .map(project);
    }
    Ok(project(window))
}
