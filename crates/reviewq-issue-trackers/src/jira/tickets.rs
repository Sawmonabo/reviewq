//! A ticket's details and its comments as Markdown, with each comment's link and the length
//! of the text Jira sent.

use reviewq_core::Error;
use reviewq_core::providers::issue_trackers::provider::{
    CommentOrder, TicketDetail, TicketIdentity, TicketOpening,
};
use reviewq_core::providers::safe_label;
use reviewq_protocol::ids::TicketKey;
use serde_json::Value;

use super::boards::{numeric_id, valid_estimate_field};
use super::client::{Jira, METADATA_LIMIT};
use super::comments::COMMENTS_PAGE;
use super::issues::optional_label;
use super::keys::{split_key, valid_issue_key};
use super::wiki::to_markdown;

pub(super) use cache::Cache;

mod cache;

/// The warning for an estimate field whose value is not a number of points.
const ESTIMATE_INVALID: &str = "jira_estimate_invalid";
/// The warning for estimate fields that hold different numbers.
const ESTIMATE_CONFLICT: &str = "jira_estimate_conflict";
const DESCRIPTION_LIMIT: usize = 256 * 1024;

impl Jira {
    pub(super) async fn ticket_identity(&self, key: TicketKey) -> Result<TicketIdentity, Error> {
        let (identity, _, _) = self.ticket(key, "summary,project".into()).await?;
        Ok(identity)
    }

    pub(super) async fn ticket_detail(
        &self,
        key: TicketKey,
        mut estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
    ) -> Result<TicketOpening, Error> {
        if !(1..=COMMENTS_PAGE).contains(&limit)
            || estimate_fields
                .iter()
                .any(|field| !valid_estimate_field(field))
        {
            return Err(Error::InvalidRequest);
        }
        estimate_fields.sort_unstable();
        estimate_fields.dedup();
        let fetch = || self.fetch_ticket_detail(key.clone(), estimate_fields.clone(), limit, order);
        let result = if let Some(lease) = &self.lease {
            lease.check().await?;
            let result = self
                .ticket_cache
                .read(
                    key.clone(),
                    estimate_fields.clone(),
                    limit,
                    order,
                    fetch,
                    |issue| self.authorized_comments(key.clone(), issue, None, limit, order),
                )
                .await;
            lease.check().await?;
            result
        } else {
            fetch().await
        };
        self.invalidate_on_denial(&key, result)
    }

    async fn fetch_ticket_detail(
        &self,
        key: TicketKey,
        estimate_fields: Vec<String>,
        limit: u16,
        order: CommentOrder,
    ) -> Result<TicketOpening, Error> {
        let fields = std::iter::once(
            "summary,project,status,priority,assignee,reporter,issuetype,labels,components,description,updated",
        )
        .chain(estimate_fields.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(",");
        let (identity, id, fields) = self.ticket(key, fields).await?;
        let updated_at_ms = match &fields["updated"] {
            Value::Null => None,
            Value::String(updated) => Some(time(updated)?),
            _ => return Err(Error::Unavailable),
        };
        let description = match &fields["description"] {
            Value::Null => None,
            Value::String(text) if text.len() <= DESCRIPTION_LIMIT => {
                Some(to_markdown(text).into_owned())
            }
            Value::String(_) => return Err(Error::PayloadTooLarge),
            _ => return Err(Error::Unavailable),
        };
        let (estimate, warning) = estimate(&fields, &estimate_fields);
        let comments = self.first_comments(&identity.key, id, limit, order).await?;
        let detail = TicketDetail {
            identity,
            status: optional_label(&fields["status"], "name"),
            priority: optional_label(&fields["priority"], "name"),
            assignee: optional_label(&fields["assignee"], "displayName"),
            assignee_id: account_id(&fields["assignee"])?,
            reporter: optional_label(&fields["reporter"], "displayName"),
            reporter_id: account_id(&fields["reporter"])?,
            issue_type: optional_label(&fields["issuetype"], "name"),
            labels: detail_names(&fields["labels"], None)?,
            components: detail_names(&fields["components"], Some("name"))?,
            description,
            estimate,
            updated_at_ms,
            warning,
        };
        Ok(TicketOpening { detail, comments })
    }

    pub(super) fn invalidate_on_denial<T>(
        &self,
        key: &TicketKey,
        result: Result<T, Error>,
    ) -> Result<T, Error> {
        if result.as_ref().is_err_and(|error| {
            error.refuses_access()
                || matches!(
                    error,
                    Error::NotFound | Error::Conflict | Error::CursorExpired
                )
        }) {
            self.ticket_cache.remove(key);
        }
        result
    }

    async fn ticket(
        &self,
        key: TicketKey,
        fields: String,
    ) -> Result<(TicketIdentity, u64, Value), Error> {
        let (id, fields) = self.ticket_fields(&key, fields).await?;
        let title = safe_label(fields["summary"].as_str().ok_or(Error::Unavailable)?, 4096)?;
        Ok((TicketIdentity { key, title }, id, fields))
    }

    pub(super) async fn ticket_fields(
        &self,
        key: &TicketKey,
        fields: String,
    ) -> Result<(u64, Value), Error> {
        if !valid_issue_key(key.as_str()) {
            return Err(Error::InvalidRequest);
        }
        let mut item: Value = self
            .read(
                &format!("rest/api/2/issue/{key}"),
                &[("fields", fields)],
                METADATA_LIMIT,
            )
            .await?;
        let fields = item["fields"].take();
        let (project, _) = split_key(key.as_str()).ok_or(Error::Internal)?;
        // Jira answers for an issue that was moved under its new key, so the key as asked
        // names no issue any more.
        if item["key"].as_str() != Some(key.as_str())
            || fields["project"]["key"].as_str() != Some(project)
        {
            return Err(Error::NotFound);
        }
        let id = numeric_id(&item["id"]).ok_or(Error::Unavailable)?;
        Ok((id, fields))
    }
}

/// The estimate the `columns` of an issue's `fields` agree on, or the warning when one is not
/// a number of points or two differ.
pub(super) fn estimate(fields: &Value, columns: &[String]) -> (Option<f64>, Option<&'static str>) {
    let mut estimate = None;
    for value in columns
        .iter()
        .filter_map(|column| fields.get(column))
        .filter(|value| !value.is_null())
    {
        let Some(points) = value
            .as_f64()
            .filter(|number| number.is_finite() && *number >= 0.0)
        else {
            return (None, Some(ESTIMATE_INVALID));
        };
        if estimate.is_some_and(|previous| previous != points) {
            return (None, Some(ESTIMATE_CONFLICT));
        }
        estimate = Some(points);
    }
    (estimate, None)
}

pub(super) fn time(value: &str) -> Result<i64, Error> {
    value
        .parse::<jiff::Timestamp>()
        .map(|time| time.as_millisecond())
        .map_err(|_| Error::Unavailable)
}

pub(super) fn account_id(person: &Value) -> Result<Option<String>, Error> {
    person["accountId"]
        .as_str()
        .map(|id| safe_label(id, 512))
        .transpose()
}

fn detail_names(value: &Value, member: Option<&str>) -> Result<Vec<String>, Error> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value.as_array().ok_or(Error::Unavailable)?;
    if entries.len() > 256 {
        return Err(Error::PayloadTooLarge);
    }
    entries
        .iter()
        .map(|item| {
            let value = member.map_or(item, |key| &item[key]);
            safe_label(value.as_str().ok_or(Error::Unavailable)?, 512)
        })
        .collect()
}
