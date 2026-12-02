//! A revision's file index, one page at a time, the inline preview of small patches, finding a
//! file by the digest of its paths, and the selected file.

use std::sync::Arc;

use reviewq_protocol::api::changes::{self as dto, PatchAvailability};
use reviewq_protocol::ids::numbers::{Revision, SafeCount};
use reviewq_protocol::ids::{FileId, PatchETag, PatchRevision as RevisionId, ReviewId};
use reviewq_protocol::reply::{Page, Success};

use super::body::{BodyPolicy, PatchMetrics, Selection};
use super::content::PatchRead;
use super::leases::{IndexKey, IndexedPage, Key};
use super::revision::{PatchRevision, SourcePage, file_lookup_key, first_ordinal, ordinal};
use super::{
    ChangeQuery, Changes, FILE_CURSOR, Position, State, check_source, encode, parse_review,
    patch_revision, read_source,
};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::{DiffPageResponse, DiffReader};
use crate::settings::RuntimeSources;

/// The most files ReviewQ reads of one merge request.
pub const MAX_PATCH_FILES: u32 = 10_000;
/// A patch shown inline whole has at most these bytes, rows and bytes in its longest row.
const INLINE_LIMIT: usize = 128 * 1024;
const INLINE_ROWS: usize = 20_000;
const INLINE_ROW_BYTES: usize = 16 * 1024;
const SELECTION_CURSOR: &[u8] = b"reviewq-changes-selection-v1";

