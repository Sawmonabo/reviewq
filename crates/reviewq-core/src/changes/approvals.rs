//! The merge request's approvals and approval rules, and the approvals route.

use reviewq_protocol::api::changes as dto;
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::provider::UpstreamIdDto;
use reviewq_protocol::ids::{GitSha, ReviewId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;
use serde::Deserialize;

use super::{Changes, check_source, parse_review, read_source};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::discussions::ApprovalFacts;
use crate::settings::RuntimeSources;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalQuery {
    source_sha: Option<GitSha>,
}

impl Changes<'_> {
    /// The merge request's approvals and approval rules, as the Git host reports them now.
    pub async fn approvals(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: &str,
        query: ApprovalQuery,
    ) -> Result<dto::approvals::ApprovalViewResponse, Error> {
        let review_id = parse_review(review)?;
        let source = read_source(self.core, sources, &actor, &review_id).await?;
        let state = source.state()?;
        let expected = query
            .source_sha
            .map(|value| value.as_str().parse().map_err(|_| Error::InvalidRequest))
            .transpose()?;
        let current = state
            .reads
            .approvals(
                source.value.identity.clone(),
                expected,
                source.context.scope.additional_reviewers.clone(),
            )
            .await?;
        check_source(self.core, sources, &actor, &review_id, &source).await?;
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
                            required: SafeCount::new(u64::from(row.required))
                                .ok_or(Error::Internal)?,
                            approved_count: row
                                .approved_count
                                .map(|value| SafeCount::new(value as u64).ok_or(Error::Internal))
                                .transpose()?,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()
            })
            .transpose()?;
        Ok(Success {
            cursor: source.cursor,
            data: dto::approvals::ApprovalView {
                review_id: ReviewId::new(review).map_err(|_| Error::Internal)?,
                source_sha: current.head.clone(),
                observed_at: Timestamp::from_unix_milliseconds(current.observed_at_ms)
                    .ok_or(Error::Unavailable)?,
                personal_approval: current.personal_approval,
                approvals: current
                    .approvals
                    .map(|value| facts(value, source.context.gitlab_account))
                    .transpose()?,
                rules,
                warnings,
            },
        })
    }
}

fn facts(
    facts: ApprovalFacts,
    account: Option<u64>,
) -> Result<dto::approvals::ApprovalFacts, Error> {
    Ok(dto::approvals::ApprovalFacts {
        approved: facts.approved,
        required: facts
            .required
            .map(|value| SafeCount::new(u64::from(value)).ok_or(Error::Internal))
            .transpose()?,
        left: facts
            .left
            .map(|value| SafeCount::new(u64::from(value)).ok_or(Error::Internal))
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
                    approved_at: person
                        .approved_at_ms
                        .map(|value| {
                            Timestamp::from_unix_milliseconds(value).ok_or(Error::Unavailable)
                        })
                        .transpose()?,
                })
            })
            .collect::<Result<_, Error>>()?,
    })
}
