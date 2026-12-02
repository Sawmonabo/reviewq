//! The revision's changed paths, a page at a time, as the Git host lists them, and the paths
//! route.

use reviewq_protocol::api::changes as dto;
use reviewq_protocol::ids::{FileId, PageCursor, ReviewId};
use reviewq_protocol::reply::{Page, Success};
use serde::{Deserialize, Serialize};

use super::{Changes, check_source, parse_review, patch_revision, read_source, valid_revision};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::diffs::PatchPathCursor;
use crate::settings::RuntimeSources;

const PATH_CURSOR: &[u8] = b"reviewq-changes-paths-v1";

/// One changed file's paths, and the ID core gives the file at its place in the list.
#[derive(Debug)]
pub struct PatchPath {
    pub old_path: String,
    pub new_path: String,
    pub lookup_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathQuery {
    revision: String,
    cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Position {
    review_id: String,
    settings_revision: u64,
    revision: String,
    page: u32,
    after: String,
    partial: bool,
}

impl Changes<'_> {
    /// One page of the revision's changed paths, for the file tree.
    pub async fn paths(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: PathQuery,
    ) -> Result<dto::PatchPathsResponse, Error> {
        let core = self.core;
        let review_id = parse_review(review)?;
        if !valid_revision(&query.revision) {
            return Err(Error::InvalidRequest);
        }
        let source = read_source(core, sources, &actor, &review_id).await?;
        let settings_revision = source.context.revision.get();
        let cursor = if let Some(token) = query.cursor {
            let position: Position = core.decode_cursor(PATH_CURSOR, &token)?;
            if position.review_id != review
                || position.settings_revision != settings_revision
                || position.revision != query.revision
            {
                return Err(Error::CursorExpired);
            }
            Some(PatchPathCursor {
                page: position.page,
                after: position.after,
                partial: position.partial,
            })
        } else {
            None
        };
        let response = source
            .state()?
            .reads
            .diff_paths(
                source.value.identity.clone(),
                source.value.project_path.clone(),
                query.revision,
                cursor,
            )
            .await?;
        check_source(core, sources, &actor, &review_id, &source).await?;
        let next = response
            .next
            .map(|cursor| {
                let position = Position {
                    review_id: review.to_owned(),
                    settings_revision,
                    revision: response.revision.id.clone(),
                    page: cursor.page,
                    after: cursor.after,
                    partial: cursor.partial,
                };
                PageCursor::new(&core.encode_cursor(PATH_CURSOR, &position)?)
                    .map_err(|_| Error::Internal)
            })
            .transpose()?;
        let items = response
            .items
            .into_iter()
            .map(|path| {
                Ok(dto::PatchPath {
                    old_path: path.old_path,
                    new_path: path.new_path,
                    lookup_key: FileId::new(&path.lookup_key).map_err(|_| Error::Internal)?,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        Ok(Success {
            cursor: source.cursor,
            data: dto::PatchPaths {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&response.revision.id)?,
                partial: response.partial,
                page: Page::new(items, next).ok_or(Error::Internal)?,
            },
        })
    }
}