/// One selection verified against the diff pages, with an optional small whole-file projection.
pub(super) struct SelectedPatch {
    pub revision: PatchRevision,
    pub file: PatchFile,
    pub ordinal: u32,
    pub next: Option<u32>,
    pub text: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum PatchFileSelection {
    Exact(String),
    PathHint(String),
}

impl PatchFileSelection {
    pub(super) fn key(&self) -> &str {
        match self {
            Self::Exact(key) | Self::PathHint(key) => key,
        }
    }
}

/// Optional original bytes from this verified file page.
#[derive(Clone, Copy, Debug)]
pub(super) enum PatchPagePreview {
    Selected,
    Start,
    End,
}

#[derive(Clone, Debug)]
pub struct PatchFile {
    pub id: String,
    pub old_path: String,
    pub new_path: String,
    pub renamed: bool,
    pub created: bool,
    pub deleted: bool,
    pub availability: PatchAvailability,
    pub metrics: Option<PatchMetrics>,
    /// Original UTF-8 projected only for an explicitly requested page edge.
    pub preview: Option<String>,
}

impl Changes<'_> {
    /// One page of the revision's files.
    pub async fn files(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: ChangeQuery,
    ) -> Result<dto::PatchFileIndexResponse, Error> {
        let review_id = parse_review(review)?;
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        if query.file_path_hint.is_some()
            && (query.preferred_file_id.is_some()
                || query.cursor.is_some()
                || query.revision.is_none())
        {
            return Err(Error::InvalidRequest);
        }
        let selected = query
            .file_path_hint
            .clone()
            .map(PatchFileSelection::PathHint)
            .or_else(|| {
                query
                    .preferred_file_id
                    .clone()
                    .map(PatchFileSelection::Exact)
            });
        if selected
            .as_ref()
            .is_some_and(|file| file.key().is_empty() || file.key().len() > 80)
        {
            return Err(Error::InvalidRequest);
        }
        let preview = match (
            query.preview_edge.as_deref(),
            query.include_selected_preview,
        ) {
            (None, None) => None,
            (None, Some(1)) if query.cursor.is_none() => Some(PatchPagePreview::Selected),
            (Some("start"), None) if query.cursor.is_some() => Some(PatchPagePreview::Start),
            (Some("end"), None) if query.cursor.is_some() => Some(PatchPagePreview::End),
            _ => return Err(Error::InvalidRequest),
        };
        let (limit, page, revision) = query.position(
            self.core,
            FILE_CURSOR,
            &review_id,
            source.context.revision.get(),
            10,
        )?;
        let response = source
            .state()?
            .files(
                source.value.identity.clone(),
                revision,
                page,
                limit,
                selected,
                preview,
            )
            .await?;
        check_source(self.core, sources, &actor, &review_id, &source).await?;
        let position = |page| Position {
            review: review.to_owned(),
            settings: source.context.revision.get(),
            revision: response.revision.id.clone(),
            page,
            limit,
        };
        let next = encode(self.core, FILE_CURSOR, response.next_page.map(position))?;
        let previous = (response.page > 1).then(|| position(response.page - 1));
        let previous_cursor = encode(self.core, FILE_CURSOR, previous)?;
        let revision = patch_revision(&response.revision.id)?;
        let items = response
            .items
            .into_iter()
            .map(|file| file_metadata(review, &revision, file))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Success {
            cursor: source.cursor,
            data: dto::PatchFileIndex {
                revision,
                settings_revision: Some(source.context.revision),
                base_sha: response.revision.base.clone(),
                start_sha: response.revision.start.clone(),
                head_sha: response.revision.head.clone(),
                page_number: SafeCount::new(u64::from(response.page)).ok_or(Error::Internal)?,
                previous_cursor,
                page: Page::new(items, next).ok_or(Error::Internal)?,
            },
        })
    }

    /// One file of the revision by its ordinal, with its text when it is small.
    pub async fn selected(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: ChangeQuery,
    ) -> Result<dto::SelectedPatchResponse, Error> {
        let review_id = parse_review(review)?;
        if query.file_path_hint.is_some() == query.cursor.is_some()
            || query.revision.is_none()
            || query.preferred_file_id.is_some()
            || query.limit.is_some()
            || query.preview_edge.is_some()
            || query
                .file_path_hint
                .as_ref()
                .is_some_and(|hint| hint.is_empty() || hint.len() > 80)
        {
            return Err(Error::InvalidRequest);
        }
        let hint = query.file_path_hint.clone();
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        let settings = source.context.revision.get();
        let (_, ordinal, revision) =
            query.position(self.core, SELECTION_CURSOR, &review_id, settings, 1)?;
        let result = source
            .state()?
            .selected(
                source.value.identity.clone(),
                revision.ok_or(Error::InvalidRequest)?,
                ordinal,
                hint,
            )
            .await?;
        check_source(self.core, sources, &actor, &review_id, &source).await?;
        let cursor = |page: Option<u32>| {
            encode(
                self.core,
                SELECTION_CURSOR,
                page.map(|page| Position {
                    review: review.to_owned(),
                    settings,
                    revision: result.revision.id.clone(),
                    page,
                    limit: 1,
                }),
            )
        };
        Ok(Success {
            cursor: source.cursor,
            data: dto::SelectedPatch {
                settings_revision: Revision::try_from(settings).map_err(|_| Error::Internal)?,
                previous_cursor: cursor((result.ordinal > 1).then(|| result.ordinal - 1))?,
                next_cursor: cursor(result.next)?,
                ordinal: SafeCount::new(u64::from(result.ordinal)).ok_or(Error::Internal)?,
                file: file_metadata(review, &patch_revision(&result.revision.id)?, result.file)?,
                text: result.text,
            },
        })
    }
}

