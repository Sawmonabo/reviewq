//! A review's discussions as the changes pages read them: one page at a time, each kept in
//! the review's discussion observation and checked against the revision it was read for, and
//! the discussions route.

use std::sync::Arc;
use std::time::Instant;

use reviewq_protocol::api::changes::{self as dto, DiscussionResolution};
use reviewq_protocol::ids::ReviewId;
use reviewq_protocol::ids::numbers::{EventCursor, SafeCount};
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::reply::{Page, Success};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::deadlines::LONG;
use serde::{Deserialize, Serialize};

use super::notes::Scope;
use super::revision::{PatchRevision, revision_from_refs};
use super::{
    Changes, DISCUSSION_CURSOR, SelectedSource, State, check_source, encode, parse_review,
    patch_revision, read_source, valid_revision,
};
use crate::actor::Actor;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::diffs::DiffRevision;
use crate::providers::git_hosting::discussions::{
    Discussion, DiscussionAnchor, DiscussionLine, DiscussionPosition, DiscussionRows,
    DiscussionTarget, NoteAddress,
};
use crate::providers::git_hosting::links::LinkTarget;
use crate::providers::git_hosting::provider::GitHostingProvider;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::queue::{DiscussionInvalidation, discussion_epoch, invalidate_discussions};
use crate::settings;
use crate::{Core, Error};

mod drafts;
pub mod observations;
mod text;

pub(super) const DISCUSSION_LIMIT: u16 = 40;
const DISCUSSION_SMALL_LIMIT: u16 = 20;

/// The query of the discussions route.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiscussionQuery {
    revision: String,
    limit: Option<u16>,
    cursor: Option<String>,
    #[serde(default)]
    recheck: bool,
    anchor: Option<String>,
}

impl DiscussionQuery {
    /// `InvalidRequest` for a query no reader may send; the route checks it before sign-in.
    pub fn check(&self) -> Result<(), Error> {
        if !valid_revision(&self.revision)
            || (self.recheck && self.cursor.is_none())
            || self.anchor.as_ref().is_some_and(|id| {
                !self.recheck || id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
            })
        {
            return Err(Error::InvalidRequest);
        }
        Ok(())
    }
}

/// The review, revision and observation a discussion read belongs to.
pub struct DiscussionScope {
    pub revision: String,
    pub epoch: EventCursor,
    pub journal_head: EventCursor,
    pub observation: Option<String>,
}

pub(super) struct DiscussionPageRequest {
    pub(super) scope: DiscussionScope,
    pub(super) page: u32,
    pub(super) limit: u16,
    pub(super) allow_partial: bool,
}

pub(super) struct DiscussionPage {
    pub(super) revision: PatchRevision,
    pub(super) observation: String,
    pub(super) items: Arc<[Discussion]>,
    pub(super) next_page: Option<u32>,
    pub(super) limited: bool,
}

#[derive(Deserialize, Serialize)]
struct DiscussionCursor {
    scope: Scope,
    position: DiscussionPagePosition,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct DiscussionPagePosition {
    offset: u32,
    limit: u16,
    narrow_at: Option<u32>,
}

impl DiscussionPagePosition {
    fn page(self) -> Result<u32, Error> {
        (self.offset / u32::from(self.limit))
            .checked_add(1)
            .ok_or(Error::InvalidRequest)
    }

    fn number(self) -> u64 {
        match self.narrow_at.filter(|offset| *offset <= self.offset) {
            Some(cut) => {
                u64::from(cut / u32::from(DISCUSSION_LIMIT))
                    + u64::from((self.offset - cut) / u32::from(DISCUSSION_SMALL_LIMIT))
                    + 1
            }
            None => u64::from(self.offset / u32::from(self.limit)) + 1,
        }
    }

    fn resized(self, limit: u16) -> Self {
        if limit == self.limit {
            return self;
        }
        Self {
            limit,
            narrow_at: Some(self.offset),
            ..self
        }
    }

    fn previous(self) -> Option<Self> {
        let limit = if self.narrow_at == Some(self.offset) {
            DISCUSSION_LIMIT
        } else {
            self.limit
        };
        Some(Self {
            offset: self.offset.checked_sub(u32::from(limit))?,
            limit,
            ..self
        })
    }

