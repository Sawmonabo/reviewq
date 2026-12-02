//! Searching a revision's patches for literal text, ten files a page, with the visible file
//! first, and the search route.

use std::io::Read;

use regex::bytes::{Regex, RegexBuilder};
use reviewq_protocol::api::changes::{
    self as dto, PatchAvailability, PatchSearch, PatchSearchCoverage, PatchSearchResponse,
    PatchSide,
};
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::{FileId, PageCursor, PatchETag, ReviewId};
use reviewq_protocol::reply::{Page, Success};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use rows::Matches;
pub(super) use rows::{Rows, SideRows};

use super::body::{BodyScan, PatchMetrics, patch_file};
use super::content::PatchBytes;
use super::files::{MAX_PATCH_FILES, PatchFile};
use super::leases::Key;
use super::revision::{PatchRevision, first_ordinal, ordinal};
use super::{
    Changes, State, check_source, parse_review, patch_revision, read_source, valid_revision,
};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::DiffReader;
use crate::settings::RuntimeSources;

mod rows;

const FILES_PER_PAGE: u16 = 10;
const MAX_MATCHES: usize = 24;
// Keep space for envelope, numeric fields and cursor separately.
const MAX_MATCH_JSON_BYTES: usize = 224 * 1024;
const SEARCH_CURSOR: &[u8] = b"reviewq-changes-search-v1";

/// The query of the search route.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SearchQuery {
    revision: String,
    query: String,
    cursor: Option<String>,
    visible_file_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Position {
    review: String,
    revision: String,
    settings: u64,
    query: [u8; 32],
    visible_file: Option<String>,
    page: u32,
    ordinal: u32,
    offset: usize,
    file_id: Option<String>,
    etag: Option<String>,
    checked_visible: bool,
    partial: bool,
    narrow: bool,
}

struct PatchSearchRequest {
    revision: String,
    query: String,
    visible_file: Option<String>,
    cursor: Option<PatchSearchCursor>,
}

#[derive(Clone)]
struct PatchSearchCursor {
    /// Zero denotes the optional visible file pass.
    page: u32,
    ordinal: u32,
    offset: usize,
    file_id: Option<String>,
    etag: Option<String>,
    checked_visible: bool,
    partial: bool,
    narrow: bool,
}

struct PatchSearchPage {
    revision: PatchRevision,
    items: Vec<PatchSearchMatch>,
    next: Option<PatchSearchCursor>,
    partial: bool,
}

struct PatchSearchMatch {
    file_id: String,
    patch_etag: String,
    old_path: String,
    new_path: String,
    side: PatchSide,
    line: u32,
    hunk: usize,
    source_start: usize,
    source_end: usize,
    snippet: String,
    highlight_start: usize,
    highlight_end: usize,
}

#[derive(Clone)]
pub(super) struct SearchPage {
    pattern: Regex,
    pattern_bytes: usize,
    resume_file: u32,
    resume_offset: usize,
    resume_id: Option<String>,
    resume_etag: Option<String>,
    required_file: Option<String>,
    skip_file: Option<u32>,
}

impl SearchPage {
    pub(super) fn includes(&self, ordinal: u32) -> bool {
        ordinal >= self.resume_file && self.skip_file != Some(ordinal)
    }

    pub(super) fn rows(&self, ordinal: u32, limit: usize) -> Rows<'_> {
        let after = if ordinal == self.resume_file {
            self.resume_offset
        } else {
            0
        };
        Rows::new(&self.pattern, self.pattern_bytes, after, limit)
    }
}

pub(super) struct FileSearch {
    pub file: PatchFile,
    pub metrics: PatchMetrics,
    pub ordinal: u32,
    pub matches: Matches,
}

#[derive(Default)]
pub(super) struct SearchBatch {
    pub files: u32,
    pub continuation: Option<SearchContinuation>,
    hits: Vec<PatchSearchMatch>,
    json_bytes: usize,
    checked_visible: bool,
    partial: bool,
}

impl SearchBatch {
    pub(super) fn remaining(&self) -> usize {
        MAX_MATCHES - self.hits.len()
    }

    async fn from_patch(
        search: &SearchPage,
        ordinal: u32,
        patch: PatchBytes,
    ) -> Result<Self, Error> {
        let mut batch = Self {
            files: 1,
            ..Self::default()
        };
        let metrics = patch.file.metrics.clone().ok_or(Error::Unavailable)?;
        let mut rows = search.rows(ordinal, batch.remaining());
        let mut offset = 0;
        while offset < metrics.byte_length {
            let length = (64 * 1024).min(metrics.byte_length - offset);
            let chunk = patch.body.read(offset, length).await?;
            rows.part(&chunk);
            offset += length;
        }
        batch.add(
            search,
            FileSearch {
                file: patch.file,
                metrics,
                ordinal,
                matches: rows.finish(),
            },
        )?;
        Ok(batch)
    }