impl State {
    async fn files(
        &self,
        source: MrIdentity,
        revision: Option<String>,
        page: u32,
        limit: u16,
        selected_file: Option<PatchFileSelection>,
        preview: Option<PatchPagePreview>,
    ) -> Result<SourcePage<PatchFile>, Error> {
        if !(1..=10).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let selected = selected_file.as_ref().map(PatchFileSelection::key);
        let first_choice = selected
            .map(|id| ordinal(id).ok_or(Error::InvalidRequest))
            .transpose()?;
        let page = if page == 1 {
            first_choice.map_or(page, |ordinal| 1 + (ordinal - 1) / u32::from(limit))
        } else {
            page
        };
        let current = self.patch_revision(&source, revision.as_deref()).await?;
        let (_place, slot) = self
            .leases
            .index(IndexKey {
                source: source.clone(),
                revision: current.id.clone(),
                offset: (page, limit),
                preferred: selected_file.clone(),
            })
            .await?;
        let indexed = slot
            .get_or_try_init(|| async {
                if selected.is_some() || page == 1 || limit == 1 {
                    self.leases
                        .prepare(&source, &current.id, first_choice)
                        .await;
                }
                let mut selection = Selection {
                    source: source.clone(),
                    revision: current.id.clone(),
                    preferred: selected.map(str::to_owned),
                    default: page == 1 || limit == 1,
                    read: PatchRead::Range(None),
                    policy: BodyPolicy::Lease,
                };
                let (mut scan, mut next) = self.scan_diffs(page, limit, &selection).await?;
                let mut page = page;
                if selected
                    .is_some_and(|file| !scan.files.iter().any(|candidate| candidate.id == file))
                {
                    let Some(PatchFileSelection::PathHint(hint)) = &selected_file else {
                        return Err(Error::NotFound);
                    };
                    // Catalog order can differ from diff page order. Only a diff page's file ID may
                    // address patch bytes or determine the selected file's position.
                    let (located_page, file) = self
                        .find_diff_file(&source, page, limit, hint, &scan.files)
                        .await?;
                    self.leases
                        .prepare(&source, &current.id, ordinal(&file))
                        .await;
                    page = located_page;
                    selection.preferred = Some(file.clone());
                    selection.default = false;
                    (scan, next) = self.scan_diffs(page, limit, &selection).await?;
                    if !scan.files.iter().any(|candidate| candidate.id == file) {
                        return Err(Error::NotFound);
                    }
                }
                self.patch_revision(&source, Some(&current.id)).await?;
                let mut selected = None;
                if let Some((file, body)) = scan.selected
                    && let Ok(slot) = self
                        .leases
                        .slot(Key {
                            source,
                            revision: current.id.clone(),
                            file: file.id.clone(),
                        })
                        .await
                {
                    let body = Arc::new(body);
                    if let Some(bytes) = body.memory()
                        && !bytes.is_empty()
                        && file.metrics.as_ref().is_some_and(previewable)
                        && let Some(index) = scan.files.iter().position(|item| item.id == file.id)
                    {
                        selected = Some((index, Arc::downgrade(&body)));
                    }
                    let _ = slot
                        .get_or_try_init(|| async {
                            self.patch_bytes(current.clone(), file, body, selection)
                        })
                        .await?;
                }
                Ok(IndexedPage {
                    page: SourcePage {
                        revision: current,
                        items: scan.files,
                        page,
                        next_page: next,
                    },
                    small: scan.small,
                    selected,
                })
            })
            .await?;
        indexed.for_reader(preview)
    }

    async fn selected(
        &self,
        source: MrIdentity,
        revision: String,
        ordinal: u32,
        hint: Option<String>,
    ) -> Result<SelectedPatch, Error> {
        // The diff page index validates the exact file identity and brackets its scan
        // with ref checks. A matching lease owns the bytes from that same scan.
        let page = self
            .files(
                source.clone(),
                Some(revision.clone()),
                ordinal,
                1,
                hint.map(PatchFileSelection::PathHint),
                Some(PatchPagePreview::Selected),
            )
            .await?;
        let mut file = page.items.into_iter().next().ok_or(Error::NotFound)?;
        let mut text = file.preview.take();
        if text.is_none()
            && let Some(metrics) = &file.metrics
            && previewable(metrics)
            && let Some(patch) = self
                .leases
                .leased_patch(&Key {
                    source,
                    revision,
                    file: file.id.clone(),
                })
                .await
            && patch
                .file
                .metrics
                .as_ref()
                .is_some_and(|body| body.etag == metrics.etag)
        {
            let bytes = patch.body.read(0, metrics.byte_length).await?;
            text = Some(String::from_utf8(bytes).map_err(|_| Error::Unavailable)?);
        }
        Ok(SelectedPatch {
            revision: page.revision,
            file,
            ordinal: page.page,
            next: page.next_page,
            text,
        })
    }

