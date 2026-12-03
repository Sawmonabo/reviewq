//! Lifecycle observations from the exact registered Claude companion.

use std::collections::BTreeMap;

use reviewq_protocol::ids::{InputId, ReportHash, TurnId};
use sha2::{Digest, Sha256};

use super::{ClaudeTurnResult, HostActivity};
use crate::Error;
use crate::sessions::readiness::ReadyWorkflow;
use crate::transcripts::TranscriptSession;

pub use process::ClaudeHost;

mod process;

pub struct ClaudeHeartbeat {
    pub generation: String,
    pub sequence: u64,
    pub activity: Option<HostActivity>,
    pub turn: Option<TurnId>,
    pub step: Option<u64>,
    pub question_id: Option<InputId>,
    pub latest_prompt: Option<InputId>,
    pub latest_prompt_turn: Option<TurnId>,
    pub latest_prompt_manual: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The process hosting the session, as the heartbeat helper named its parent.
    pub host: Option<ClaudeHost>,
    /// The SHA-256 of the companion proof the report carried, which its generation's first
    /// report registers and every later report and plugin request must match.
    pub proof: [u8; 32],
}

impl ClaudeHeartbeat {
    pub fn validate(&self) -> Result<(), Error> {
        if self.generation.len() != 32
            || !self
                .generation
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.sequence == 0
            || self.sequence > 9_007_199_254_740_991
            || (self.latest_prompt_manual && self.latest_prompt_turn.is_none())
            || self
                .model
                .as_ref()
                .is_some_and(|value| !setting(value, 128))
            || self
                .effort
                .as_ref()
                .is_some_and(|value| !setting(value, 64))
            || self.host.as_ref().is_some_and(|host| !host.is_valid())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(())
    }
}

pub struct ClaudeHeartbeatResult {
    pub label: String,
}

pub type ClaudeQuestionAnswers = BTreeMap<String, String>;

pub struct ClaudeWorkflowContext {
    pub session: TranscriptSession,
    pub active_turn: Option<TurnId>,
    pub active_prompt: Option<InputId>,
    pub idle: bool,
    pub request: Option<InputId>,
    pub ready: Option<ReadyWorkflow>,
    pub terminal: Option<ClaudeTurnResult>,
}

/// Exact canonical native result, independent of JSON field order.
pub fn claude_answer_digest(answers: &ClaudeQuestionAnswers) -> Option<ReportHash> {
    if !(1..=4).contains(&answers.len()) {
        return None;
    }
    let mut digest = Sha256::new();
    for (prompt, answer) in answers {
        if prompt.is_empty() || prompt.len() > 8192 || answer.is_empty() || answer.len() > 8192 {
            return None;
        }
        for field in [prompt, answer] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
    }
    Some(ReportHash::from_sha256(digest.finalize().into()))
}

fn setting(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
