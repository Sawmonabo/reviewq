//! A file's patch bytes: read from a lease, from the page that indexed them, or from the Git
//! host again, whole, by a byte range or as a source window; and the patch route.

use std::ops::Range;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::changes::PatchAvailability;
use reviewq_protocol::tools::deadlines::LONG;
use tokio::sync::Mutex;

use super::body::{BodyPolicy, Selection};
use super::files::PatchFile;
use super::leases::{Body, Key, Storage};
use super::revision::{PatchRevision, ordinal};
use super::source::{
    PatchSourcePage, PatchSourceRequest, PatchSourceTarget, PatchSourceWindow, SEEK_BEHIND_BYTES,
    SourceIndex, SourceRead,
};
use super::{Changes, State, check_source, parse_review, read_source};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::MrIdentity;
use crate::settings::RuntimeSources;

/// The most bytes one read of a large patch fetches again around what it needs.
pub(super) const READ_AHEAD_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct PatchBytes {
    pub revision: PatchRevision,
    pub file: PatchFile,
    pub body: Arc<dyn PatchContent>,
}

pub trait PatchContent: Send + Sync {
    /// Whether sequential consumers can read the complete body without upstream I/O.
    fn retained(&self) -> bool;

    fn covers(&self, offset: usize, length: usize) -> bool;

    fn read(&self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>>;

    fn source_window(
        &self,
        target: PatchSourceTarget,
    ) -> BoxFuture<'_, Result<PatchSourceWindow, Error>>;
}

#[derive(Clone, Copy)]
pub enum PatchRead {
    Full,
    Range(Option<PatchRange>),
    Source(PatchSourceTarget),
}

#[derive(Clone, Copy)]
pub enum PatchRange {
    From { start: usize, last: Option<usize> },
    Suffix(usize),
}

impl PatchRange {
    pub fn resolve(self, length: usize) -> Option<Range<usize>> {
        let (start, end) = match self {
            Self::From { start, last } => (
                start,
                last.map_or(length, |last| last.saturating_add(1).min(length)),
            ),
            Self::Suffix(suffix) => (length.saturating_sub(suffix), length),
        };
        (start < end).then_some(start..end)
    }
}

struct RereadPatch {
    state: State,
    selection: Selection,
    ordinal: u32,
    length: usize,
    etag: String,
    window: Mutex<Arc<Body>>,
    index: Arc<SourceIndex>,
}

impl RereadPatch {
    async fn read_cached(
        &self,
        window: &mut Arc<Body>,
        offset: usize,
        length: usize,
    ) -> Result<Vec<u8>, Error> {
        if !self.covers(offset, length) || length > READ_AHEAD_BYTES {
            return Err(Error::Internal);
        }
        if !window.covers(offset, length) {
            // The floor, checkpoint replay and packet all use this same verified
            // capture, even while another pane is requesting a distant packet.
            let overlap = SEEK_BEHIND_BYTES.min(READ_AHEAD_BYTES - length);
            let start = offset.saturating_sub(overlap);
            *window = Arc::new(Body::new(
                Storage::Window {
                    start,
                    bytes: Vec::new(),
                },
                None,
            ));
            let last = (start + READ_AHEAD_BYTES).min(self.length) - 1;
            let mut selection = self.selection.clone();
            selection.read = PatchRead::Range(Some(PatchRange::From {
                start,
                last: Some(last),
            }));
            self.state
                .patch_revision(&selection.source, Some(&selection.revision))
                .await?;
            let (file, fresh) = self.state.read_selected(self.ordinal, &selection).await?;
            if !file.metrics.is_some_and(|metrics| {
                metrics.etag == self.etag && metrics.byte_length == self.length
            }) {
                return Err(Error::PreconditionFailed);
            }
            *window = Arc::new(fresh);
        }
        window.read(offset, length).await
    }
}

impl PatchContent for RereadPatch {
    fn retained(&self) -> bool {
        false
    }

    fn covers(&self, offset: usize, length: usize) -> bool {
        offset <= self.length && length <= self.length - offset
    }

    fn read(&self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        Box::pin(async move {
            let mut window = self.window.lock().await;
            self.read_cached(&mut window, offset, length).await
        })
    }

    fn source_window(
        &self,
        target: PatchSourceTarget,
    ) -> BoxFuture<'_, Result<PatchSourceWindow, Error>> {
        Box::pin(async move {
            let mut window = self.window.lock().await;
            let mut reader = RereadSource {
                patch: self,
                window: &mut window,
            };
            self.index.window(&mut reader, target).await
        })
    }
}

struct RereadSource<'a> {
    patch: &'a RereadPatch,
    window: &'a mut Arc<Body>,
}

impl SourceRead for RereadSource<'_> {
    fn read(&mut self, offset: usize, length: usize) -> BoxFuture<'_, Result<Vec<u8>, Error>> {
        Box::pin(self.patch.read_cached(self.window, offset, length))
    }
}

