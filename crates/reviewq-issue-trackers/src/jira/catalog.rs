//! The settings catalogs Jira pages: boards in two sections, statuses, filters and a board's
//! sprints. Offset lists follow core's overlap rule, so a row Jira moved by a few places is
//! neither skipped nor shown twice.

use std::collections::{BTreeSet, BinaryHeap, HashSet};
use std::fmt;

use reviewq_core::Error;
use reviewq_core::providers::connections::{CatalogItem, CatalogKind, CatalogPage, CatalogQuery};
use reviewq_core::providers::paging::{OffsetPlace, Position};
use reviewq_core::providers::shown_label;
use serde::de::{DeserializeSeed, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::boards::{BOARDS_PATH, CatalogRow, PAGE_LIMIT, item};
use super::client::{Jira, number, valid_id};
use super::keys::valid_project;
use super::list_end::{Next, PageEnd, next_piece};

const STATUS_PATH: &str = "rest/api/2/status";

/// Where the board catalog goes on: the boards of the typed project key first, then the
/// boards whose name holds the text.
#[derive(Deserialize, Serialize)]
struct BoardPlace {
    names: bool,
    place: OffsetPlace,
}

/// The last status shown, in the order statuses are listed: ID length, then ID.
#[derive(Deserialize, Serialize)]
struct StatusPlace {
    last: (usize, String),
}

/// One status row: its ID and name, every other field skipped.
#[derive(Deserialize)]
struct StatusRow {
    id: Value,
    name: Option<String>,
}

/// The statuses after a place that match a search, keeping only the first `PAGE_LIMIT + 1`
/// in list order while the array streams past.
struct StatusPick<'a> {
    after: Option<&'a (usize, String)>,
    text: Option<&'a str>,
    kept: &'a mut BinaryHeap<((usize, String), String)>,
}

impl<'de> DeserializeSeed<'de> for StatusPick<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for StatusPick<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of statuses")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<(), A::Error> {
        while let Some(row) = rows.next_element::<StatusRow>()? {
            let Some(id) = status_id(&row.id) else {
                continue;
            };
            let order = (id.len(), id);
            let name = row.name.unwrap_or_default();
            if self.after.is_some_and(|after| &order <= after)
                || self
                    .text
                    .is_some_and(|text| !name.to_lowercase().contains(text))
            {
                continue;
            }
            self.kept.push((order, name));
            if self.kept.len() > PAGE_LIMIT + 1 {
                self.kept.pop();
            }
        }
        Ok(())
    }
}

/// The status IDs of a site that are among the IDs a check names, read as the array streams
/// past: the first set holds the IDs named, the second those found.
struct StatusIds<'a>(&'a BTreeSet<u64>, &'a mut BTreeSet<u64>);

impl<'de> DeserializeSeed<'de> for StatusIds<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for StatusIds<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of statuses")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<(), A::Error> {
        while let Some(row) = rows.next_element::<StatusRow>()? {
            if let Some(id) = status_id(&row.id).and_then(|id| id.parse().ok())
                && self.0.contains(&id)
            {
                self.1.insert(id);
            }
        }
        Ok(())
    }
}

