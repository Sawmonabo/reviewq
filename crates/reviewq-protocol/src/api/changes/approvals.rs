use serde::Serialize;

use crate::api::changes::ApprovalWarning;
use crate::ids::numbers::SafeCount;
use crate::ids::provider::{ApprovalRuleId, UserId};
use crate::ids::{GitSha, ReviewId};
use crate::reply::Success;
use crate::timestamp::Timestamp;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ApprovalView {
    pub review_id: ReviewId,
    pub source_sha: GitSha,
    pub observed_at: Timestamp,
    pub personal_approval: Option<bool>,
    pub approvals: Option<ApprovalFacts>,
    pub rules: Option<Vec<ApprovalRule>>,
    pub warnings: Vec<ApprovalWarning>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ApprovalFacts {
    pub approved: Option<bool>,
    pub required: Option<SafeCount>,
    pub left: Option<SafeCount>,
    pub approvers: Vec<Approver>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Approver {
    pub id: UserId,
    pub username: Option<String>,
    pub name: Option<String>,
    pub is_you: Option<bool>,
    pub approved_at: Option<Timestamp>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ApprovalRule {
    pub id: ApprovalRuleId,
    pub name: String,
    pub approved: bool,
    pub required: SafeCount,
    pub approved_count: Option<SafeCount>,
}

pub type ApprovalViewResponse = Success<ApprovalView>;