    async fn find_diff_file(
        &self,
        source: &MrIdentity,
        guessed_page: u32,
        limit: u16,
        hint: &str,
        page_files: &[PatchFile],
    ) -> Result<(u32, String), Error> {
        let (_, digest) = hint.split_once('-').ok_or(Error::InvalidRequest)?;
        if let Some(file) = page_files
            .iter()
            .find(|file| matches_digest(&file.id, digest))
        {
            return Ok((guessed_page, file.id.clone()));
        }

        // A catalog hint may nominate the wrong diff page ordinal. Search ten paths at
        // a time even when the selection asks for only one result.
        let search_limit = 10;
        let mut page = 1;
        while first_ordinal(page, search_limit).is_ok() {
            if limit == search_limit && page == guessed_page {
                page += 1;
                continue;
            }
            let first = first_ordinal(page, search_limit)?;
            let DiffPageResponse {
                response: body,
                next,
            } = self
                .reads
                .diff_page(source.clone(), page, search_limit)
                .await?;
            let digest = digest.to_owned();
            let reads = self.reads.clone();
            let found = body
                .decode(move |body| {
                    find_file(reads.diff_reader(body), first, search_limit, &digest)
                })
                .await?;
            if let Some(id) = found {
                let ordinal = ordinal(&id).ok_or(Error::Unavailable)?;
                return Ok((1 + (ordinal - 1) / u32::from(limit), id));
            }
            let Some(next) = next else {
                break;
            };
            page = next;
        }
        Err(Error::NotFound)
    }
}

/// Whether a patch with `metrics` is small enough to show inline whole.
pub(super) fn previewable(metrics: &PatchMetrics) -> bool {
    metrics.byte_length <= INLINE_LIMIT
        && metrics.line_count <= INLINE_ROWS
        && metrics.max_line_bytes <= INLINE_ROW_BYTES
}

/// The ID of the one file of the page whose paths have `digest`, reading only paths.
pub(super) fn find_file(
    mut reader: Box<dyn DiffReader>,
    first: u32,
    limit: u16,
    digest: &str,
) -> Result<Option<String>, Error> {
    let mut ordinal = first;
    let mut found = None;
    while ordinal - first < u32::from(limit) {
        let Some((old, new)) = reader.next_paths()? else {
            break;
        };
        let id = file_lookup_key(ordinal, &old, &new);
        if matches_digest(&id, digest) {
            if found.is_some() {
                return Err(Error::Unavailable);
            }
            found = Some(id);
        }
        ordinal += 1;
    }
    reader.finish()?;
    Ok(found)
}

fn matches_digest(id: &str, digest: &str) -> bool {
    id.split_once('-').is_some_and(|(_, value)| value == digest)
}

fn file_metadata(
    review: &str,
    revision: &RevisionId,
    file: PatchFile,
) -> Result<dto::PatchFile, Error> {
    let availability = file.availability;
    let (byte_length, line_count, max_line_bytes, line_changes, patch_etag) = match file.metrics {
        Some(data) => (
            SafeCount::new(data.byte_length as u64),
            SafeCount::new(data.line_count as u64),
            SafeCount::new(data.max_line_bytes as u64),
            data.line_changes,
            PatchETag::new(&data.etag).ok(),
        ),
        None => (None, None, None, None, None),
    };
    Ok(dto::PatchFile {
        review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
        revision: revision.clone(),
        file_id: FileId::new(&file.id).map_err(|_| Error::Internal)?,
        old_path: file.old_path,
        new_path: file.new_path,
        renamed: file.renamed,
        created: file.created,
        deleted: file.deleted,
        availability,
        byte_length,
        line_count,
        max_line_bytes,
        additions: line_changes.and_then(|changes| SafeCount::new(changes.additions as u64)),
        deletions: line_changes.and_then(|changes| SafeCount::new(changes.deletions as u64)),
        patch_etag,
        preview: file.preview,
    })
}
