//! A board's tickets in its statuses and scope, one page at a time. The board's own list is
//! read by page token to its end. If Jira repeats a token, or 5,000 tickets came while the last
//! page still had one, the reader moves to Jira's search with the board's filter, and from
//! there to one project at a time, each page bound by the last key kept. The queue drops a
//! ticket it already read.

use std::hash::{DefaultHasher, Hash, Hasher};

use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{BoardScope, ScopedTicket, TicketPage};
use reviewq_core::providers::paging::Position;
use reviewq_core::providers::shown_label;
use reviewq_core::settings::workspace::BoardSelectionDraft;
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::provider::{SprintId, StatusId};
use reviewq_utils::text::bounded_line;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::boards::{BOARDS_PATH, numeric_id, valid_estimate_field};
use super::client::{Jira, METADATA_LIMIT, jira_id, number, valid_id};
use super::issues::optional_label;
use super::jql::scope_clauses;
use super::keys::{split_key, valid_issue_key};
use super::tickets::estimate;

#[cfg(test)]
mod tests;

/// The longest next page token ReviewQ passes back to Jira.
const MAX_PAGE_TOKEN_BYTES: usize = 4096;
/// How many tickets one token route reads before a page that still has a token moves the
/// reader to the next route.
const ROUTE_TICKETS: u32 = 5_000;
const SEARCH_PATH: &str = "rest/api/3/search/jql";

/// Where a board's ticket list goes on.
#[derive(Deserialize, Serialize)]
struct TicketPlace {
    route: TicketRoute,
    /// Tickets this route read so far.
    read: u32,
    /// A hash of each token this route sent, to see a repeat.
    tokens: Vec<u64>,
    /// The board's saved filter, read once when the reader leaves the board's own list.
    filter: Option<u64>,
}