impl Changes<'_> {
    /// The bytes of one complete patch, as `read` asks, after the review is checked again.
    pub async fn patch(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        revision: String,
        file: String,
        read: PatchRead,
    ) -> Result<PatchBytes, Error> {
        let review_id = parse_review(review)?;
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        let patch = source
            .state()?
            .read_patch(source.value.identity.clone(), revision, file, read)
            .await?;
        check_source(self.core, sources, &actor, &review_id, &source).await?;
        if patch.file.availability != PatchAvailability::Complete {
            return Err(Error::Unavailable);
        }
        Ok(patch)
    }
}

impl State {
    /// One window of the file's source rows, read from its leased body or read again.
    pub(super) async fn read_source_window(
        &self,
        source: MrIdentity,
        request: PatchSourceRequest,
    ) -> Result<PatchSourcePage, Error> {
        let _permit = reviewq_utils::wait::permit_until(
            &self.leases.source_reads,
            tokio::time::Instant::now() + LONG,
        )
        .await?;
        let key = Key {
            source: source.clone(),
            revision: request.revision.clone(),
            file: request.file_id.clone(),
        };
        let patch = self
            .read_patch(
                source,
                request.revision,
                request.file_id,
                PatchRead::Source(request.target),
            )
            .await?;
        let metrics = patch.file.metrics.ok_or(Error::Unavailable)?;
        if metrics.etag != request.etag {
            self.leases.discard_stale(&key, &request.etag).await;
            return Err(Error::PreconditionFailed);
        }
        let window = patch.body.source_window(request.target).await;
        if matches!(window, Err(Error::PreconditionFailed)) {
            self.leases.discard_stale(&key, &metrics.etag).await;
        }
        let window = window?;
        if window.total.byte != metrics.byte_length || window.total.row != metrics.line_count {
            return Err(Error::Internal);
        }
        Ok(PatchSourcePage {
            revision: patch.revision,
            file_id: patch.file.id,
            etag: metrics.etag,
            window,
        })
    }

    pub(super) async fn read_patch(
        &self,
        source: MrIdentity,
        revision: String,
        file: String,
        read: PatchRead,
    ) -> Result<PatchBytes, Error> {
        let ordinal = ordinal(&file).ok_or(Error::InvalidRequest)?;
        let current = self.patch_revision(&source, Some(&revision)).await?;
        let key = Key {
            source: source.clone(),
            revision,
            file: file.clone(),
        };
        if let Some(patch) = self.leases.indexed_patch(&key).await {
            return Ok(patch);
        }
        let mut selection = Selection {
            source,
            revision: current.id.clone(),
            preferred: Some(file),
            default: false,
            read,
            policy: BodyPolicy::Lease,
        };
        let slot = match self.leases.slot(key).await {
            Ok(slot) => slot,
            Err(Error::Busy) => {
                selection.policy = BodyPolicy::Uncached;
                let (file, body) = self.read_selected(ordinal, &selection).await?;
                return self.patch_bytes(current, file, Arc::new(body), selection);
            }
            Err(error) => return Err(error),
        };
        slot.get_or_try_init(|| async {
            let (file, body) = self.read_selected(ordinal, &selection).await?;
            self.patch_bytes(current, file, Arc::new(body), selection)
        })
        .await
        .cloned()
    }

    async fn read_selected(
        &self,
        ordinal: u32,
        selection: &Selection,
    ) -> Result<(PatchFile, Body), Error> {
        let (scan, _) = self.scan_diffs(ordinal, 1, selection).await?;
        self.patch_revision(&selection.source, Some(&selection.revision))
            .await?;
        if let Some(selected) = scan.selected {
            Ok(selected)
        } else if scan
            .files
            .iter()
            .any(|row| Some(row.id.as_str()) == selection.preferred.as_deref())
        {
            Err(Error::Unavailable)
        } else {
            Err(Error::NotFound)
        }
    }

    pub(super) fn patch_bytes(
        &self,
        revision: PatchRevision,
        file: PatchFile,
        body: Arc<Body>,
        mut selection: Selection,
    ) -> Result<PatchBytes, Error> {
        let body: Arc<dyn PatchContent> = if body.is_window() {
            let metrics = file.metrics.as_ref().ok_or(Error::Unavailable)?;
            let ordinal = ordinal(&file.id).ok_or(Error::Internal)?;
            selection.policy = BodyPolicy::ReadAhead;
            selection.preferred = Some(file.id.clone());
            selection.default = false;
            let index = body.index().ok_or(Error::Internal)?.clone();
            Arc::new(RereadPatch {
                state: self.refetch_only(),
                selection,
                ordinal,
                length: metrics.byte_length,
                etag: metrics.etag.clone(),
                window: Mutex::new(body),
                index,
            })
        } else {
            body
        };
        Ok(PatchBytes {
            revision,
            file,
            body,
        })
    }
}
