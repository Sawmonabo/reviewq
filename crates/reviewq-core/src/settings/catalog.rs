//! The catalog the settings page searches while a connection is drafted: projects, reviewers,
//! boards, statuses, filters and sprints from the provider, and reviewer suggestions from the
//! reviews already held.

use std::collections::HashSet;

use reviewq_protocol::api::settings::{self as dto, ConnectionKind};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::UserId;
use reviewq_protocol::ids::{PageCursor, ResourceId};
use rusqlite::params;
use sha2::{Digest, Sha256};

use super::Settings;
use super::active;
use super::connections::{draft, resource, source_authority};
use super::fields;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::connections::{
    CatalogItem, CatalogKind, CatalogPage, CatalogQuery, CatalogReviewer, ProjectView,
};
use crate::providers::git_hosting::reviews::ReviewAuthor;
use crate::providers::ids::ProviderIds;
use crate::providers::issue_trackers::provider::IssueTrackerIdKind;
use crate::rows::parsed;
use crate::{Error, settings};

const REVIEWER_SUGGESTIONS: usize = 20;
const RECENT_REVIEWS: u32 = 256;

impl Settings<'_> {
    /// One catalog page for a drafted connection, with the cursor of the next page sealed to
    /// the same search, connection and token.
    pub async fn catalog(
        &self,
        actor: Actor,
        request: dto::CatalogRequest,
    ) -> Result<Snapshot<dto::CatalogResult>, Error> {
        let expected = request.expected_revision;
        let (connection_kind, connection) =
            fields::connection(self.core.providers()?, request.provider, request.values)?;
        let saved = self.read_credentials(actor.clone()).await?;
        let kind = catalog_kind(
            active::provider_ids(self.core)?,
            request.kind,
            request.board_id,
            request.view,
        )?;
        let reviewers = kind == CatalogKind::Reviewers;
        let suggestions = kind == CatalogKind::ReviewerSuggestions;
        let saved_reviewers = reviewers && request.q.is_none();
        if (reviewers || suggestions) && connection_kind != ConnectionKind::GitHosting
            || (saved_reviewers || suggestions) && !matches!(&request.token, dto::TokenInput::Keep)
            || suggestions
                && (request.q.is_some() || request.cursor.is_some() || !request.states.is_empty())
        {
            return Err(Error::InvalidRequest);
        }
        let saved_reviewer_ids = if saved_reviewers {
            saved.value.scope.additional_reviewers.clone()
        } else {
            Vec::new()
        };
        let mut query = CatalogQuery {
            kind,
            text: request.q,
            states: request.states,
            saved_reviewer_ids,
            position: None,
        };
        if query.states.len() > 3
            || query
                .text
                .as_ref()
                .is_some_and(|value| value.chars().take(201).count() > 200)
        {
            return Err(Error::InvalidRequest);
        }
        let draft = draft(connection, request.token)?;
        let authority = source_authority(self.core, &saved.value, expected, draft)?;
        let fingerprint = Sha256::digest(authority.token.expose().as_bytes());
        let scope = serde_json::to_vec(&(
            "settings-catalog",
            expected.get(),
            format!("{:?}", authority.connection),
            format!("{:?}", query.kind),
            &query.text,
            &query.states,
            fingerprint.as_slice(),
        ))
        .map_err(|_| Error::Internal)?;
        let core = self.core;
        if let Some(cursor) = &request.cursor {
            query.position = Some(core.decode_cursor(&scope, cursor.as_str())?);
        }
        let found = if suggestions {
            let authors = self
                .reviewer_suggestions(actor.clone(), expected, authority.connection.origin.clone())
                .await?;
            CatalogPage {
                items: authors
                    .into_iter()
                    .map(|author| CatalogItem {
                        id: author.id.to_string(),
                        label: author.username.clone(),
                        path: None,
                        board_id: None,
                        state: None,
                        board_type: None,
                        status_ids: Vec::new(),
                        estimate_field: None,
                        reviewer: Some(CatalogReviewer {
                            username: author.username,
                            public_email: None,
                        }),
                        outside_view: None,
                    })
                    .collect(),
                next: None,
            }
        } else {
            active::catalog(self.core, authority, query).await?
        };
        let current = self.revision_snapshot(actor, expected).await?;
        let next_cursor = found
            .next
            .map(|next| {
                let cursor = core.encode_cursor(&scope, &next)?;
                PageCursor::new(&cursor).map_err(|_| Error::Internal)
            })
            .transpose()?;
        let items = found
            .items
            .into_iter()
            .map(catalog_item)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Snapshot {
            value: dto::CatalogResult { items, next_cursor },
            cursor: current.cursor,
        })
    }

    /// Authors of recent reviews in the configured projects of `origin`, newest first, without
    /// the connected account and the reviewers already saved.
    async fn reviewer_suggestions(
        &self,
        actor: Actor,
        expected: Revision,
        origin: String,
    ) -> Result<Vec<ReviewAuthor>, Error> {
        actor.require_operator()?;
        self.core.store().read(move |db| {
            settings::recheck(db, expected)?;
            let mut statement = db.prepare_cached(
                "SELECT r.author_id, r.author_username
                 FROM reviews r JOIN settings_projects p USING (origin, project_id)
                 JOIN connections s ON s.kind='git_hosting' AND s.origin=r.origin
                 JOIN credentials c ON c.kind=s.kind
                 WHERE r.origin=?1 AND r.author_id<>s.identity_id
                   AND NOT EXISTS (SELECT 1 FROM settings_reviewers u WHERE u.reviewer_id=r.author_id)
                   AND (EXISTS (SELECT 1 FROM review_discoveries d WHERE d.review_id=r.review_id)
                        OR EXISTS (SELECT 1 FROM retained_reviews v WHERE v.review_id=r.review_id))
                 ORDER BY r.updated_at_ms DESC,r.review_id DESC LIMIT ?2",
            )?;
            let mut rows = statement.query(params![origin, RECENT_REVIEWS])?;
            let mut seen = HashSet::new();
            let mut authors = Vec::new();
            while authors.len() < REVIEWER_SUGGESTIONS {
                let Some(row) = rows.next()? else { break };
                let id: UserId = parsed(row, 0)?;
                if !seen.contains(&id) {
                    seen.insert(id.clone());
                    authors.push(ReviewAuthor { id, username: row.get(1)? });
                }
            }
            Ok(authors)
        })
        .await
    }
}

