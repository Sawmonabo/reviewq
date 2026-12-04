//! GitLab's projects: checking one, and the project catalog the settings page searches.

use std::borrow::Cow;
use std::collections::HashSet;

use percent_encoding::percent_decode_str;
use reviewq_core::Error;
use reviewq_core::providers::connections::{
    CatalogItem, CatalogKind, CatalogPage, CatalogQuery, ProjectView,
};
use reviewq_core::providers::paging::Position;
use reviewq_core::providers::shown_label;
use reviewq_protocol::ids::provider::ProjectId;
use serde::{Deserialize, Serialize};
use url::Url;

use super::client::{GitLab, METADATA_LIMIT, Project, gitlab_id, refused};
use super::lookup::valid_path;
use super::remote::{SSH_SCHEME, SSH_USER};

/// Where the project catalog goes on.
#[derive(Deserialize, Serialize)]
enum ProjectPlace {
    /// GitLab's offset page `page`, after the last project shown, and the list's size GitLab
    /// sent with the page before, when it sent one.
    Offset {
        page: u32,
        last: Option<Junction>,
        #[serde(default)]
        total: Option<u64>,
    },
    /// Past GitLab's offset limit: projects numbered below `lowest` that sort after the last
    /// project the offset pages showed.
    Below { junction: Junction, lowest: u64 },
    /// GitLab's keyset pages in ID order, at its next link's query.
    Keyset { junction: Junction, query: String },
}

/// A project's place in GitLab's own order, newest created first: a project sorts after
/// another when this pair is smaller.
#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct Junction {
    created: i64,
    id: u64,
}

/// A project row of a list page: what the catalog shows, and its place.
#[derive(Deserialize)]
struct ListedProject {
    id: u64,
    path_with_namespace: Option<String>,
    created_at: Option<String>,
}

enum ProjectLookup<'a> {
    Id(Option<ProjectId>),
    Path {
        path: Cow<'a, str>,
        search_on_miss: bool,
    },
}

impl GitLab {
    pub(super) async fn verify_project(&self, id: &ProjectId) -> Result<String, Error> {
        Ok(self.project(id).await?.path_with_namespace)
    }

    /// One page of the project catalog. Offset pages keep GitLab's own order, newest created
    /// first, until GitLab refuses an offset; past that, pages bound by the lowest ID read keep
    /// the same order for the projects numbered below the last one shown.
    pub(super) async fn project_catalog(&self, query: CatalogQuery) -> Result<CatalogPage, Error> {
        let CatalogKind::Projects(view) = query.kind else {
            return Err(Error::InvalidRequest);
        };
        if !query.states.is_empty() {
            return Err(Error::InvalidRequest);
        }
        let text = query
            .text
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        let lookup = text
            .map(|text| self.project_lookup(text))
            .transpose()?
            .flatten();
        let search_namespaces = matches!(
            lookup,
            Some(ProjectLookup::Path {
                search_on_miss: true,
                ..
            })
        );
        if let Some(target) = lookup {
            if query.position.is_none() {
                let exact = self.exact_project(target, view).await?;
                if !search_namespaces || !exact.items.is_empty() {
                    return Ok(exact);
                }
            } else if !search_namespaces {
                return Err(Error::InvalidRequest);
            }
        }
        let mut base = self.url("api/v4/projects")?;
        apply_view(&mut base, view);
        {
            let mut params = base.query_pairs_mut();
            params
                .append_pair("per_page", "100")
                .append_pair("simple", "true");
            if let Some(text) = text {
                params.append_pair("search", text);
            }
            if search_namespaces {
                params.append_pair("search_namespaces", "true");
            }
        }
        let place = query
            .position
            .as_ref()
            .map(Position::read::<ProjectPlace>)
            .transpose()?
            .unwrap_or(ProjectPlace::Offset {
                page: 1,
                last: None,
                total: None,
            });
        let (rows, next) = match place {
            ProjectPlace::Offset { page, last, total } => {
                self.offset_projects(&base, page, last, total).await?
            }
            ProjectPlace::Below { junction, lowest } => {
                self.projects_below(&base, junction, lowest).await?
            }
            ProjectPlace::Keyset { junction, query } => {
                self.keyset_projects(&base, junction, Some(query), None)
                    .await?
            }
        };
        let items = rows
            .into_iter()
            .filter_map(|row| {
                let id = gitlab_id(row.id).ok()?;
                Some(project_item(id, row.path_with_namespace.as_deref()))
            })
            .collect();
        Ok(CatalogPage {
            items,
            next: next.as_ref().map(Position::new).transpose()?,
        })
    }

