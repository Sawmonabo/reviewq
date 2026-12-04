//! Project the same authorized Markdown selection that the browser will open, and scan a
//! large Markdown body for a search through its document windows.

use std::sync::atomic::AtomicBool;

use reviewq_utils::wait::{self, Budget};

use super::matches::Matches;
use super::scan::MatchSource;
use super::scanned;
use super::{DocumentMatch, DocumentMatchMode, SearchPoint};
use crate::Error;
use crate::markdown::{MAX_INDEXED_BYTES, displayed_document, displayed_markdown};
use crate::providers::agents::identity::SessionTarget;
use crate::search::{FoldedText, Literal, TextMatch};
use crate::transcripts::content::FileContentRef;
use crate::transcripts::document::{Position, Query, Window, WindowResult};
use crate::transcripts::file::FileSource;
use crate::transcripts::file::documents::{self, Documents};

pub struct Projection {
    pub proof: DocumentMatch,
    pub text: Option<String>,
    pub previous: Option<u64>,
    pub next: Option<u64>,
    /// Entire body uses the literal reader and can be scanned directly across page boundaries.
    pub literal_body: bool,
    /// Find must supply the source-wide context before matching Markdown.
    pub needs_context: bool,
}

/// Who reads a document's window.
#[derive(Clone, Copy)]
pub enum Reader<'a> {
    /// A user's search: it waits its turn for the document's place and lock, spending its
    /// wait budget and leaving once it is cancelled, and reads the canonical context of a
    /// match.
    Search(&'a Budget),
    /// The background search index: it skips a document whose place or lock is taken, with
    /// `Busy`, and reads no context.
    Index,
}

pub fn project(window: Window) -> Projection {
    use DocumentMatchMode::{Canonical, Source, TableBody, Window as Formatted};
    let Window {
        hash,
        bytes,
        previous,
        next,
        result,
        table_start,
        ..
    } = window;
    let mut literal_body = false;
    let mut needs_context = false;
    let (mode, text) = match result {
        WindowResult::Ready(blocks) => {
            let source: String = blocks.into_iter().map(|block| block.markdown).collect();
            (Formatted, displayed_markdown(&source))
        }
        WindowResult::Table(page) if page.header_in_source => {
            (Formatted, displayed_markdown(&page.markdown))
        }
        WindowResult::Table(page) => {
            let mut source = page.header;
            let header = displayed_markdown(&source);
            source.push_str(&page.markdown);
            let text = header.and_then(|header| {
                let projected = displayed_markdown(&source)?;
                let body = projected.strip_prefix(&header)?.strip_prefix('\n')?;
                Some(body.to_owned())
            });
            (TableBody, text)
        }
        WindowResult::Canonical(source) => (Canonical, displayed_document(&source)),
        WindowResult::Source {
            canonical: true, ..
        } => {
            needs_context = true;
            (Canonical, None)
        }
        WindowResult::Source { markdown, .. } => {
            literal_body = table_start.is_none();
            (Source, (!literal_body).then_some(markdown))
        }
    };
    Projection {
        proof: DocumentMatch {
            hash,
            byte_start: bytes.start,
            mode,
            scanned: None,
        },
        text,
        previous,
        next,
        literal_body,
        needs_context,
    }
}

/// Take the requested end of a bounded display projection before constructing witnesses.
pub fn occurrences(
    text: &str,
    query: &Literal,
    boundary: u64,
    reverse: bool,
    limit: usize,
) -> (Vec<TextMatch>, bool) {
    let folded = FoldedText::new(text);
    let mut matches = folded.occurrences(query);
    let mut selected = Vec::with_capacity(limit);
    let mut partial = false;
    while selected.len() < limit {
        let span = if reverse {
            matches.next_back()
        } else {
            matches.next()
        };
        let Some(span) = span else { break };
        let start = span.start.byte as u64;
        if if reverse {
            start >= boundary
        } else {
            start < boundary
        } {
            continue;
        }
        if span.end.byte - span.start.byte > 1024 {
            partial = true;
            continue;
        }
        selected.push(span);
    }
    if reverse {
        selected.reverse();
    }
    (selected, partial)
}

pub(super) fn scan(matches: &mut Matches<'_>, reader: &MatchSource<'_, '_>) -> Result<bool, Error> {
    if matches.body.bytes > MAX_INDEXED_BYTES {
        return scanned::search(matches, reader);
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
        Err(Error::NotFound) => {
            matches.partial = true;
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    if projection.literal_body {
        return scanned::search(matches, reader);
    }
    if matches
        .point
        .window
        .is_some_and(|at| at != projection.proof.byte_start)
    {
        return Err(Error::CursorExpired);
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

pub fn read(
    documents: &Documents,
    owner: &SessionTarget,
    source: &FileSource,
    reference: &FileContentRef,
    offset: u64,
    cancel: &AtomicBool,
    reader: Reader<'_>,
) -> Result<Projection, Error> {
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
            .map_err(|_| Error::Busy)?,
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