    pub(super) fn add(&mut self, query: &SearchPage, result: FileSearch) -> Result<(), Error> {
        let FileSearch {
            file,
            metrics,
            ordinal,
            matches,
        } = result;
        if query
            .required_file
            .as_ref()
            .is_some_and(|required| *required != file.id)
        {
            return Ok(());
        }
        self.checked_visible = query.required_file.is_some();
        if ordinal == query.resume_file
            && (query
                .resume_etag
                .as_ref()
                .is_some_and(|tag| *tag != metrics.etag)
                || query.resume_id.as_ref().is_some_and(|id| *id != file.id))
        {
            return Err(Error::StaleRevision);
        }
        if file.availability == PatchAvailability::Binary {
            return Ok(());
        }
        if file.availability != PatchAvailability::Complete {
            self.partial = true;
            return Ok(());
        }
        self.partial |= metrics.line_changes.is_none();
        let mut next = matches.next_offset;
        let paths_bytes = 2 * (file.old_path.len() + file.new_path.len());
        for hit in matches.hits {
            let charge = 384 + paths_bytes + 6 * hit.snippet.len();
            if charge > MAX_MATCH_JSON_BYTES - self.json_bytes {
                next = Some(hit.start);
                break;
            }
            self.json_bytes += charge;
            self.hits.push(PatchSearchMatch {
                file_id: file.id.clone(),
                patch_etag: metrics.etag.clone(),
                old_path: file.old_path.clone(),
                new_path: file.new_path.clone(),
                side: hit.side,
                line: hit.line,
                hunk: hit.hunk,
                source_start: hit.start,
                source_end: hit.end,
                snippet: hit.snippet,
                highlight_start: hit.highlight_start,
                highlight_end: hit.highlight_end,
            });
        }
        if let Some(offset) = next {
            self.continuation = Some(SearchContinuation {
                ordinal,
                offset,
                file_id: file.id,
                etag: metrics.etag,
            });
        }
        Ok(())
    }
}

pub(super) struct SearchContinuation {
    ordinal: u32,
    offset: usize,
    file_id: String,
    etag: String,
}

impl Changes<'_> {
    /// One page of matches of `query.query` in the revision's patches.
    pub async fn search(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: SearchQuery,
    ) -> Result<PatchSearchResponse, Error> {
        let review_id = parse_review(review)?;
        if !valid_revision(&query.revision)
            || query.query.is_empty()
            || query.query.len() > 256
            || query.query.contains('\n')
            || query
                .visible_file_id
                .as_deref()
                .is_some_and(|file| FileId::new(file).is_err())
        {
            return Err(Error::InvalidRequest);
        }
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        let settings = source.context.revision.get();
        let fingerprint: [u8; 32] = Sha256::digest(query.query.as_bytes()).into();
        let core = self.core;
        let cursor = if let Some(cursor) = &query.cursor {
            let position: Position = core.decode_cursor(SEARCH_CURSOR, cursor)?;
            if position.review != review
                || position.revision != query.revision
                || position.settings != settings
                || position.query != fingerprint
                || position.visible_file != query.visible_file_id
            {
                return Err(Error::CursorExpired);
            }
            Some(PatchSearchCursor {
                page: position.page,
                ordinal: position.ordinal,
                offset: position.offset,
                file_id: position.file_id,
                etag: position.etag,
                checked_visible: position.checked_visible,
                partial: position.partial,
                narrow: position.narrow,
            })
        } else {
            None
        };
        let response = source
            .state()?
            .search_patches(
                source.value.identity.clone(),
                PatchSearchRequest {
                    revision: query.revision,
                    query: query.query,
                    visible_file: query.visible_file_id.clone(),
                    cursor,
                },
            )
            .await?;
        check_source(core, sources, &actor, &review_id, &source).await?;
        let coverage = match (response.next.is_some(), response.partial) {
            (true, _) => PatchSearchCoverage::Reading,
            (false, true) => PatchSearchCoverage::Limited,
            (false, false) => PatchSearchCoverage::Complete,
        };
        let next = response
            .next
            .map(|next| {
                let position = Position {
                    review: review.to_owned(),
                    revision: response.revision.id.clone(),
                    settings,
                    query: fingerprint,
                    visible_file: query.visible_file_id,
                    page: next.page,
                    ordinal: next.ordinal,
                    offset: next.offset,
                    file_id: next.file_id,
                    etag: next.etag,
                    checked_visible: next.checked_visible,
                    partial: next.partial,
                    narrow: next.narrow,
                };
                PageCursor::new(&core.encode_cursor(SEARCH_CURSOR, &position)?)
                    .map_err(|_| Error::Internal)
            })
            .transpose()?;
        let items = response
            .items
            .into_iter()
            .map(hit)
            .collect::<Result<_, _>>()?;
        Ok(Success {
            cursor: source.cursor,
            data: PatchSearch {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&response.revision.id)?,
                page: Page::new(items, next).ok_or(Error::Internal)?,
                coverage,
            },
        })
    }
}

