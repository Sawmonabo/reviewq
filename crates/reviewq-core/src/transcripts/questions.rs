//! Question parts: how a question the agent asked was answered.

use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub enum QuestionOutcome {
    Answered(BTreeMap<String, Vec<String>>),
    Closed,
}