    fn next(self) -> Option<Self> {
        let offset = self.offset.checked_add(u32::from(self.limit))?;
        let limit = if self.narrow_at == Some(offset) {
            DISCUSSION_SMALL_LIMIT
        } else {
            self.limit
        };
        Some(Self {
            offset,
            limit,
            ..self
        })
    }
}

impl Changes<'_> {
    /// One page of the review's discussions, with the text of its open notes when `with_text`
    /// asks for it on the first page. The route checks `query` before sign-in.
    pub async fn discussions(
        &self,
        sources: &settings::State,
        actor: Actor,
        review: &str,
        query: DiscussionQuery,
        with_text: bool,
    ) -> Result<dto::PatchDiscussionsResponse, Error> {
        let core = self.core;
        let review_id = parse_review(review)?;
        let source = read_source(core, sources, &actor, &review_id).await?;
        let include_text_projection = query.cursor.is_none() && with_text;
        let epoch = discussion_epoch(core, review_id.clone(), source.context.revision)
            .await?
            .cursor;
        let requested = query.limit.unwrap_or(DISCUSSION_LIMIT);
        if !(1..=DISCUSSION_LIMIT).contains(&requested) {
            return Err(Error::InvalidRequest);
        }
        let mut scope = Scope::new(&review_id, &source, query.revision, epoch);
        let position = if let Some(cursor) = query.cursor {
            let saved: DiscussionCursor = core.decode_cursor(DISCUSSION_CURSOR, &cursor)?;
            if query.recheck {
                // Open the same signed coordinate with today's authorized observation.
                scope.check_authority(&saved.scope)?;
            } else {
                scope = scope.continued(saved.scope)?;
            }
            if saved.position.limit != requested
                && !(query.limit.is_none() && saved.position.limit == DISCUSSION_SMALL_LIMIT)
            {
                return Err(Error::CursorExpired);
            }
            saved.position
        } else {
            DiscussionPagePosition {
                offset: 0,
                limit: requested,
                narrow_at: None,
            }
        };
        let read = async {
            let (response, limit) = read_discussion_page(
                &source,
                &scope,
                position.page()?,
                position.limit,
                query.limit.is_none(),
            )
            .await?;
            scope.observation = Some(response.observation.clone());
            let anchor = match query.anchor {
                Some(id) if !response.items.iter().any(|thread| thread.id == id) => {
                    recover_visible_discussion(&source, &scope, id).await?
                }
                _ => None,
            };
            Ok((response, limit, anchor))
        };
        let (response, limit, anchor) = match read.await {
            Err(error) if loses_access(&error) => {
                invalidate_discussions(
                    core,
                    review_id,
                    source.context.revision,
                    epoch,
                    DiscussionInvalidation::Denied,
                )
                .await?;
                return Err(error);
            }
            result => result?,
        };
        let position = position.resized(limit);
        let cursor = |position: Option<DiscussionPagePosition>| {
            encode(
                core,
                DISCUSSION_CURSOR,
                position.map(|position| DiscussionCursor {
                    scope: scope.clone(),
                    position,
                }),
            )
        };
        let next = cursor(response.next_page.and_then(|_| position.next()))?;
        let previous_cursor = cursor(position.previous())?;
        let web_url = source.value.web_url()?;
        let provider = sources.git_hosting()?;
        let items = anchor
            .iter()
            .chain(response.items.iter())
            .map(|row| discussion(row, &source, provider.as_ref(), &web_url))
            .collect::<Result<Vec<_>, _>>()?;
        let text_projections = if include_text_projection {
            text::project_page(&items).await
        } else {
            None
        };
        check_discussions(core, sources, &actor, &review_id, &source, epoch).await?;
        Ok(Success {
            cursor: source.cursor,
            data: dto::PatchDiscussions {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                revision: patch_revision(&response.revision.id)?,
                page_number: SafeCount::new(position.number()).ok_or(Error::Internal)?,
                previous_cursor,
                page: Page::new(items, next).ok_or(Error::Internal)?,
                text_projections,
            },
        })
    }
}

