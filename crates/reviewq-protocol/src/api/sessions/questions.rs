//! Live agent question forms and explicit human responses.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::api::sessions::QuestionMode;
use crate::api::sessions::QuestionState;
use crate::ids::{
    ResourceId, RunId, SessionKey, SubmissionId, TranscriptCursor, TranscriptItemId, TurnId,
};
use crate::reply::Success;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Answer {
    pub submission_id: SubmissionId,
    pub turn_id: TurnId,
    pub item_id: TranscriptItemId,
    pub answers: BTreeMap<String, Values>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(schemars::JsonSchema)]
pub struct Values {
    pub answers: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Form {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub request_id: ResourceId,
    pub turn_id: TurnId,
    pub item_id: TranscriptItemId,
    pub blocking: bool,
    pub mode: QuestionMode,
    pub answerable: bool,
    pub status: QuestionState,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub answered_elsewhere: bool,
    /// While an answer is being sent: its carrier has not confirmed it by the moment the
    /// terminal is offered beside it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub offers_terminal: bool,
    /// While an answer is being sent: the composer is free again, though the answer waits for
    /// its own end.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub frees_composer: bool,
    pub questions: Vec<Question>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "TranscriptCursor")]
    pub locator: Option<TranscriptCursor>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Choice>,
    pub is_other: bool,
    pub is_secret: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Choice {
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "String")]
    pub preview: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
#[derive(schemars::JsonSchema)]
pub struct Forms {
    pub run_id: RunId,
    pub session_key: SessionKey,
    pub available: bool,
    pub items: Vec<Form>,
}

pub type FormsResponse = Success<Forms>;
pub type AnswerResponse = Success<Form>;
