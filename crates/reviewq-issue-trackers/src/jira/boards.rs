//! Jira's boards, statuses and filters: the settings catalogs, one board's metadata, and the
//! check of a workspace's boards.

use std::collections::{BTreeSet, HashSet};

use reviewq_core::Error;
use reviewq_core::providers::connections::{CatalogItem, CatalogKind, CatalogPage, CatalogQuery};
use reviewq_core::providers::issue_trackers::provider::{BoardScope, VerifiedBoards};
use reviewq_core::providers::safe_label;
use reviewq_core::settings::workspace::WorkspaceDraft;
use reviewq_protocol::api::settings::BoardType;
use serde_json::Value;

use super::client::{Jira, METADATA_LIMIT, jira_id, number, valid_id};
use super::keys::valid_project;

pub(super) const PAGE_LIMIT: usize = 100;
const MAX_CATALOG_OFFSET: u32 = 200_000;
pub(super) const BOARDS_PATH: &str = "rest/agile/1.0/board";
/// The board feature that says whether a simple board runs sprints.
const SPRINTS_FEATURE: &str = "SPRINTS";

/// What Jira says about one board: its catalog row, its type, the statuses its columns hold
/// and the field it estimates with.
struct BoardMetadata {
    record: CatalogItem,
    kind: BoardType,
    statuses: BTreeSet<u64>,
    estimate_field: Option<String>,
}

impl BoardMetadata {
    /// The board's catalog row with its type, statuses and estimate field. The status IDs are
    /// decimal texts in text order.
    fn into_item(self) -> CatalogItem {
        let mut status_ids = self.statuses.iter().map(u64::to_string).collect::<Vec<_>>();
        status_ids.sort_unstable();
        CatalogItem {
            board_type: Some(self.kind.as_str().to_owned()),
            status_ids,
            estimate_field: self.estimate_field,
            ..self.record
        }
    }
}

/// A board's `type` as Jira sends it.
enum JiraBoardType {
    Scrum,
    Kanban,
    /// A team-managed board, which runs sprints when its sprints feature is on.
    Simple,
}

impl JiraBoardType {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "scrum" => Some(Self::Scrum),
            "kanban" => Some(Self::Kanban),
            "simple" => Some(Self::Simple),
            _ => None,
        }
    }
}

/// The `state` of a simple board's sprints feature.
enum SprintsFeature {
    Enabled,
    Disabled,
}

impl SprintsFeature {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "ENABLED" => Some(Self::Enabled),
            "DISABLED" => Some(Self::Disabled),
            _ => None,
        }
    }
}

impl Jira {
    /// One page of boards, one board, statuses, filters or a board's sprints.
    pub(super) async fn catalog(&self, query: CatalogQuery) -> Result<CatalogPage, Error> {
        let searchable = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if query.kind == CatalogKind::Boards && query.states.is_empty() {
            return self.board_catalog(searchable, query.offset).await;
        }
        if query.offset >= MAX_CATALOG_OFFSET || query.states.len() > 3 {
            return Err(Error::InvalidRequest);
        }
        let mut params = vec![
            ("startAt", query.offset.to_string()),
            ("maxResults", PAGE_LIMIT.to_string()),
        ];
        if !matches!(query.kind, CatalogKind::Sprints(_)) && !query.states.is_empty() {
            return Err(Error::InvalidRequest);
        }
        if let Some(text) = searchable {
            let name = if query.kind == CatalogKind::Filters {
                "filterName"
            } else {
                "name"
            };
            params.push((name, text.to_owned()));
        }
        match query.kind {
            CatalogKind::Filters => {
                self.catalog_page(
                    "rest/api/2/filter/search",
                    "values",
                    &params,
                    query.offset,
                    None,
                )
                .await
            }
            CatalogKind::Statuses => {
                let rows: Vec<Value> = self.read("rest/api/2/status", &[], METADATA_LIMIT).await?;
                let mut items = unique_items(rows.iter(), None)?;
                if let Some(text) = searchable {
                    let query = text.to_lowercase();
                    items.retain(|item| item.label.to_lowercase().contains(&query));
                }
                items.sort_unstable_by(|left, right| {
                    left.id
                        .len()
                        .cmp(&right.id.len())
                        .then_with(|| left.id.cmp(&right.id))
                });
                let start = query.offset as usize;
                let end = start.saturating_add(PAGE_LIMIT);
                let next = (end < items.len()).then_some(end as u32);
                Ok(CatalogPage {
                    items: items.into_iter().skip(start).take(PAGE_LIMIT).collect(),
                    next,
                })
            }
            CatalogKind::Board(board) if query.offset == 0 && searchable.is_none() => {
                Ok(CatalogPage {
                    items: vec![
                        self.board_metadata(number(board.as_str())?)
                            .await?
                            .into_item(),
                    ],
                    next: None,
                })
            }
            CatalogKind::Sprints(board) => {
                self.sprint_catalog(
                    number(board.as_str())?,
                    &query.states,
                    searchable.is_some(),
                    params,
                    query.offset,
                )
                .await
            }
            _ => Err(Error::InvalidRequest),
        }
    }