impl State {
    pub(super) async fn discussion_page(
        &self,
        source: MrIdentity,
        request: DiscussionPageRequest,
    ) -> Result<DiscussionPage, Error> {
        let DiscussionPageRequest {
            scope,
            page,
            limit,
            allow_partial,
        } = request;
        if page == 0 || page > 1000 || !(1..=50).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let (current, revision) = self.discussion_context(&source, &scope.revision).await?;
        let mr_id = revision.upstream_id;
        // One deadline for both waits for a place, so together they wait at most `LONG`.
        // It starts after the Git host call above, and nothing between the two waits awaits
        // the Git host, so it bounds only waiting.
        let deadline = tokio::time::Instant::now() + LONG;
        let (_place, observation) = self
            .discussions
            .observe(&source, mr_id, &scope, deadline)
            .await?;
        let (_page_place, slot) = observation.page(page, limit, deadline).await?;
        let cached = slot
            .get_or_try_init(|| async {
                let started = Instant::now();
                let raw = self
                    .reads
                    .discussions(source.clone(), revision, page, limit)
                    .await;
                let DiscussionRows { rows, next } = match raw {
                    Err(Error::PayloadTooLarge) => return Ok(None),
                    result => result?,
                };
                let mut items = Vec::with_capacity(rows.len());
                let mut fingerprint = Vec::with_capacity(rows.len());
                for row in rows {
                    fingerprint.push(row.fingerprint);
                    if let Some(item) = row.discussion {
                        items.push(item);
                    }
                }
                self.confirm_discussion_context(&source, &current.id, mr_id)
                    .await?;
                let weight = items
                    .iter()
                    .map(observations::discussion_bytes)
                    .sum::<usize>()
                    + fingerprint.capacity() * size_of::<Option<[u8; 32]>>();
                let limited = items.iter().any(|thread| thread.limited);
                items.retain(|thread| !thread.notes.is_empty());
                Ok::<_, Error>(Some(observations::Page {
                    items: Arc::from(items),
                    next,
                    weight,
                    limited,
                    fingerprint,
                    started,
                }))
            })
            .await?;
        self.discussions.check(&source, &scope, &observation)?;
        observation.trim()?;
        if cached.as_ref().map_or(!allow_partial || limit > 1, |page| {
            !allow_partial && page.limited
        }) {
            return Err(Error::PayloadTooLarge);
        }
        Ok(DiscussionPage {
            revision: current,
            observation: observation.id.clone(),
            items: cached
                .as_ref()
                .map_or_else(|| Arc::from([]), |page| page.items.clone()),
            next_page: cached
                .as_ref()
                .map_or_else(|| (page < 1000).then_some(page + 1), |page| page.next),
            limited: cached.as_ref().is_none_or(|page| page.limited),
        })
    }

    /// The revision `revision` names, read from the merge request row now, and the row's facts.
    pub(super) async fn discussion_context(
        &self,
        source: &MrIdentity,
        revision: &str,
    ) -> Result<(PatchRevision, DiffRevision), Error> {
        let facts = self.reads.revision(source.clone()).await?;
        let current = revision_from_refs(source, &facts.refs, Some(revision))?;
        Ok((current, facts))
    }

    pub(super) async fn confirm_discussion_context(
        &self,
        source: &MrIdentity,
        revision: &str,
        expected_id: Option<u64>,
    ) -> Result<(), Error> {
        let (_, facts) = self.discussion_context(source, revision).await?;
        if facts.upstream_id != expected_id {
            return Err(Error::StaleRevision);
        }
        Ok(())
    }
}

/// A draft or a read of one that no longer matches what the observation saw: the observation
/// is gone.
pub fn lost_observation(error: Error) -> Error {
    if error.refuses_access() || matches!(error, Error::NotFound | Error::PayloadTooLarge) {
        Error::CursorExpired
    } else {
        error
    }
}

async fn recover_visible_discussion(
    source: &SelectedSource,
    scope: &Scope,
    id: String,
) -> Result<Option<Discussion>, Error> {
    let result = source
        .state()?
        .read_discussion_target(
            source.value.identity.clone(),
            scope.provider()?,
            NoteAddress::Published(id),
        )
        .await;
    match result {
        Ok(DiscussionTarget::Published(thread)) => Ok(Some(thread)),
        Err(Error::NotFound | Error::PayloadTooLarge) => Ok(None),
        Err(error) => Err(error),
        Ok(DiscussionTarget::Draft(_)) => Err(Error::Internal),
    }
}

async fn read_discussion_page(
    source: &SelectedSource,
    scope: &Scope,
    page: u32,
    limit: u16,
    adaptive: bool,
) -> Result<(DiscussionPage, u16), Error> {
    let state = source.state()?;
    let identity = &source.value.identity;
    let request = |page, limit| -> Result<DiscussionPageRequest, Error> {
        Ok(DiscussionPageRequest {
            scope: scope.provider()?,
            page,
            limit,
            allow_partial: false,
        })
    };
    match state
        .discussion_page(identity.clone(), request(page, limit)?)
        .await
    {
        Err(Error::PayloadTooLarge) if adaptive && limit == DISCUSSION_LIMIT => {
            // Both limits divide the same upstream offset, including after a cursor.
            let factor = u32::from(DISCUSSION_LIMIT / DISCUSSION_SMALL_LIMIT);
            let page = page
                .checked_sub(1)
                .and_then(|offset| offset.checked_mul(factor))
                .and_then(|offset| offset.checked_add(1))
                .ok_or(Error::InvalidRequest)?;
            let response = state
                .discussion_page(identity.clone(), request(page, DISCUSSION_SMALL_LIMIT)?)
                .await?;
            Ok((response, DISCUSSION_SMALL_LIMIT))
        }
        result => Ok((result?, limit)),
    }
}