    /// Offset pages from `page`, keeping projects that sort after `last`, so a project shown
    /// again because one was created is dropped. A click on a list that did not change costs
    /// one request. Only when GitLab's `x-total` fell below the `total` it sent with the page
    /// before did projects go away, perhaps before the place: then, when the page's first
    /// project already sorts after `last`, the reader backs up, doubling the step, until a page
    /// holds one at or before it. Past 10,000 projects GitLab sends no `x-total`, and a project
    /// removed before the place moves one not yet shown onto the page already read. A refused
    /// offset moves to the pages bound by ID.
    async fn offset_projects(
        &self,
        base: &Url,
        mut page: u32,
        mut last: Option<Junction>,
        total: Option<u64>,
    ) -> Result<(Vec<ListedProject>, Option<ProjectPlace>), Error> {
        let mut step = 1;
        let mut backing = None;
        loop {
            let mut url = base.clone();
            url.query_pairs_mut().append_pair("page", &page.to_string());
            let (headers, rows) = match self.get_page::<Vec<ListedProject>>(url.clone()).await {
                Err(error) if page > 1 && refused(&error) => {
                    let Some(junction) = last else {
                        return Err(error);
                    };
                    return self.projects_below(base, junction, junction.id).await;
                }
                result => result?,
            };
            let listed = headers
                .get("x-total")
                .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
            let fell = *backing
                .get_or_insert_with(|| total.zip(listed).is_some_and(|(before, now)| now < before));
            if fell
                && page > 1
                && let (Some(anchor), Some(first)) = (last, rows.first().and_then(junction))
                && first < anchor
            {
                page = page.saturating_sub(step).max(1);
                step = step.saturating_mul(2);
                continue;
            }
            backing = Some(false);
            let more = self.next_piece(&url, &headers).is_some();
            let kept = kept_below(rows, last);
            last = kept.iter().rev().find_map(junction).or(last);
            page = page.saturating_add(1);
            if kept.is_empty() && more {
                continue;
            }
            return Ok((
                kept,
                more.then_some(ProjectPlace::Offset {
                    page,
                    last,
                    total: listed,
                }),
            ));
        }
    }

    /// Page-1 requests in ID order below `lowest`, keeping projects that sort after
    /// `junction`. When GitLab does not apply `id_before` with the view or search, the reader
    /// follows keyset links instead.
    async fn projects_below(
        &self,
        base: &Url,
        junction: Junction,
        mut lowest: u64,
    ) -> Result<(Vec<ListedProject>, Option<ProjectPlace>), Error> {
        loop {
            let mut url = base.clone();
            url.query_pairs_mut()
                .append_pair("order_by", "id")
                .append_pair("sort", "desc")
                .append_pair("page", "1")
                .append_pair("id_before", &lowest.to_string());
            let (headers, rows) = self.get_page::<Vec<ListedProject>>(url.clone()).await?;
            if rows.iter().any(|row| row.id >= lowest) {
                return self
                    .keyset_projects(base, junction, None, Some(lowest))
                    .await;
            }
            let more = self.next_piece(&url, &headers).is_some();
            lowest = rows.iter().map(|row| row.id).min().unwrap_or(lowest);
            let kept = kept_below(rows, Some(junction));
            if kept.is_empty() && more {
                continue;
            }
            return Ok((
                kept,
                more.then_some(ProjectPlace::Below { junction, lowest }),
            ));
        }
    }