    /// Checks each board of `draft` in draft order: its metadata, its statuses, its filter
    /// and its estimate field, then, for an enabled board, `enabled_rule` and one first issue
    /// page.
    pub(super) async fn verify_boards(
        &self,
        draft: &WorkspaceDraft,
        enabled_rule: &(dyn Fn(&BoardScope) -> Result<(), Error> + Sync),
    ) -> Result<VerifiedBoards, Error> {
        let mut global_statuses = None;
        let mut boards = Vec::with_capacity(draft.boards.len());
        for board in &draft.boards {
            let metadata = self
                .board_metadata(number(board.board_id.as_str())?)
                .await?;
            let allowed = if metadata.statuses.is_empty() && !board.statuses.is_empty() {
                if global_statuses.is_none() {
                    global_statuses = Some(self.status_ids().await?);
                }
                global_statuses.as_ref().ok_or(Error::Internal)?
            } else {
                &metadata.statuses
            };
            if board
                .statuses
                .iter()
                .any(|status| !number(status.as_str()).is_ok_and(|id| allowed.contains(&id)))
            {
                return Err(Error::InvalidRequest);
            }
            if let Some(filter) = &board.filter {
                self.verify_filter(number(filter.as_str())?).await?;
            }
            let mut selection = board.clone();
            if selection.estimate_field.is_none() {
                selection.estimate_field = metadata.estimate_field;
            }
            let board = BoardScope {
                selection,
                label: metadata.record.label,
                board_type: metadata.kind,
            };
            if board.selection.enabled {
                enabled_rule(&board)?;
                self.issue_page(&board, None, None, 1).await?;
            }
            boards.push(board);
        }
        Ok(VerifiedBoards { boards })
    }

    /// A board's catalog row and its type, read from the board and, for a simple board, its
    /// sprints feature.
    pub(super) async fn board_kind(&self, board: u64) -> Result<(CatalogItem, BoardType), Error> {
        let base = format!("{BOARDS_PATH}/{board}");
        let row = self.board_record(board).await?;
        let record = item(&row, Some(board))?;
        let kind = match row
            .get("type")
            .and_then(Value::as_str)
            .and_then(JiraBoardType::parse)
        {
            Some(JiraBoardType::Scrum) => BoardType::Scrum,
            Some(JiraBoardType::Kanban) => BoardType::Kanban,
            Some(JiraBoardType::Simple) => {
                let reply: Value = self
                    .read(&format!("{base}/features"), &[], METADATA_LIMIT)
                    .await?;
                let mut features = reply
                    .get("features")
                    .and_then(Value::as_array)
                    .ok_or(Error::Unavailable)?
                    .iter()
                    .filter(|record| record["feature"] == SPRINTS_FEATURE);
                let first = features.next().ok_or(Error::Unavailable)?;
                if features.next().is_some() {
                    return Err(Error::Unavailable);
                }
                match first["state"].as_str().and_then(SprintsFeature::parse) {
                    Some(SprintsFeature::Enabled) => BoardType::Scrum,
                    Some(SprintsFeature::Disabled) => BoardType::Kanban,
                    None => return Err(Error::Unavailable),
                }
            }
            None => return Err(Error::Unavailable),
        };
        Ok((record, kind))
    }