/// An offset list page, each row decoded to the fields a catalog shows as it streams past.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OffsetPage {
    start_at: Option<u64>,
    max_results: Option<u64>,
    total: Option<u64>,
    is_last: Option<bool>,
    #[serde(default)]
    values: Vec<CatalogRow>,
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
            return self.board_catalog(searchable, query.position).await;
        }
        if query.states.len() > 3
            || !matches!(query.kind, CatalogKind::Sprints(_)) && !query.states.is_empty()
        {
            return Err(Error::InvalidRequest);
        }
        let mut params = Vec::new();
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
                let place = offset_place(query.position.as_ref())?;
                self.catalog_page("rest/api/2/filter/search", &params, place, None, None)
                    .await
            }
            CatalogKind::Statuses => self.status_page(searchable, query.position).await,
            CatalogKind::Board(board) if query.position.is_none() && searchable.is_none() => {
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
                let place = offset_place(query.position.as_ref())?;
                self.sprint_catalog(
                    number(board.as_str())?,
                    &query.states,
                    searchable.is_some(),
                    params,
                    place,
                )
                .await
            }
            _ => Err(Error::InvalidRequest),
        }
    }

    /// One page of the rows at `path` after `place`, each read into a catalog row, with the
    /// place after it unless Jira says the list ends. A row whose `location.projectKey` is
    /// `skip_key` is left out.
    pub(super) async fn catalog_page(
        &self,
        path: &str,
        parameters: &[(&str, String)],
        mut place: OffsetPlace,
        board: Option<u64>,
        skip_key: Option<&str>,
    ) -> Result<CatalogPage, Error> {
        let page_size = u32::try_from(PAGE_LIMIT).map_err(|_| Error::Internal)?;
        loop {
            let (start, size) = place.request(page_size);
            let mut asked = parameters.to_vec();
            asked.push(("startAt", start.to_string()));
            asked.push(("maxResults", size.to_string()));
            let page: OffsetPage = self.read_page(path, &asked).await?;
            if page
                .start_at
                .is_some_and(|answered| answered != u64::from(start))
            {
                return Err(Error::Unavailable);
            }
            let ids = page
                .values
                .iter()
                .map(|row| match &row.id {
                    Value::String(id) => id.clone(),
                    id => id.to_string(),
                })
                .collect::<Vec<_>>();
            let advance = page.max_results.and_then(|value| u32::try_from(value).ok());
            let Some(first) = place.take(start, advance, ids.iter().map(String::as_str)) else {
                continue;
            };
            let ended = matches!(
                next_piece(PageEnd::Offset {
                    start,
                    reached: place.end(),
                    empty: page.values.is_empty(),
                    is_last: page.is_last,
                    total: page.total,
                })?,
                Next::End
            );
            let mut seen = HashSet::new();
            let items = page
                .values
                .iter()
                .skip(first)
                .filter(|row| skip_key.is_none_or(|key| row.project_key() != Some(key)))
                .filter_map(|row| item(row, board))
                .filter(|item| seen.insert(item.id.clone()))
                .collect();
            let next = (!ended).then(|| Position::new(&place)).transpose()?;
            return Ok(CatalogPage { items, next });
        }
    }

    /// Boards for the settings search: one board by `#number`, else the boards of the typed
    /// project key, then the boards whose name holds the text.
    async fn board_catalog(
        &self,
        text: Option<&str>,
        position: Option<Position>,
    ) -> Result<CatalogPage, Error> {
        if let Some(number) = text.map(|text| text.strip_prefix('#').unwrap_or(text))
            && !number.is_empty()
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            if position.is_some() {
                return Err(Error::InvalidRequest);
            }
            let mut items = Vec::new();
            if let Some(id) = number.parse().ok().filter(|id| valid_id(*id)) {
                match self.board_record(id).await {
                    Ok(row) => items.extend(
                        CatalogRow::deserialize(&row)
                            .ok()
                            .and_then(|row| item(&row, None)),
                    ),
                    Err(Error::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            return Ok(CatalogPage { items, next: None });
        }
        let name = text.map(|value| ("name", value.to_owned()));
        let key = text
            .map(str::to_ascii_uppercase)
            .filter(|key| valid_project(key));
        let at = position
            .as_ref()
            .map(Position::read::<BoardPlace>)
            .transpose()?
            .unwrap_or(BoardPlace {
                names: key.is_none(),
                place: OffsetPlace::default(),
            });
        let names = name.into_iter().collect::<Vec<_>>();
        if at.names {
            let page = self
                .catalog_page(BOARDS_PATH, &names, at.place, None, key.as_deref())
                .await?;
            return section(page, true);
        }
        let key = key.ok_or(Error::InvalidRequest)?;
        let page = match self
            .catalog_page(
                BOARDS_PATH,
                &[("projectKeyOrId", key.clone())],
                at.place,
                None,
                None,
            )
            .await
        {
            Err(Error::NotFound) => CatalogPage {
                items: Vec::new(),
                next: None,
            },
            result => result?,
        };
        if page.next.is_some() {
            return section(page, false);
        }
        if page.items.is_empty() {
            let page = self
                .catalog_page(
                    BOARDS_PATH,
                    &names,
                    OffsetPlace::default(),
                    None,
                    Some(&key),
                )
                .await?;
            return section(page, true);
        }
        Ok(CatalogPage {
            items: page.items,
            next: Some(Position::new(&BoardPlace {
                names: true,
                place: OffsetPlace::default(),
            })?),
        })
    }

    /// Up to `PAGE_LIMIT` statuses matching `text` after the position, in ID order. Each
    /// click streams the site's list once and keeps only that page.
    async fn status_page(
        &self,
        text: Option<&str>,
        position: Option<Position>,
    ) -> Result<CatalogPage, Error> {
        let after = position
            .as_ref()
            .map(Position::read::<StatusPlace>)
            .transpose()?
            .map(|place| place.last);
        let text = text.map(str::to_lowercase);
        let request = self.request(STATUS_PATH, &[])?;
        let (_, kept) = self
            .http
            .decoded(request, move |body| {
                let mut kept = BinaryHeap::new();
                let mut reader = serde_json::Deserializer::from_reader(body);
                StatusPick {
                    after: after.as_ref(),
                    text: text.as_deref(),
                    kept: &mut kept,
                }
                .deserialize(&mut reader)
                .map_err(|_| Error::Unavailable)?;
                Ok(kept)
            })
            .await?;
        let mut rows = kept.into_sorted_vec();
        let more = rows.len() > PAGE_LIMIT;
        rows.truncate(PAGE_LIMIT);
        let next = match rows.last() {
            Some((last, _)) if more => Some(Position::new(&StatusPlace { last: last.clone() })?),
            _ => None,
        };
        let items = rows
            .into_iter()
            .map(|((_, id), name)| CatalogItem {
                label: shown_label(&name, 512, &id),
                id,
                path: None,
                board_id: None,
                state: None,
                board_type: None,
                status_ids: Vec::new(),
                estimate_field: None,
                reviewer: None,
                outside_view: None,
            })
            .collect();
        Ok(CatalogPage { items, next })
    }

    /// Those of the status IDs `named` the site has, read as its list streams past, so only
    /// the IDs a check names are kept.
    pub(super) async fn statuses_found(
        &self,
        named: BTreeSet<u64>,
    ) -> Result<BTreeSet<u64>, Error> {
        let request = self.request(STATUS_PATH, &[])?;
        let (_, found) = self
            .http
            .decoded(request, move |body| {
                let mut found = BTreeSet::new();
                let mut reader = serde_json::Deserializer::from_reader(body);
                StatusIds(&named, &mut found)
                    .deserialize(&mut reader)
                    .map_err(|_| Error::Unavailable)?;
                Ok(found)
            })
            .await?;
        Ok(found)
    }
}

/// The place an offset list's position holds, or the start.
fn offset_place(position: Option<&Position>) -> Result<OffsetPlace, Error> {
    position.map_or(Ok(OffsetPlace::default()), Position::read)
}

/// `page` as a board catalog page of the key section or, with `names`, the name section.
fn section(page: CatalogPage, names: bool) -> Result<CatalogPage, Error> {
    let next = page
        .next
        .map(|next| {
            Position::new(&BoardPlace {
                names,
                place: next.read()?,
            })
        })
        .transpose()?;
    Ok(CatalogPage {
        items: page.items,
        next,
    })
}

/// A status ID as decimal text, when it is one ReviewQ keeps.
fn status_id(value: &Value) -> Option<String> {
    let id = value.as_u64().or_else(|| value.as_str()?.parse().ok())?;
    valid_id(id).then(|| id.to_string())
}