impl State {
    async fn search_patches(
        &self,
        source: MrIdentity,
        request: PatchSearchRequest,
    ) -> Result<PatchSearchPage, Error> {
        let visible = request
            .visible_file
            .as_deref()
            .map(|id| ordinal(id).ok_or(Error::InvalidRequest))
            .transpose()?;
        let mut position = request.cursor.unwrap_or(PatchSearchCursor {
            page: u32::from(visible.is_none()),
            ordinal: 0,
            offset: 0,
            file_id: None,
            etag: None,
            checked_visible: false,
            partial: false,
            narrow: false,
        });
        let revision = self
            .patch_revision(&source, Some(&request.revision))
            .await?;
        let search = SearchPage {
            pattern: RegexBuilder::new(&regex::escape(&request.query))
                .case_insensitive(true)
                .build()
                .map_err(|_| Error::Internal)?,
            // Unicode simple folding preserves scalar count but can change UTF-8 width.
            pattern_bytes: 4 * request.query.chars().count(),
            resume_file: position.ordinal,
            resume_offset: position.offset,
            resume_id: position.file_id.take(),
            resume_etag: position.etag.take(),
            required_file: request.visible_file.filter(|_| position.page == 0),
            skip_file: visible.filter(|_| position.checked_visible && position.page != 0),
        };
        let visible_pass = position.page == 0;
        let first = if visible_pass {
            visible.ok_or(Error::CursorExpired)?
        } else {
            first_ordinal(position.page, FILES_PER_PAGE)?
        };
        let mut ordinal = first;
        let (batch, mut next) = if visible_pass {
            let key = Key {
                source: source.clone(),
                revision: revision.id.clone(),
                file: search.required_file.clone().ok_or(Error::CursorExpired)?,
            };
            let known = if let Some(patch) = self.leases.leased_patch(&key).await {
                Some(patch)
            } else {
                self.leases.indexed_patch(&key).await
            };
            if let Some(patch) = known {
                (
                    Some(SearchBatch::from_patch(&search, first, patch).await?),
                    None,
                )
            } else {
                self.search_diff_page(&source, &revision.id, first, 1, &search)
                    .await?
            }
        } else if position.narrow {
            ordinal = position.ordinal.max(first);
            self.search_diff_page(&source, &revision.id, ordinal, 1, &search)
                .await?
        } else {
            let (batch, next) = self
                .search_diff_page(
                    &source,
                    &revision.id,
                    position.page,
                    FILES_PER_PAGE,
                    &search,
                )
                .await?;
            if batch.is_none() {
                position.narrow = true;
                ordinal = position.ordinal.max(first);
                self.search_diff_page(&source, &revision.id, ordinal, 1, &search)
                    .await?
            } else {
                (batch, next)
            }
        };
        let (_, provider_count) = self.diff_state(&source, Some(&revision.id)).await?;
        let batch = match batch {
            Some(batch) => batch,
            None => {
                position.partial = true;
                // The provider's pagination headers survived the body cap.
                SearchBatch {
                    files: 1,
                    ..SearchBatch::default()
                }
            }
        };
        if position.offset != 0
            && (ordinal - 1 + batch.files < position.ordinal
                || (visible_pass && !batch.checked_visible))
        {
            return Err(Error::StaleRevision);
        }
        position.partial |= batch.partial;
        position.checked_visible |= batch.checked_visible;
        let continuation = if let Some(more) = batch.continuation {
            position.ordinal = more.ordinal;
            position.offset = more.offset;
            position.file_id = Some(more.file_id);
            position.etag = Some(more.etag);
            Some(position.clone())
        } else if visible_pass {
            position.page = 1;
            position.ordinal = 0;
            position.offset = 0;
            Some(position.clone())
        } else {
            let seen = ordinal - 1 + batch.files;
            position.partial |= next.is_none() && provider_count.is_some_and(|total| total > seen);
            if position.narrow && next.is_some() {
                if seen >= MAX_PATCH_FILES {
                    position.partial = true;
                    next = None;
                } else if seen % u32::from(FILES_PER_PAGE) == 0 {
                    next = Some(position.page + 1);
                    position.narrow = false;
                } else {
                    position.ordinal = seen + 1;
                    position.offset = 0;
                    return Ok(PatchSearchPage {
                        revision,
                        items: batch.hits,
                        partial: position.partial,
                        next: Some(position),
                    });
                }
            }
            if let Some(next) = next {
                if first_ordinal(next, FILES_PER_PAGE).is_ok() {
                    position.page = next;
                    position.ordinal = 0;
                    position.offset = 0;
                    Some(position.clone())
                } else {
                    position.partial = true;
                    None
                }
            } else {
                None
            }
        };
        Ok(PatchSearchPage {
            revision,
            items: batch.hits,
            partial: position.partial,
            next: continuation,
        })
    }