#[derive(Deserialize, Serialize)]
enum TicketRoute {
    /// The board's own issue list.
    Board { token: Option<String> },
    /// Jira's search with the board's filter.
    Search { token: Option<String> },
    /// The configured project at `project`, after the key `after`, in key order.
    Keys {
        project: usize,
        after: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    issues: Vec<Issue>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct Issue {
    key: String,
    fields: Value,
}

impl Jira {
    /// One page of `board`'s issues in its statuses and scope, from `sprint` when given. A
    /// ticket whose status or project no longer matches was changed after Jira matched it, so
    /// it is left out.
    pub(super) async fn issue_page(
        &self,
        board: &BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<Position>,
        limit: u16,
    ) -> Result<TicketPage, Error> {
        self.ticket_page(board, sprint, continuation, limit, false)
            .await
    }

    /// One page of the tickets `sprint` of `board` holds in the board's scope, in every status.
    pub(super) async fn sprint_ticket_page(
        &self,
        board: &BoardScope,
        sprint: SprintId,
        continuation: Option<Position>,
    ) -> Result<TicketPage, Error> {
        self.ticket_page(board, Some(sprint), continuation, 100, true)
            .await
    }

    /// [`Self::issue_page`], or with `every_status` in every status.
    async fn ticket_page(
        &self,
        board: &BoardScope,
        sprint: Option<SprintId>,
        continuation: Option<Position>,
        limit: u16,
        every_status: bool,
    ) -> Result<TicketPage, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::InvalidRequest);
        }
        let spec = &board.selection;
        let board_id = number(spec.board_id.as_str()).map_err(|_| Error::InvalidRequest)?;
        let sprint = sprint
            .map(|id| number(id.as_str()).map_err(|_| Error::InvalidRequest))
            .transpose()?;
        if sprint.is_some() && board.board_type != BoardType::Scrum {
            return Err(Error::InvalidRequest);
        }
        let mut place = continuation
            .as_ref()
            .map(Position::read::<TicketPlace>)
            .transpose()?
            .unwrap_or(TicketPlace {
                route: TicketRoute::Board { token: None },
                read: 0,
                tokens: Vec::new(),
                filter: None,
            });
        let statuses = if every_status {
            None
        } else {
            Some(status_numbers(&spec.statuses)?)
        };
        let mut clauses = match &statuses {
            Some(statuses) => vec![format!("status IN ({})", join_ids(statuses)?)],
            None => Vec::new(),
        };
        clauses.extend(scope_clauses(spec)?);
        let mut fields = "summary,project,status,assignee,priority".to_owned();
        if let Some(estimate) = &spec.estimate_field {
            if !valid_estimate_field(estimate) {
                return Err(Error::InvalidRequest);
            }
            fields.push(',');
            fields.push_str(estimate);
        }
        let (path, jql, token) = match &place.route {
            TicketRoute::Board { token } => {
                let path = match sprint {
                    Some(id) => format!("rest/software/1.0/board/{board_id}/sprint/{id}/issue"),
                    None => format!("rest/software/1.0/board/{board_id}/issue"),
                };
                (path, clauses.join(" AND "), token.clone())
            }
            TicketRoute::Search { token } => {
                let jql = self
                    .board_query(board_id, &mut place.filter, sprint, &clauses)
                    .await?;
                (SEARCH_PATH.to_owned(), jql, token.clone())
            }
            TicketRoute::Keys { project, after } => {
                let Some(key) = spec.ticket_project_keys.get(*project) else {
                    if *project == 0 {
                        return Err(Error::Unavailable);
                    }
                    return Ok(TicketPage {
                        items: Vec::new(),
                        continuation: None,
                    });
                };
                let mut bound = vec![format!("project = \"{key}\"")];
                bound.extend(clauses.iter().cloned());
                if let Some(after) = after {
                    bound.push(format!("key > \"{after}\""));
                }
                let jql = self
                    .board_query(board_id, &mut place.filter, sprint, &bound)
                    .await?;
                (
                    SEARCH_PATH.to_owned(),
                    format!("{jql} ORDER BY key ASC"),
                    None,
                )
            }
        };
        let mut parameters = vec![("fields", fields), ("maxResults", limit.to_string())];
        if !jql.is_empty() {
            parameters.push(("jql", jql));
        }
        if let Some(next) = &token {
            parameters.push(("nextPageToken", next.clone()));
        }
        let result: Page = self.read_page(&path, &parameters).await?;
        let received = u32::try_from(result.issues.len()).unwrap_or(u32::MAX);
        let last_key = result.issues.last().map(|issue| issue.key.clone());
        let mut items = Vec::with_capacity(result.issues.len());
        for issue in result.issues {
            if let Some(ticket) = scoped_ticket(issue, spec, statuses.as_deref())? {
                items.push(ticket);
            }
        }
        let continuation = match place.route {
            TicketRoute::Keys { project, after } => {
                // A page whose last key does not move past the bound would repeat: the reader
                // goes on to the next project instead.
                let route = match last_key
                    .filter(|key| valid_issue_key(key) && after.as_ref() != Some(key))
                {
                    Some(last) => TicketRoute::Keys {
                        project,
                        after: Some(last),
                    },
                    _ => TicketRoute::Keys {
                        project: project + 1,
                        after: None,
                    },
                };
                Some(TicketPlace { route, ..place })
            }
            TicketRoute::Board { .. } | TicketRoute::Search { .. } => {
                match result.next_page_token {
                    None => None,
                    Some(next) => {
                        let read = place.read.saturating_add(received);
                        let hash = token_hash(&next);
                        if !bounded_line(&next, MAX_PAGE_TOKEN_BYTES)
                            || place.tokens.contains(&hash)
                            || read >= ROUTE_TICKETS
                        {
                            Some(next_route(place))
                        } else {
                            let mut tokens = place.tokens;
                            tokens.push(hash);
                            let route = match place.route {
                                TicketRoute::Board { .. } => {
                                    TicketRoute::Board { token: Some(next) }
                                }
                                _ => TicketRoute::Search { token: Some(next) },
                            };
                            Some(TicketPlace {
                                route,
                                read,
                                tokens,
                                filter: place.filter,
                            })
                        }
                    }
                }
            }
        };
        Ok(TicketPage {
            items,
            continuation: continuation.as_ref().map(Position::new).transpose()?,
        })
    }

    /// `clauses` inside the board's saved filter, and in `sprint` when given. The filter is read
    /// from the board's configuration the first time.
    async fn board_query(
        &self,
        board: u64,
        filter: &mut Option<u64>,
        sprint: Option<u64>,
        clauses: &[String],
    ) -> Result<String, Error> {
        let id = match *filter {
            Some(id) => id,
            None => {
                let row: Value = self
                    .read(
                        &format!("{BOARDS_PATH}/{board}/configuration"),
                        &[],
                        METADATA_LIMIT,
                    )
                    .await?;
                let id = numeric_id(&row["filter"]["id"])
                    .filter(|id| valid_id(*id))
                    .ok_or(Error::Unavailable)?;
                *filter = Some(id);
                id
            }
        };
        let mut all = vec![format!("filter = {id}")];
        if let Some(sprint) = sprint {
            all.push(format!("sprint = {sprint}"));
        }
        all.extend(clauses.iter().cloned());
        Ok(all.join(" AND "))
    }
}