fn catalog_kind(
    ids: ProviderIds<'_>,
    kind: dto::CatalogKind,
    board: Option<ResourceId>,
    view: Option<dto::ProjectView>,
) -> Result<CatalogKind, Error> {
    let board_id = |board: &ResourceId| ids.tracker(IssueTrackerIdKind::Board, board.as_str());
    let kind = match (kind, board, view) {
        (dto::CatalogKind::Projects, None, view) => CatalogKind::Projects(match view {
            None | Some(dto::ProjectView::Member) => ProjectView::Member,
            Some(dto::ProjectView::Starred) => ProjectView::Starred,
            Some(dto::ProjectView::All) => ProjectView::All,
        }),
        (dto::CatalogKind::Reviewers, None, None) => CatalogKind::Reviewers,
        (dto::CatalogKind::ReviewerSuggestions, None, None) => CatalogKind::ReviewerSuggestions,
        (dto::CatalogKind::Boards, None, None) => CatalogKind::Boards,
        (dto::CatalogKind::Board, Some(board), None) => CatalogKind::Board(board_id(&board)?),
        (dto::CatalogKind::Statuses, None, None) => CatalogKind::Statuses,
        (dto::CatalogKind::Filters, None, None) => CatalogKind::Filters,
        (dto::CatalogKind::Sprints, Some(board), None) => CatalogKind::Sprints(board_id(&board)?),
        _ => return Err(Error::InvalidRequest),
    };
    Ok(kind)
}

fn catalog_item(value: CatalogItem) -> Result<dto::CatalogItem, Error> {
    let board_type = match value.board_type.as_deref() {
        Some("scrum") => Some(dto::BoardType::Scrum),
        Some("kanban") => Some(dto::BoardType::Kanban),
        None => None,
        _ => return Err(Error::Internal),
    };
    Ok(dto::CatalogItem {
        id: resource(value.id)?,
        label: value.label,
        path: value.path,
        board_id: value
            .board_id
            .map(|id| resource(id.to_string()))
            .transpose()?,
        state: value.state,
        board_type,
        status_ids: value
            .status_ids
            .into_iter()
            .map(resource)
            .collect::<Result<Vec<_>, _>>()?,
        estimate_field: value.estimate_field,
        reviewer: value.reviewer.map(|reviewer| dto::CatalogReviewer {
            username: reviewer.username,
            public_email: reviewer.public_email,
        }),
        outside_view: value.outside_view,
    })
}
