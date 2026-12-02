//! `wait_for_user`, which holds the open pass, and the stop gate, whose block reason names what
//! the pass owes and how many findings are saved.

use std::fmt::Write as _;

use reviewq_protocol::api::reports::{NoteSection, PassKind, PassState};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{GitSha, InvalidId, RunId, TurnId};
use reviewq_protocol::tools::Tool;

use super::refusals::{for_agent, root};
use super::rules::{GateDecision, SettleFacts};
use super::{CallBinding, FindingLine, HookSession, Reports, capitalized, push_quoted, sections};
use crate::Error;

/// The store's identity of one pass.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PassId(i64);

impl PassId {
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for PassId {
    type Error = InvalidId;

    /// Fails for zero and negative values.
    fn try_from(value: i64) -> Result<Self, Self::Error> {
        if value < 1 {
            return Err(InvalidId);
        }
        Ok(Self(value))
    }
}

/// The run's pass that is not closed: what it owes and for which discussions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenPass {
    pub id: PassId,
    pub kind: PassKind,
    /// `Open` or `Waiting`.
    pub state: PassState,
    /// The frozen batch of a selected-thread pass.
    pub batch: Option<FrozenBatch>,
    /// The question the last `wait_for_user` asked: the one a waiting pass waits on, or, once
    /// the lead's next turn reopened the pass, the one it asked before. `None` when the pass
    /// was never held.
    pub question: Option<String>,
}

/// The selected-thread batch a pass closes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrozenBatch {
    pub id: String,
    /// The source SHA the batch froze. It is the reviewed revision of the version that closes
    /// the pass.
    pub checked_sha: GitSha,
    pub target_sha: Option<GitSha>,
    /// The selected discussions, each owed one assessment.
    pub discussion_ids: Vec<String>,
}

/// `wait_for_user`: the pass it paused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HoldReceipt {
    pub pass: PassKind,
    /// Records of the run with a change no published version shows yet.
    pub unpublished: u32,
}

/// A host's stop hook asking whether the session's turn may end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GateRequest {
    pub session: HookSession,
    pub turn: Option<TurnId>,
    /// The host's `stopHookActive`: this stop follows a block.
    pub stop_hook_active: bool,
}

/// The gate's decision and what a block reason names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GateAnswer {
    pub decision: GateDecision,
    pub pass: Option<OpenPass>,
    pub active_findings: u32,
}

/// What the read-back after compaction shows the lead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadBack {
    pub pass: Option<OpenPass>,
    /// Every active finding, newest change first.
    pub findings: Vec<FindingLine>,
}

/// A run that may need settling, with the facts `settle` decides from and what a failure it
/// finds records.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettleCandidate {
    pub run: RunId,
    /// The run's draft sequence when read. A failure found by settling is recorded at it.
    pub sequence: Revision,
    /// The pass `facts.pass` describes: the pass an `unfinished_review` names. `None` with no
    /// pass, when an `update_failed` names only the run.
    pub pass: Option<PassId>,
    /// Findings saved, for an `unfinished_review` reason.
    pub active_findings: u32,
    /// The sections of the notes saved when the open pass is a full review, so an
    /// `unfinished_review` reason can name the notes its closing call still needs. `None`
    /// for a selected-thread pass or no pass.
    pub full_review_notes: Option<Vec<NoteSection>>,
    pub facts: SettleFacts,
}

/// Holds the run's open pass with `question`, the question the user must answer, until the
/// lead's next turn starts. Completes no assessment and lets the turn end.
///
/// Fails with a root field error when no pass is open, or when the call does not come from
/// the run's lead: from a child, or from a session the store attributes to no run. Other store
/// errors pass through.
pub async fn wait_for_user(
    reports: &Reports<'_>,
    binding: CallBinding,
    question: String,
) -> Result<HoldReceipt, Error> {
    let session = binding.session.clone();
    match reports.hold_pass(binding, question).await {
        Ok(Some(receipt)) => Ok(receipt),
        Ok(None) => Err(root(
            "No review is open, so there is nothing to pause. Ask your question in your reply instead.",
        )),
        Err(error) => Err(for_agent(reports, &session, Tool::WaitForUser, error).await),
    }
}