pub(super) async fn check_discussions(
    core: &Core,
    sources: &settings::State,
    actor: &Actor,
    review: &ReviewId,
    source: &SelectedSource,
    epoch: EventCursor,
) -> Result<(), Error> {
    check_source(core, sources, actor, review, source).await?;
    let current = discussion_epoch(core, review.clone(), source.context.revision).await?;
    if current.cursor != epoch {
        return Err(Error::CursorExpired);
    }
    if current.denied {
        invalidate_discussions(
            core,
            review.clone(),
            source.context.revision,
            epoch,
            DiscussionInvalidation::Restored,
        )
        .await?;
        return Err(Error::CursorExpired);
    }
    Ok(())
}

pub(super) fn loses_access(error: &Error) -> bool {
    error.refuses_access() || *error == Error::NotFound
}

pub(super) fn discussion(
    discussion: &Discussion,
    source: &SelectedSource,
    provider: &dyn GitHostingProvider,
    mr_web_url: &str,
) -> Result<dto::PatchDiscussion, Error> {
    let context = &source.context;
    let web_url = match discussion.notes.first() {
        Some(first) => note_link(provider, &source.value, first.id)?,
        None => mr_web_url.to_string(),
    };
    let ours = |id: Option<u64>| {
        id.is_some_and(|id| {
            context.gitlab_account == Some(id) || context.scope.additional_reviewers.contains(&id)
        })
    };
    let our_participation = discussion.notes.iter().any(|note| ours(note.author_id));
    let resolution = DiscussionResolution::from_notes(
        discussion
            .notes
            .iter()
            .map(|note| (note.resolvable, note.resolved)),
    );
    let anchor = discussion.anchor.as_ref().map(project_anchor).transpose()?;
    let notes = discussion
        .notes
        .iter()
        .map(|row| {
            Ok(dto::PatchDiscussionNote {
                note_id: row.id.to_string(),
                web_url: note_link(provider, &source.value, row.id)?,
                author: row.author.clone(),
                author_id: row
                    .author_id
                    .and_then(|id| UpstreamIdDto::try_from(id).ok()),
                ours: ours(row.author_id),
                body: row.body.clone(),
                created_at: row
                    .created_at_ms
                    .and_then(Timestamp::from_unix_milliseconds),
                resolvable: row.resolvable,
                resolved: row.resolved,
                resolved_by: row
                    .resolved_by
                    .and_then(|id| UpstreamIdDto::try_from(id).ok()),
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(dto::PatchDiscussion {
        discussion_id: discussion.id.clone(),
        anchor,
        outdated: discussion.outdated,
        web_url,
        our_participation,
        resolution,
        notes,
    })
}

/// The web link of note `note` on `review`, as the Git hosting provider builds it.
fn note_link(
    provider: &dyn GitHostingProvider,
    review: &ReviewSource,
    note: u64,
) -> Result<String, Error> {
    provider.link(
        review.identity.origin(),
        LinkTarget::Note {
            path: &review.project_path,
            iid: review.identity.iid(),
            note: &note.to_string(),
        },
    )
}

pub(super) fn project_anchor(
    anchor: &DiscussionAnchor,
) -> Result<dto::PatchDiscussionAnchor, Error> {
    let position_type = match anchor.position_type {
        DiscussionPosition::Text => dto::DiscussionPosition::Text,
        DiscussionPosition::File => dto::DiscussionPosition::File,
        DiscussionPosition::Other => dto::DiscussionPosition::Other,
    };
    Ok(dto::PatchDiscussionAnchor {
        base_sha: anchor.base_sha.clone(),
        start_sha: anchor.start_sha.clone(),
        head_sha: anchor.head_sha.clone(),
        position_type,
        old_path: anchor.old_path.clone(),
        new_path: anchor.new_path.clone(),
        old_line: anchor
            .old_line
            .and_then(|line| SafeCount::new(u64::from(line))),
        new_line: anchor
            .new_line
            .and_then(|line| SafeCount::new(u64::from(line))),
        range: anchor
            .range
            .as_ref()
            .map(|range| dto::PatchDiscussionRange {
                start: project_line(&range.start),
                end: project_line(&range.end),
            }),
    })
}

fn project_line(line: &DiscussionLine) -> dto::PatchDiscussionLine {
    dto::PatchDiscussionLine {
        old_line: line
            .old_line
            .and_then(|line| SafeCount::new(u64::from(line))),
        new_line: line
            .new_line
            .and_then(|line| SafeCount::new(u64::from(line))),
    }
}
