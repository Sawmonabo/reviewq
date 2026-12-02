//! The changes of one merge request: its revision, files, patches, source windows and search,
//! its discussions, note search and approvals. Every read goes through the Git hosting
//! connection's change reads, and keeps its bodies and observations in that connection's
//! `State` for the settings revision it was opened under.

use std::path::Path;
use std::sync::Arc;

use reviewq_protocol::ids::numbers::EventCursor;
use reviewq_protocol::ids::{PageCursor, PatchRevision as RevisionId, ReviewId};
use serde::{Deserialize, Serialize};

use crate::actor::Actor;
use crate::providers::git_hosting::provider::ChangeReads;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue::ReviewLookup;
use crate::settings::{ActiveSource, RuntimeSources};
use crate::{Core, Error};
use discussions::observations::DiscussionCache;
use leases::Leases;

pub use approvals::ApprovalQuery;
pub use content::{PatchContent, PatchRange, PatchRead};
pub use discussions::DiscussionQuery;
pub use files::MAX_PATCH_FILES;
pub use notes::{
    DestinationQuery, DiscussionEpoch, DiscussionEpochStore, DiscussionInvalidation,
    NoteSearchQuery,
};
pub use paths::{PatchPath, PathQuery};
pub use revision::{MAX_PATH_BYTES, PatchRevision, file_lookup_key, revision_from_refs, safe_path};
pub use search::SearchQuery;
pub use source::SourceQuery;

mod approvals;
mod body;
mod content;
pub mod discussions;
mod files;
mod flights;
mod leases;
mod notes;
mod paths;
mod revision;
mod search;
mod source;

const FILE_CURSOR: &[u8] = b"reviewq-changes-files-v1";
const DISCUSSION_CURSOR: &[u8] = b"reviewq-changes-discussions-v3";

/// What the changes pages do for a caller: the routes' bodies, over the running core and the
/// connection of the current settings.
pub struct Changes<'a> {
    core: &'a Core,
}

impl Core {
    pub fn changes(&self) -> Changes<'_> {
        Changes { core: self }
    }
}

/// One Git hosting connection's change reads, with the memory the changes pages keep for it
/// under one settings revision: leased patch bodies, diff pages in flight, and the discussion
/// observations its workflow reads share.
#[derive(Clone)]
pub struct State {
    reads: Arc<dyn ChangeReads>,
    leases: Leases,
    discussions: Arc<DiscussionCache>,
}

impl State {
    /// The memory for `reads`, with scratch files in the data directory beside the database.
    /// `discussions` is the cache the connection was opened with.
    pub fn new(
        core: &Core,
        reads: Arc<dyn ChangeReads>,
        discussions: Arc<DiscussionCache>,
    ) -> Result<Self, Error> {
        let data_dir = core
            .store()
            .folder()
            .path()
            .parent()
            .map(Path::to_owned)
            .ok_or(Error::Internal)?;
        Ok(Self {
            reads,
            leases: Leases::new(data_dir),
            discussions,
        })
    }

    /// The same reads with lease lists of their own: a re-read body shares the reads in flight
    /// and the source-read places, but holds no reference back to the leases that own it.
    fn refetch_only(&self) -> Self {
        Self {
            reads: self.reads.clone(),
            leases: self.leases.refetch_only(),
            discussions: self.discussions.clone(),
        }
    }
}

/// The query of the file index and selected-file routes.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeQuery {
    revision: Option<String>,
    limit: Option<u16>,
    cursor: Option<String>,
    preferred_file_id: Option<String>,
    file_path_hint: Option<String>,
    preview_edge: Option<String>,
    include_selected_preview: Option<u8>,
}

impl ChangeQuery {
    fn position(
        self,
        core: &Core,
        scope: &[u8],
        review: &ReviewId,
        settings: u64,
        max_limit: u16,
    ) -> Result<(u16, u32, Option<String>), Error> {
        let limit = self.limit.unwrap_or(max_limit);
        if !(1..=max_limit).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        if self
            .revision
            .as_deref()
            .is_some_and(|value| !valid_revision(value))
        {
            return Err(Error::InvalidRequest);
        }
        let Some(cursor) = self.cursor.as_deref() else {
            return Ok((limit, 1, self.revision));
        };
        let position: Position = core.decode_cursor(scope, cursor)?;
        if position.review != review.as_str()
            || position.settings != settings
            || !(1..=max_limit).contains(&position.limit)
            || position.limit != limit
            || self.revision.as_deref() != Some(&position.revision)
        {
            return Err(Error::CursorExpired);
        }
        Ok((position.limit, position.page, Some(position.revision)))
    }
}

#[derive(Deserialize, Serialize)]
struct Position {
    review: String,
    settings: u64,
    revision: String,
    page: u32,
    limit: u16,
}

/// The authorized review a change read is for, with the settings it was read under.
struct SelectedSource {
    value: ReviewSource,
    cursor: EventCursor,
    context: ActiveSource,
}

impl SelectedSource {
    /// The open connection's change reads; `Unavailable` when no Git hosting connection is
    /// open.
    fn state(&self) -> Result<&State, Error> {
        self.context.changes.as_deref().ok_or(Error::Unavailable)
    }
}

/// Whether `value` names a patch revision: 64 lowercase hexadecimal digits.
pub fn valid_revision(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn encode(
    core: &Core,
    scope: &[u8],
    position: Option<impl Serialize>,
) -> Result<Option<PageCursor>, Error> {
    position
        .map(|position| {
            PageCursor::new(&core.encode_cursor(scope, &position)?).map_err(|_| Error::Internal)
        })
        .transpose()
}

async fn read_source(
    core: &Core,
    sources: &RuntimeSources,
    actor: &Actor,
    review: &ReviewId,
) -> Result<SelectedSource, Error> {
    let context = sources.current().await?;
    let snapshot = core
        .authorized_source(actor.clone(), review.clone())
        .await?;
    let (settings, identity) = snapshot.value;
    if context.revision != settings {
        return Err(Error::StaleRevision);
    }
    Ok(SelectedSource {
        value: identity,
        cursor: snapshot.cursor,
        context,
    })
}

async fn check_source(
    core: &Core,
    sources: &RuntimeSources,
    actor: &Actor,
    review: &ReviewId,
    source: &SelectedSource,
) -> Result<(), Error> {
    let current = read_source(core, sources, actor, review).await?;
    if current.context.revision != source.context.revision {
        return Err(Error::StaleRevision);
    }
    if current.value.identity != source.value.identity {
        return Err(Error::NotFound);
    }
    if current.value.project_path != source.value.project_path {
        return Err(Error::StaleRevision);
    }
    Ok(())
}

fn parse_review(value: &str) -> Result<ReviewId, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}

fn patch_revision(value: &str) -> Result<RevisionId, Error> {
    RevisionId::new(value).map_err(|_| Error::Internal)
}