/// Answers a host's stop hook. The store applies `rules::gate` to its stored facts and records
/// the block count. Returns the block reason the host shows the model, or `None` to let the
/// turn end.
pub async fn gate(reports: &Reports<'_>, request: GateRequest) -> Result<Option<String>, Error> {
    let answer = reports.answer_gate(request).await?;
    Ok(block_reason(&answer))
}

/// The reason for a block, in under 600 characters plus a question the lead asked before the
/// pass reopened: how many findings are saved, what each of the two calls does, and that one
/// of them is owed before the turn ends. `None` for a release.
fn block_reason(answer: &GateAnswer) -> Option<String> {
    let GateDecision::Block { .. } = answer.decision else {
        return None;
    };
    let owed = answer.pass.as_ref().map_or_else(
        || {
            format!(
                "Call {}, which shows the user what is saved, or {} if the review must wait for the user's reply.",
                Tool::SubmitReview.as_str(),
                Tool::WaitForUser.as_str()
            )
        },
        owed,
    );
    Some(format!(
        "This review is not submitted yet, and {}. {owed} Make one of these calls before you stop.",
        findings_saved(answer.active_findings)
    ))
}

/// `no finding is saved yet`, `1 finding is saved` or `{count} findings are saved`.
pub(super) fn findings_saved(count: u32) -> String {
    match count {
        0 => "no finding is saved yet".to_owned(),
        1 => "1 finding is saved".to_owned(),
        count => format!("{count} findings are saved"),
    }
}

/// What `pass` owes, for an agent. While it waits: the question the lead asked, quoted as data
/// on one line, and the closing call once the user replies. Once the lead's next turn reopened
/// it after a hold: that question again, the closing call if the lead has the answer and
/// `wait_for_user` again if it still waits. While it is open and was never held: the closing
/// call with what it needs and that only it publishes, and `wait_for_user` for a review that
/// must wait on the user, which publishes nothing. The gate, the read-back and `read_draft`'s
/// open pass all state it in these words.
pub fn owed(pass: &OpenPass) -> String {
    let closing = closing_call(pass);
    let wait = Tool::WaitForUser.as_str();
    match (pass.state, &pass.question) {
        (PassState::Waiting, Some(question)) => {
            let mut sentence = asked(question, "");
            let _ = write!(sentence, ". Once the user replies, {closing}.");
            sentence
        }
        (PassState::Waiting, None) => {
            format!("Once the user replies to your question, {closing}.")
        }
        (PassState::Open | PassState::Closed, Some(question)) => {
            let mut sentence = asked(question, " earlier");
            let _ = write!(
                sentence,
                ". If you now have the answer, {closing}: only that call shows the user what is saved. If the review still waits for the answer, call {wait} again with that question and ask it in your reply as well."
            );
            sentence
        }
        (PassState::Open | PassState::Closed, None) => format!(
            "{}: only that call shows the user what is saved. If the review must wait for the user's answer to a question, call {wait} with that question instead and ask it in your reply as well; {wait} publishes nothing and only records that the review is waiting.",
            capitalized(&closing)
        ),
    }
}

/// `You asked the user this{when} with wait_for_user, quoted as you wrote it: "…"`.
fn asked(question: &str, when: &str) -> String {
    let mut sentence = format!(
        "You asked the user this{when} with {}, quoted as you wrote it: ",
        Tool::WaitForUser.as_str()
    );
    // The tool input already bounds the question, so it is quoted whole.
    push_quoted(&mut sentence, question, usize::MAX);
    sentence
}

/// The closing call `pass` owes, as an instruction: `call submit_review with …`. A full
/// review needs a verdict, the reviewed commit and the required sections saved; a
/// selected-thread check needs one assessment per selected discussion. Either needs a proposed
/// comment on each finding still open.
fn closing_call(pass: &OpenPass) -> String {
    let submit = Tool::SubmitReview.as_str();
    let needs = match pass.kind {
        PassKind::FullReview => format!(
            "your verdict and the reviewed commit, with {} saved",
            sections::named(&sections::REQUIRED_NOTES).unwrap_or_default()
        ),
        PassKind::SelectedThreads => {
            match pass.batch.as_ref().map(|batch| batch.discussion_ids.len()) {
                Some(1) => "one assessment for the selected discussion".to_owned(),
                Some(count) => {
                    format!("one assessment for each of the {count} selected discussions")
                }
                None => "one assessment for each selected discussion".to_owned(),
            }
        }
    };
    format!("call {submit} with {needs} and a proposedComment on each finding still open")
}