/// The place where the route after `place`'s starts.
fn next_route(place: TicketPlace) -> TicketPlace {
    let route = match place.route {
        TicketRoute::Board { .. } => TicketRoute::Search { token: None },
        TicketRoute::Search { .. } | TicketRoute::Keys { .. } => TicketRoute::Keys {
            project: 0,
            after: None,
        },
    };
    TicketPlace {
        route,
        read: 0,
        tokens: Vec::new(),
        filter: place.filter,
    }
}

fn token_hash(token: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish()
}

/// The ticket `issue` holds, or `None` when its key, project or status no longer matches the
/// board. With no `statuses`, every status matches.
fn scoped_ticket(
    issue: Issue,
    spec: &BoardSelectionDraft,
    statuses: Option<&[u64]>,
) -> Result<Option<ScopedTicket>, Error> {
    let fields = issue.fields;
    let Some(project) = fields["project"]["key"].as_str() else {
        return Ok(None);
    };
    let matches_key = split_key(&issue.key).is_some_and(|(prefix, _)| prefix == project);
    let Some(status_id) = numeric_id(&fields["status"]["id"]) else {
        return Ok(None);
    };
    if !matches_key
        || !valid_issue_key(&issue.key)
        || statuses.is_some_and(|statuses| !statuses.contains(&status_id))
        || (!spec.ticket_project_keys.is_empty()
            && !spec.ticket_project_keys.iter().any(|key| key == project))
    {
        return Ok(None);
    }
    let key = issue.key.parse().map_err(|_| Error::Unavailable)?;
    let (estimate, estimate_warning) = estimate(&fields, spec.estimate_field.as_slice());
    let status_id: StatusId = jira_id(status_id)?;
    Ok(Some(ScopedTicket {
        title: shown_label(
            fields["summary"].as_str().unwrap_or_default(),
            4096,
            &issue.key,
        ),
        status: shown_label(
            fields["status"]["name"].as_str().unwrap_or_default(),
            512,
            status_id.as_str(),
        ),
        key,
        project: project.to_owned(),
        status_id,
        estimate,
        estimate_warning: estimate_warning.map(str::to_owned),
        assignee: optional_label(&fields["assignee"], "displayName"),
        priority: optional_label(&fields["priority"], "name"),
    }))
}

fn join_ids(ids: &[u64]) -> Result<String, Error> {
    if ids.is_empty() || ids.len() > 100 || ids.iter().any(|id| !valid_id(*id)) {
        return Err(Error::InvalidRequest);
    }
    Ok(ids.iter().map(u64::to_string).collect::<Vec<_>>().join(","))
}

/// The numbers of a board's saved statuses; `InvalidRequest` when one is not written as Jira
/// writes its IDs.
fn status_numbers(ids: &[StatusId]) -> Result<Vec<u64>, Error> {
    ids.iter()
        .map(|id| number(id.as_str()).map_err(|_| Error::InvalidRequest))
        .collect()
}