    /// One page of `key`'s rows at `path`, each read into a catalog row, with the offset of
    /// the next page when Jira says there is one.
    pub(super) async fn catalog_page(
        &self,
        path: &str,
        key: &str,
        parameters: &[(&str, String)],
        offset: u32,
        board: Option<u64>,
    ) -> Result<CatalogPage, Error> {
        let page: Value = self.read(path, parameters, METADATA_LIMIT).await?;
        let rows = page[key].as_array().ok_or(Error::Unavailable)?;
        if rows.len() > PAGE_LIMIT || page["startAt"].as_u64() != Some(u64::from(offset)) {
            return Err(Error::Unavailable);
        }
        let items = unique_items(rows.iter(), board)?;
        let end = offset + items.len() as u32;
        let more = match (page["isLast"].as_bool(), page["total"].as_u64()) {
            (Some(last), Some(total)) if last == (u64::from(end) >= total) => !last,
            (Some(last), None) => !last,
            (None, Some(total)) => u64::from(end) < total,
            _ => return Err(Error::Unavailable),
        };
        if more && (items.is_empty() || end >= MAX_CATALOG_OFFSET) {
            return Err(Error::Unavailable);
        }
        Ok(CatalogPage {
            items,
            next: more.then_some(end),
        })
    }

    async fn board_catalog(&self, text: Option<&str>, offset: u32) -> Result<CatalogPage, Error> {
        if let Some(number) = text.map(|text| text.strip_prefix('#').unwrap_or(text))
            && !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            if offset != 0 {
                return Err(Error::InvalidRequest);
            }
            let mut items = Vec::new();
            if let Some(id) = number.parse().ok().filter(|id| valid_id(*id)) {
                match self.board_record(id).await {
                    Ok(row) => items.push(item(&row, None)?),
                    Err(Error::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            return Ok(CatalogPage { items, next: None });
        }

        let name = text.map(|value| ("name", value));
        let key = text
            .map(str::to_ascii_uppercase)
            .filter(|key| valid_project(key));
        let Some(key) = key else {
            return self.board_list(name, offset).await;
        };
        // The name continuation starts after the project-key pages. Both offsets passed to
        // Jira stay within its ordinary catalog paging window.
        if let Some(offset) = offset.checked_sub(MAX_CATALOG_OFFSET) {
            let mut page = self.board_list(name, offset).await?;
            page.next = page.next.map(|next| MAX_CATALOG_OFFSET + next);
            return Ok(page);
        }

        let mut page = match self
            .board_list(Some(("projectKeyOrId", &key)), offset)
            .await
        {
            Err(Error::NotFound) if offset == 0 => CatalogPage {
                items: Vec::new(),
                next: None,
            },
            result => result?,
        };
        if page.next.is_some() {
            return Ok(page);
        }
        if page.items.len() == PAGE_LIMIT {
            page.next = Some(MAX_CATALOG_OFFSET);
            return Ok(page);
        }
        let names = self.board_list(name, 0).await?;
        let mut seen: HashSet<_> = page.items.iter().map(|item| item.id.clone()).collect();
        let mut names_remaining = names.items.into_iter();
        let mut consumed = 0;
        while page.items.len() < PAGE_LIMIT {
            let Some(item) = names_remaining.next() else {
                break;
            };
            consumed += 1;
            if seen.insert(item.id.clone()) {
                page.items.push(item);
            }
        }
        let next = if names_remaining.len() > 0 {
            Some(consumed)
        } else {
            names.next
        };
        page.next = next.map(|next| MAX_CATALOG_OFFSET + next);
        Ok(page)
    }

    async fn board_list(
        &self,
        filter: Option<(&str, &str)>,
        offset: u32,
    ) -> Result<CatalogPage, Error> {
        if offset >= MAX_CATALOG_OFFSET {
            return Err(Error::InvalidRequest);
        }
        let mut params = vec![
            ("startAt", offset.to_string()),
            ("maxResults", PAGE_LIMIT.to_string()),
        ];
        if let Some((name, value)) = filter {
            params.push((name, value.to_owned()));
        }
        self.catalog_page(BOARDS_PATH, "values", &params, offset, None)
            .await
    }

    async fn board_record(&self, board: u64) -> Result<Value, Error> {
        if !valid_id(board) {
            return Err(Error::InvalidRequest);
        }
        let row: Value = self
            .read(&format!("{BOARDS_PATH}/{board}"), &[], METADATA_LIMIT)
            .await?;
        if numeric_id(&row["id"]) != Some(board) {
            return Err(Error::Conflict);
        }
        Ok(row)
    }

    /// The board's kind, then its columns' statuses and its estimate field from its
    /// configuration.
    async fn board_metadata(&self, board: u64) -> Result<BoardMetadata, Error> {
        let (record, kind) = self.board_kind(board).await?;
        let route = format!("{BOARDS_PATH}/{board}/configuration");
        let row: Value = self.read(&route, &[], METADATA_LIMIT).await?;
        if numeric_id(&row["id"]) != Some(board) {
            return Err(Error::Conflict);
        }
        let columns = row["columnConfig"]["columns"]
            .as_array()
            .ok_or(Error::Unavailable)?;
        let mut statuses = BTreeSet::new();
        for column in columns {
            for status in column["statuses"].as_array().ok_or(Error::Unavailable)? {
                statuses.insert(numeric_id(&status["id"]).ok_or(Error::Unavailable)?);
            }
        }
        if statuses.len() > 1000 {
            return Err(Error::PayloadTooLarge);
        }
        let estimate_field = row["estimation"]["field"]["fieldId"]
            .as_str()
            .map(|field| {
                if valid_estimate_field(field) {
                    Ok(field.to_owned())
                } else {
                    Err(Error::Unavailable)
                }
            })
            .transpose()?;
        Ok(BoardMetadata {
            record,
            kind,
            statuses,
            estimate_field,
        })
    }

    /// Every status ID of the site.
    async fn status_ids(&self) -> Result<BTreeSet<u64>, Error> {
        let rows: Vec<Value> = self.read("rest/api/2/status", &[], METADATA_LIMIT).await?;
        unique_items(rows.iter(), None)?
            .into_iter()
            .map(|item| item.id.parse().map_err(|_| Error::Internal))
            .collect()
    }
}

/// Whether `field` names one of Jira's custom fields, the only kind that holds an estimate.
pub(super) fn valid_estimate_field(field: &str) -> bool {
    field.strip_prefix("customfield_").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.len() <= 18 && suffix.bytes().all(|b| b.is_ascii_digit())
    })
}