    /// Keyset pages in ID order, from GitLab's next link's `query` when given, keeping projects
    /// that sort after `junction`. Without a link, the first request is bound by `bound`, the
    /// lowest ID kept, so it starts below the last project shown, not at the top of the list. A
    /// first page that still holds a project at or above the bound means GitLab applies
    /// `id_before` in neither form, and the request fails rather than reading every page above
    /// the place.
    async fn keyset_projects(
        &self,
        base: &Url,
        junction: Junction,
        mut query: Option<String>,
        mut bound: Option<u64>,
    ) -> Result<(Vec<ListedProject>, Option<ProjectPlace>), Error> {
        loop {
            let mut url = base.clone();
            match (&query, bound) {
                (Some(query), _) => url.set_query(Some(query)),
                (None, bound) => {
                    let mut params = url.query_pairs_mut();
                    params
                        .append_pair("pagination", "keyset")
                        .append_pair("order_by", "id")
                        .append_pair("sort", "desc");
                    if let Some(lowest) = bound {
                        params.append_pair("id_before", &lowest.to_string());
                    }
                }
            }
            let (headers, rows) = self.get_page::<Vec<ListedProject>>(url.clone()).await?;
            if let Some(lowest) = bound.take()
                && rows.iter().any(|row| row.id >= lowest)
            {
                return Err(Error::Unavailable);
            }
            let next = self
                .next_piece(&url, &headers)
                .and_then(|next| next.link?.query().map(str::to_owned));
            let kept = kept_below(rows, Some(junction));
            let Some(next) = next else {
                return Ok((kept, None));
            };
            query = Some(next);
            if !kept.is_empty() {
                return Ok((
                    kept,
                    query.map(|query| ProjectPlace::Keyset { junction, query }),
                ));
            }
        }
    }

    fn project_lookup<'a>(&self, text: &'a str) -> Result<Option<ProjectLookup<'a>>, Error> {
        if let Some(id) = numeric_lookup(text.strip_prefix('#').unwrap_or(text)) {
            return Ok(Some(id));
        }
        if text.starts_with("//") {
            return Err(Error::InvalidRequest);
        }
        if text.contains("://") {
            let url = Url::parse(text).map_err(|_| Error::InvalidRequest)?;
            if url.scheme() == SSH_SCHEME {
                let path = self
                    .ssh_project_path(&url)
                    .map_err(|_| Error::InvalidRequest)?;
                return clone_lookup(path).map(Some);
            }
            if url.origin() != self.origin.origin()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return Err(Error::InvalidRequest);
            }
            let path = url.path().trim_matches('/');
            let path = path.split_once("/-/").map_or(path, |(path, _)| path);
            if let Some(id) = path.strip_prefix("projects/").and_then(numeric_lookup) {
                return Ok(Some(id));
            }
            return clone_lookup(path).map(Some);
        }
        if text
            .strip_prefix(SSH_USER)
            .is_some_and(|address| address.starts_with('@'))
        {
            let path = self
                .scp_project_path(text)
                .map_err(|_| Error::InvalidRequest)?;
            return clone_lookup(path).map(Some);
        }
        let path = trim_git_suffix(text.trim_end_matches('/'));
        Ok(catalog_project_path(path).then_some(ProjectLookup::Path {
            path: Cow::Borrowed(path),
            search_on_miss: true,
        }))
    }

    async fn exact_project(
        &self,
        target: ProjectLookup<'_>,
        view: ProjectView,
    ) -> Result<CatalogPage, Error> {
        let result = match &target {
            ProjectLookup::Id(Some(id)) => self.project(id).await,
            ProjectLookup::Id(None) => Err(Error::NotFound),
            ProjectLookup::Path { path, .. } => self.project_by_path(path).await,
        };
        let project = match result {
            Ok(project) => project,
            Err(Error::NotFound) => {
                return Ok(CatalogPage {
                    items: Vec::new(),
                    next: None,
                });
            }
            Err(error) => return Err(error),
        };
        if let ProjectLookup::Path { path, .. } = target
            && !project.path_with_namespace.eq_ignore_ascii_case(&path)
        {
            return Err(Error::Conflict);
        }
        let id = project.id;
        let mut item = project_item(gitlab_id(id)?, Some(&project.path_with_namespace));
        if view != ProjectView::All && !self.project_in_view(id, view).await? {
            item.outside_view = Some(true);
        }
        Ok(CatalogPage {
            items: vec![item],
            next: None,
        })
    }

    /// Whether the project with GitLab's numeric ID `id`, one GitLab keeps, is in `view`.
    async fn project_in_view(&self, id: u64, view: ProjectView) -> Result<bool, Error> {
        let mut url = self.url("api/v4/projects")?;
        apply_view(&mut url, view);
        {
            let mut params = url.query_pairs_mut();
            params
                .append_pair("page", "1")
                .append_pair("per_page", "1")
                .append_pair("simple", "true")
                .append_pair("id_after", &(id - 1).to_string());
            if id < i64::MAX as u64 {
                params.append_pair("id_before", &(id + 1).to_string());
            }
        }
        let (headers, bytes) = self.get(url.clone(), METADATA_LIMIT).await?;
        let projects: Vec<Project> =
            serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        if self.next_piece(&url, &headers).is_some() {
            return Err(Error::Unavailable);
        }
        match projects.as_slice() {
            [] => Ok(false),
            [project] if project.id == id => Ok(true),
            _ => Err(Error::Unavailable),
        }
    }
}

