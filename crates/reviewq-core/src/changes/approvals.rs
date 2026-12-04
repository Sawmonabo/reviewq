//! The merge request's approvals and approval rules, and the approvals route.

use std::io;

use reviewq_protocol::api::changes as dto;
use reviewq_protocol::api::changes::approvals::StreamedList;
use reviewq_protocol::ids::numbers::SafeCount;
use reviewq_protocol::ids::provider::UserId;
use reviewq_protocol::ids::{GitSha, ReviewId};
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;
use serde::Deserialize;

use super::{Changes, check_source, parse_review, read_source};
use crate::Error;
use crate::actor::Actor;
use crate::providers::git_hosting::discussions::{ApprovalFacts, ApprovalRule, Approver};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalQuery {
    source_sha: Option<GitSha>,
}

impl Changes<'_> {
    /// The merge request's approvals and approval rules, as the Git host reports them now. The
    /// approvers and rules are written into the reply as they are read from where they are kept.
    pub async fn approvals(
        &self,
        actor: Actor,
        review: &str,
        query: ApprovalQuery,
    ) -> Result<dto::approvals::ApprovalViewResponse, Error> {
        let review_id = parse_review(review)?;
        let source = read_source(self.core, &actor, &review_id).await?;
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
        check_source(self.core, &actor, &review_id, &source).await?;
        let mut warnings = Vec::new();
        if current.approvals.is_none() {
            warnings.push(dto::ApprovalWarning::ApprovalsUnavailable);
        }
        if current.rules.is_none() {
            warnings.push(dto::ApprovalWarning::RulesUnavailable);
        }
        let rules = current
            .rules
            .map(|rows| StreamedList::new(rows.into_rows().map(|row| row.and_then(rule))));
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
                    .map(|value| facts(value, source.context.identity_id.clone()))
                    .transpose()?,
                rules,
                warnings,
            },
        })
    }
}

/// The approval facts, with the approvers written as they are read from where they are kept.
fn facts(
    facts: ApprovalFacts,
    account: Option<UserId>,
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
        approvers: StreamedList::new(
            facts
                .approvers
                .into_rows()
                .map(move |row| row.and_then(|person| approver(person, account.as_ref()))),
        ),
    })
}

/// One approver as the reply shows it. The provider kept only times the reply can show.
fn approver(person: Approver, account: Option<&UserId>) -> io::Result<dto::approvals::Approver> {
    Ok(dto::approvals::Approver {
        is_you: account.map(|id| *id == person.id),
        id: person.id,
        username: person.username,
        name: person.name,
        approved_at: person
            .approved_at_ms
            .map(|value| Timestamp::from_unix_milliseconds(value).ok_or_else(out_of_range))
            .transpose()?,
    })
}

/// One approval rule as the reply shows it.
fn rule(row: ApprovalRule) -> io::Result<dto::approvals::ApprovalRule> {
    Ok(dto::approvals::ApprovalRule {
        id: row.id,
        name: row.name,
        approved: row.approved,
        required: SafeCount::new(u64::from(row.required)).ok_or_else(out_of_range)?,
        approved_count: row
            .approved_count
            .map(|value| SafeCount::new(value as u64).ok_or_else(out_of_range))
            .transpose()?,
    })
}

fn out_of_range() -> io::Error {
    io::Error::other("A kept approval value is out of range.")
}
