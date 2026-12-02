use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::discussions::ApprovalFacts;
use reviewq_protocol::api::changes as dto;
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{GitSha, ReviewId};
use reviewq_protocol::timestamp::Timestamp;
use serde::Deserialize;

use super::{ApiError, Entry, Path, Query, check_source, parse_review, read_source};
use crate::entry::pages::{count, parse, success};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::entry) struct ApprovalQuery {
    source_sha: Option<GitSha>,
}

pub(in crate::entry) async fn approvals(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<ApprovalQuery>,
) -> Result<Json<dto::approvals::ApprovalViewResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let review_id = parse_review(&review)?;
    let source = read_source(&entry, &actor, &review_id).await?;
    let provider = source
        .context
        .reader
        .as_ref()
        .map(|connection| &connection.changes)
        .ok_or(Error::Unavailable)?;
    let expected = query
        .source_sha
        .map(|value| parse(value.as_str()))
        .transpose()?;
    let current = provider
        .approvals(
            source.value.identity.clone(),
            expected,
            source.context.scope.additional_reviewers.clone(),
        )
        .await?;
    check_source(&entry, &actor, &review_id, &source).await?;
    let mut warnings = Vec::new();
    if current.approvals.is_none() {
        warnings.push(dto::ApprovalWarning::ApprovalsUnavailable);
    }
    if current.rules.is_none() {
        warnings.push(dto::ApprovalWarning::RulesUnavailable);
    }
    let rules = current
        .rules
        .map(|rows| {
            rows.into_iter()
                .map(|row| {
                    Ok(dto::approvals::ApprovalRule {
                        id: UpstreamIdDto::try_from(row.id).map_err(|_| Error::Unavailable)?,
                        name: row.name,
                        approved: row.approved,
                        required: count(u64::from(row.required))?,
                        approved_count: row
                            .approved_count
                            .map(|value| count(value as u64))
                            .transpose()?,
                    })
                })
                .collect::<Result<Vec<_>, Error>>()
        })
        .transpose()?;
    Ok(Json(success(
        dto::approvals::ApprovalView {
            review_id: ReviewId::new(&review).map_err(|_| Error::Internal)?,
            source_sha: current.head.clone(),
            observed_at: timestamp(current.observed_at_ms)?,
            personal_approval: current.personal_approval,
            approvals: current
                .approvals
                .map(|value| facts(value, source.context.gitlab_account))
                .transpose()?,
            rules,
            warnings,
        },
        source.cursor,
    )?))
}

fn facts(
    facts: ApprovalFacts,
    account: Option<u64>,
) -> Result<dto::approvals::ApprovalFacts, Error> {
    Ok(dto::approvals::ApprovalFacts {
        approved: facts.approved,
        required: facts
            .required
            .map(|value| count(u64::from(value)))
            .transpose()?,
        left: facts
            .left
            .map(|value| count(u64::from(value)))
            .transpose()?,
        approvers: facts
            .approvers
            .into_iter()
            .map(|person| {
                Ok(dto::approvals::Approver {
                    id: UpstreamIdDto::try_from(person.id).map_err(|_| Error::Unavailable)?,
                    username: person.username,
                    name: person.name,
                    is_you: account.map(|id| id == person.id),
                    approved_at: person.approved_at_ms.map(timestamp).transpose()?,
                })
            })
            .collect::<Result<_, Error>>()?,
    })
}

fn timestamp(value: i64) -> Result<Timestamp, Error> {
    Timestamp::from_unix_milliseconds(value).ok_or(Error::Unavailable)
}
