use std::io;
use std::sync::Mutex;

use serde::ser::{Error as _, SerializeSeq};
use serde::{Serialize, Serializer};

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
    #[schemars(with = "Option<Vec<ApprovalRule>>")]
    pub rules: Option<StreamedList<ApprovalRule>>,
    pub warnings: Vec<ApprovalWarning>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct ApprovalFacts {
    pub approved: Option<bool>,
    pub required: Option<SafeCount>,
    pub left: Option<SafeCount>,
    #[schemars(with = "Vec<Approver>")]
    pub approvers: StreamedList<Approver>,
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

/// A list written as its rows are read, so a reply never holds it whole. It is written once.
pub struct StreamedList<T>(Mutex<Option<Rows<T>>>);

impl<T> StreamedList<T> {
    pub fn new(rows: impl Iterator<Item = io::Result<T>> + Send + 'static) -> Self {
        Self(Mutex::new(Some(Box::new(rows))))
    }
}

impl<T: Serialize> Serialize for StreamedList<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rows = self
            .0
            .lock()
            .ok()
            .and_then(|mut rows| rows.take())
            .ok_or_else(|| S::Error::custom("The list was written already."))?;
        let mut list = serializer.serialize_seq(None)?;
        for row in rows {
            list.serialize_element(&row.map_err(S::Error::custom)?)?;
        }
        list.end()
    }
}

pub type ApprovalViewResponse = Success<ApprovalView>;

/// The rows of a [`StreamedList`] not yet written.
type Rows<T> = Box<dyn Iterator<Item = io::Result<T>> + Send>;