/// An ID Jira sends as a number or a decimal text, when ReviewQ keeps it.
pub(super) fn numeric_id(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|id| valid_id(*id))
}

fn unique_items<'a>(
    rows: impl Iterator<Item = &'a Value>,
    board: Option<u64>,
) -> Result<Vec<CatalogItem>, Error> {
    let mut ids = HashSet::new();
    rows.map(|value| {
        let item = item(value, board)?;
        if !ids.insert(item.id.clone()) {
            return Err(Error::Unavailable);
        }
        Ok(item)
    })
    .collect()
}

fn item(value: &Value, board: Option<u64>) -> Result<CatalogItem, Error> {
    let id = numeric_id(&value["id"])
        .ok_or(Error::Unavailable)?
        .to_string();
    let label = safe_label(value["name"].as_str().ok_or(Error::Unavailable)?, 512)?;
    let state = value["state"]
        .as_str()
        .map(|value| safe_label(value, 64))
        .transpose()?;
    Ok(CatalogItem {
        id,
        label,
        path: value["location"]["projectKey"]
            .as_str()
            .filter(|key| valid_project(key))
            .map(str::to_owned),
        board_id: board.map(jira_id).transpose()?,
        state,
        board_type: None,
        status_ids: Vec::new(),
        estimate_field: None,
        reviewer: None,
        outside_view: None,
    })
}
