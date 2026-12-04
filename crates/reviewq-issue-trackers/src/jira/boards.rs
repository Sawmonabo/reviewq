//! Jira's boards: one board's metadata, its catalog row, and the check of a workspace's
//! boards.

use std::collections::BTreeSet;

use reviewq_core::Error;
use reviewq_core::providers::connections::CatalogItem;
use reviewq_core::providers::issue_trackers::provider::{BoardScope, VerifiedBoards};
use reviewq_core::providers::shown_label;
use reviewq_core::settings::workspace::WorkspaceDraft;
use reviewq_protocol::api::settings::BoardType;
use serde::Deserialize;
use serde_json::Value;

use super::client::{Jira, METADATA_LIMIT, jira_id, number, valid_id};
use super::keys::valid_project;

pub(super) const PAGE_LIMIT: usize = 100;
pub(super) const BOARDS_PATH: &str = "rest/agile/1.0/board";
/// The board feature that says whether a simple board runs sprints.
const SPRINTS_FEATURE: &str = "SPRINTS";

/// A catalog row of a board, filter or sprint as Jira sends it, with only the fields a catalog
/// shows: every other field is skipped as the page streams past.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct CatalogRow {
    pub(super) id: Value,
    name: Value,
    state: Value,
    location: Option<RowLocation>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct RowLocation {
    project_key: Value,
}

impl CatalogRow {
    /// The project key of the board's location, when Jira sends one as text.
    pub(super) fn project_key(&self) -> Option<&str> {
        self.location.as_ref()?.project_key.as_str()
    }
}

/// What Jira says about one board: its catalog row, its type, the statuses its columns hold
/// and the field it estimates with.
pub(super) struct BoardMetadata {
    record: CatalogItem,
    kind: BoardType,
    statuses: BTreeSet<u64>,
    estimate_field: Option<String>,
}

impl BoardMetadata {
    /// The board's catalog row with its type, statuses and estimate field. The status IDs are
    /// decimal texts in text order.
    pub(super) fn into_item(self) -> CatalogItem {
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
                    // Only the statuses the draft's boards name are kept from the site's list.
                    let named = draft
                        .boards
                        .iter()
                        .flat_map(|board| &board.statuses)
                        .filter_map(|status| number(status.as_str()).ok())
                        .collect();
                    global_statuses = Some(self.statuses_found(named).await?);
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
        let record = item(
            &CatalogRow::deserialize(&row).map_err(|_| Error::Unavailable)?,
            Some(board),
        )
        .ok_or(Error::Unavailable)?;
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

    pub(super) async fn board_record(&self, board: u64) -> Result<Value, Error> {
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
    pub(super) async fn board_metadata(&self, board: u64) -> Result<BoardMetadata, Error> {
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

/// A catalog row of a board, filter or sprint Jira sent; `None` for a row with no ID
/// ReviewQ keeps. A label is cut as a list row's is.
pub(super) fn item(row: &CatalogRow, board: Option<u64>) -> Option<CatalogItem> {
    let id = numeric_id(&row.id)?.to_string();
    let label = shown_label(row.name.as_str().unwrap_or_default(), 512, &id);
    let state = row
        .state
        .as_str()
        .map(|value| shown_label(value, 64, ""))
        .filter(|state| !state.is_empty());
    Some(CatalogItem {
        id,
        label,
        path: row
            .project_key()
            .filter(|key| valid_project(key))
            .map(str::to_owned),
        board_id: board.and_then(|board| jira_id(board).ok()),
        state,
        board_type: None,
        status_ids: Vec::new(),
        estimate_field: None,
        reviewer: None,
        outside_view: None,
    })
}