fn clone_lookup(path: &str) -> Result<ProjectLookup<'static>, Error> {
    let escaped = path.to_ascii_lowercase();
    if escaped.contains("%2f") || escaped.contains("%5c") {
        return Err(Error::InvalidRequest);
    }
    let decoded = percent_decode_str(path.trim_matches('/'))
        .decode_utf8()
        .map_err(|_| Error::InvalidRequest)?;
    let path = trim_git_suffix(&decoded);
    if !catalog_project_path(path) {
        return Err(Error::InvalidRequest);
    }
    Ok(ProjectLookup::Path {
        path: Cow::Owned(path.to_owned()),
        search_on_miss: false,
    })
}

fn trim_git_suffix(path: &str) -> &str {
    path.split_at_checked(path.len().saturating_sub(4))
        .filter(|(_, ending)| ending.eq_ignore_ascii_case(".git"))
        .map_or(path, |(path, _)| path)
}

fn numeric_lookup(value: &str) -> Option<ProjectLookup<'static>> {
    (!value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| ProjectLookup::Id(value.parse::<u64>().ok().and_then(|id| gitlab_id(id).ok())))
}

fn catalog_project_path(path: &str) -> bool {
    valid_path(path)
        && path.split('/').all(|segment| segment != "-")
        && path
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-' | b'/'))
}

fn apply_view(url: &mut Url, view: ProjectView) {
    let parameter = match view {
        ProjectView::Member => "membership",
        ProjectView::Starred => "starred",
        ProjectView::All => return,
    };
    url.query_pairs_mut().append_pair(parameter, "true");
}

fn project_item(id: ProjectId, path: Option<&str>) -> CatalogItem {
    let label = shown_label(path.unwrap_or_default(), 512, id.as_str());
    CatalogItem {
        id: id.to_string(),
        path: Some(path.map_or_else(|| label.clone(), str::to_owned)),
        label,
        board_id: None,
        state: None,
        board_type: None,
        status_ids: Vec::new(),
        estimate_field: None,
        reviewer: None,
        outside_view: None,
    }
}

/// A project's place in GitLab's own order: its creation time, then its ID.
fn junction(row: &ListedProject) -> Option<Junction> {
    let created = row
        .created_at
        .as_deref()?
        .parse::<jiff::Timestamp>()
        .ok()?
        .as_millisecond();
    Some(Junction {
        created,
        id: row.id,
    })
}

/// The rows of `rows` that sort after `last`, newest first, each ID once.
fn kept_below(rows: Vec<ListedProject>, last: Option<Junction>) -> Vec<ListedProject> {
    let mut ids = HashSet::with_capacity(rows.len());
    rows.into_iter()
        .filter(|row| last.is_none_or(|last| junction(row).is_some_and(|place| place < last)))
        .filter(|row| ids.insert(row.id))
        .collect()
}