    async fn search_diff_page(
        &self,
        source: &MrIdentity,
        revision: &str,
        page: u32,
        limit: u16,
        search: &SearchPage,
    ) -> Result<(Option<SearchBatch>, Option<u32>), Error> {
        let first = first_ordinal(page, limit)?;
        let search = search.clone();
        let reads = self.reads.clone();
        let (batch, next) = self
            .read_page(source, revision, page, limit, move |body| {
                find_matches(reads.diff_reader(body), first, limit, search)
            })
            .await?;
        let batch = match batch {
            Ok(batch) => batch,
            Err(Error::PayloadTooLarge) => return Ok((None, next)),
            Err(error) => return Err(error),
        };
        if next.is_some() && batch.files != u32::from(limit) {
            return Err(Error::Unavailable);
        }
        Ok((Some(batch), next))
    }
}

/// Searches up to `limit` files of one page, numbered from `first`, reading each body once
/// as a stream.
fn find_matches(
    mut reader: Box<dyn DiffReader>,
    first: u32,
    limit: u16,
    search: SearchPage,
) -> Result<SearchBatch, Error> {
    let mut batch = SearchBatch::default();
    while batch.files < u32::from(limit) {
        let ordinal = first + batch.files;
        if !search.includes(ordinal) || batch.continuation.is_some() {
            if !reader.skip()? {
                break;
            }
            batch.files += 1;
            continue;
        }
        let mut hunt = search.rows(ordinal, batch.remaining());
        let mut scanned = None;
        let Some(facts) = reader.next_file(&mut |string| {
            scanned = Some(scan(string, &mut hunt)?);
            Ok(())
        })?
        else {
            break;
        };
        batch.files += 1;
        let (metrics, coverage) = scanned.ok_or(Error::Unavailable)?;
        batch.add(
            &search,
            FileSearch {
                file: patch_file(ordinal, facts, &metrics, coverage),
                metrics,
                ordinal,
                matches: hunt.finish(),
            },
        )?;
    }
    reader.finish()?;
    Ok(batch)
}

fn scan(
    mut string: impl Read,
    hunt: &mut Rows<'_>,
) -> Result<(PatchMetrics, PatchAvailability), Error> {
    let mut metrics = BodyScan::new();
    let mut bytes = [0; 64 * 1024];
    let mut prefix = [0; 16];
    loop {
        let read = string.read(&mut bytes).map_err(|_| Error::Unavailable)?;
        if read == 0 {
            break;
        }
        let chunk = &bytes[..read];
        if metrics.length < prefix.len() {
            let n = (prefix.len() - metrics.length).min(read);
            prefix[metrics.length..metrics.length + n].copy_from_slice(&chunk[..n]);
        }
        metrics.inspect(chunk);
        hunt.part(chunk);
    }
    let (metrics, _, coverage) = metrics.finish(&prefix);
    Ok((metrics, coverage))
}

fn hit(hit: PatchSearchMatch) -> Result<dto::PatchSearchMatch, Error> {
    let count = |value: usize| SafeCount::new(value as u64).ok_or(Error::Internal);
    Ok(dto::PatchSearchMatch {
        file_id: FileId::new(&hit.file_id).map_err(|_| Error::Internal)?,
        patch_etag: PatchETag::new(&hit.patch_etag).map_err(|_| Error::Internal)?,
        old_path: hit.old_path,
        new_path: hit.new_path,
        side: hit.side,
        line: count(hit.line as usize)?,
        hunk: count(hit.hunk)?,
        source_start: count(hit.source_start)?,
        source_end: count(hit.source_end)?,
        snippet: hit.snippet,
        highlight_start: count(hit.highlight_start)?,
        highlight_end: count(hit.highlight_end)?,
    })
}
