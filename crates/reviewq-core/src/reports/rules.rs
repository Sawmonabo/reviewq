//! The pure rules that decide passes, the stop gate, settling and the kind of each published
//! version.
//!
//! Rules take a small struct of facts the caller already read and return a decision. They do
//! no I/O and read no clock, so the store applies them inside its transactions and the app
//! applies them to a snapshot.

use reviewq_protocol::api::reports::{CallerRole, PassState, Verdict, VersionState};
use reviewq_protocol::ids::FindingId;
use reviewq_protocol::ids::numbers::RecordRevision;
use reviewq_protocol::tools::Tool;

use super::passes::FrozenBatch;
use super::snapshot::RevisionEvidence;

/// Blocks the stop gate allows in one stop sequence. The next stop request of that sequence
/// lets the turn end.
const MAX_STOP_BLOCKS: u8 = 2;

/// What the stop gate knows about one stop request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StopFacts {
    /// Who is stopping.
    pub role: CallerRole,
    /// The state of the run's pass, or `None` with no pass. `Closed` counts as no pass.
    pub pass: Option<PassState>,
    /// A blocking question or permission request is pending in the session.
    pub pending_question: bool,
    /// The host's `stopHookActive`: this stop follows a block. `false` starts a new sequence.
    pub stop_hook_active: bool,
    /// Blocks already recorded for this turn's current stop sequence; 0 when the stored count
    /// belongs to another turn.
    pub blocks: u8,
}

/// The gate's answer and the block count the store records for the sequence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopDecision {
    /// Let the turn end.
    Release {
        /// The sequence's count to store: 0 when this request started a new sequence.
        blocks: u8,
    },
    /// Ask the lead for its closing call before the turn ends.
    Block {
        /// The sequence's count to store, including this block.
        blocks: u8,
    },
}

/// What settling knows about one run, read from stored session state. No provider is asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettleFacts {
    pub lead_idle: bool,
    /// Every child the run knows of is idle.
    pub children_idle: bool,
    pub recovery_pending: bool,
    /// The state of the run's pass, or `None` with no pass. `Closed` counts as no pass.
    pub pass: Option<PassState>,
    /// The run has a published version, which an update follows.
    pub has_version: bool,
    /// Some record changed after the run's current version, or, on a run with no version,
    /// some record was saved.
    pub unpublished: bool,
}

/// What settling does for a run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Settlement {
    Nothing,
    /// Publish an update that carries the parent's verdict, revision and coverage.
    PublishUpdate,
    /// Record `unfinished_review` for the open pass.
    Unfinished,
}

/// What a `submit_review` call states and finds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClosingFacts<'a> {
    /// The run has a published version.
    pub has_version: bool,
    /// The run's open or waiting pass. A waiting pass can still be closed.
    pub pass: Option<ClosingPass<'a>>,
    /// The verdict the call gave.
    pub verdict: Option<Verdict>,
    /// The revision the call gave.
    pub revision: Option<&'a RevisionEvidence>,
    /// The call set `fullReview` to true.
    pub full_review: bool,
    /// The call gave at least one assessment.
    pub assessments: bool,
}

/// The run's open or waiting pass, as a closing call closes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosingPass<'a> {
    FullReview,
    /// A selected-thread pass, with the batch it froze.
    SelectedThreads(&'a FrozenBatch),
}

/// The version a closing call publishes, with what deciding it proved.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosingPlan<'a> {
    /// A full review, which every first version is, with the call's verdict and revision.
    FullReview {
        verdict: Verdict,
        revision: &'a RevisionEvidence,
    },
    /// The close of a selected-thread pass, which reviews the batch's checked SHA.
    SelectedThreads { batch: &'a FrozenBatch },
    /// An update of a run with a version and no pass.
    Update,
}

/// A closing call the lead corrects in its turn. Each names one input field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClosingError {
    /// `/fullReview`: a selected-thread pass cannot close as a full review.
    FullReviewInSelectedThreads,
    /// `/assessments`: assessments belong to a selected-thread pass.
    AssessmentsWithoutSelectedThreads,
    /// `/verdict`: a full review, which includes every first version, needs a verdict.
    MissingVerdict,
    /// `/revision`: a full review, which includes every first version, needs a revision.
    MissingRevision,
}

/// Whether `role` may call reviewing tool `tool`. Only the lead closes: `submit_review` and
/// `wait_for_user` refuse a child.
pub fn may_call(tool: Tool, role: CallerRole) -> bool {
    match role {
        CallerRole::Lead => true,
        CallerRole::Child => matches!(
            tool,
            Tool::SaveFinding | Tool::SetFindingOutcome | Tool::SaveSection | Tool::ReadDraft
        ),
    }
}

/// Whether filing or changing a record opens a full-review pass: only on a run with no
/// published version and no pass that is not closed, because a first version needs a verdict
/// and a reviewed revision. Starting a review opens a full-review pass and a delivered batch a
/// selected-thread pass; a message the user sends, report feedback and a publication action
/// open nothing.
pub fn record_opens_pass(has_version: bool, pass_open: bool) -> bool {
    !has_version && !pass_open
}

/// Blocks only a lead's stop while its pass is open and not waiting, no blocking question or
/// permission is pending, and fewer than `MAX_STOP_BLOCKS` blocks were given in this stop
/// sequence. A stop with `stop_hook_active` false starts a new sequence at 0. Never blocks a
/// child, a turn that owes nothing, or a turn in which `wait_for_user` paused the pass.
pub fn stop_decision(facts: StopFacts) -> StopDecision {
    let earlier = if facts.stop_hook_active {
        facts.blocks
    } else {
        0
    };
    let owes = match (facts.role, facts.pass) {
        (CallerRole::Lead, Some(PassState::Open)) => !facts.pending_question,
        (CallerRole::Lead, Some(PassState::Waiting | PassState::Closed) | None)
        | (CallerRole::Child, _) => false,
    };
    if owes && earlier < MAX_STOP_BLOCKS {
        StopDecision::Block {
            blocks: earlier + 1,
        }
    } else {
        StopDecision::Release { blocks: earlier }
    }
}

/// A run is settled when its lead and every known child are idle and no recovery is pending.
/// A settled run with an open pass that is not waiting is unfinished. A settled run with a
/// version, no pass and unpublished records gets an update. Anything else needs nothing yet:
/// records on a run with no version and no pass, which archiving the review leaves, wait for
/// the lead, whose next record opens a full-review pass and whose `submit_review` publishes
/// them as a full review.
pub fn settle(facts: SettleFacts) -> Settlement {
    if !facts.lead_idle || !facts.children_idle || facts.recovery_pending {
        return Settlement::Nothing;
    }
    match facts.pass {
        Some(PassState::Open) => Settlement::Unfinished,
        Some(PassState::Waiting) => Settlement::Nothing,
        Some(PassState::Closed) | None if facts.has_version && facts.unpublished => {
            Settlement::PublishUpdate
        }
        Some(PassState::Closed) | None => Settlement::Nothing,
    }
}

/// The version a closing call publishes, or every error in it. A run with no version gets a
/// full review whatever pass is open, so a review with no findings can publish. Then an open
/// pass decides. With no pass, `fullReview` asks for a full review and otherwise the call
/// publishes an update. A full review needs the call's verdict and revision.
pub fn closing_plan(facts: ClosingFacts<'_>) -> Result<ClosingPlan<'_>, Vec<ClosingError>> {
    let batch = match facts.pass {
        Some(ClosingPass::SelectedThreads(batch)) => Some(batch),
        Some(ClosingPass::FullReview) | None => None,
    };
    let mut errors = Vec::new();
    if batch.is_some() && facts.full_review {
        errors.push(ClosingError::FullReviewInSelectedThreads);
    }
    if batch.is_none() && facts.assessments {
        errors.push(ClosingError::AssessmentsWithoutSelectedThreads);
    }
    let plan = match (facts.has_version, batch) {
        (true, Some(batch)) => Some(ClosingPlan::SelectedThreads { batch }),
        (true, None) if facts.pass.is_none() && !facts.full_review => Some(ClosingPlan::Update),
        _ => None,
    };
    let plan = plan.or_else(|| match (facts.verdict, facts.revision) {
        (Some(verdict), Some(revision)) => Some(ClosingPlan::FullReview { verdict, revision }),
        (verdict, revision) => {
            if verdict.is_none() {
                errors.push(ClosingError::MissingVerdict);
            }
            if revision.is_none() {
                errors.push(ClosingError::MissingRevision);
            }
            None
        }
    });
    match plan {
        Some(plan) if errors.is_empty() => Ok(plan),
        _ => Err(errors),
    }
}

/// The active findings of the parent version that `touched` lacks, in `parent_active` order.
/// A full review refuses to publish while any remain: the lead changes or assesses each.
pub fn untouched_findings(parent_active: &[FindingId], touched: &[FindingId]) -> Vec<FindingId> {
    parent_active
        .iter()
        .copied()
        .filter(|id| !touched.contains(id))
        .collect()
}

/// How a finding relates to the parent version, from its revision on the parent's active set
/// (`None` when the parent lacks it), its current revision and whether its current outcome
/// retires it. A retiring outcome decides first. `None` means the version leaves the finding
/// out: it was retired before any version showed it, or retired on an earlier version.
pub fn version_state(
    parent_revision: Option<RecordRevision>,
    current_revision: RecordRevision,
    retired: bool,
) -> Option<VersionState> {
    match (parent_revision, retired) {
        (None, true) => None,
        (None, false) => Some(VersionState::New),
        (Some(_), true) => Some(VersionState::Retired),
        (Some(parent), false) if parent == current_revision => Some(VersionState::Carried),
        (Some(_), false) => Some(VersionState::Updated),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settle_and_gate_decisions() {
        let settled = SettleFacts {
            lead_idle: true,
            children_idle: true,
            recovery_pending: false,
            pass: None,
            has_version: true,
            unpublished: false,
        };
        let settle_cases = [
            (
                "a child still working",
                SettleFacts {
                    children_idle: false,
                    pass: Some(PassState::Open),
                    ..settled
                },
                Settlement::Nothing,
            ),
            (
                "a waiting pass",
                SettleFacts {
                    pass: Some(PassState::Waiting),
                    unpublished: true,
                    ..settled
                },
                Settlement::Nothing,
            ),
            (
                "a pending recovery",
                SettleFacts {
                    recovery_pending: true,
                    pass: Some(PassState::Open),
                    ..settled
                },
                Settlement::Nothing,
            ),
            (
                "unpublished records with no pass",
                SettleFacts {
                    unpublished: true,
                    ..settled
                },
                Settlement::PublishUpdate,
            ),
            (
                "an open pass at rest",
                SettleFacts {
                    pass: Some(PassState::Open),
                    unpublished: true,
                    ..settled
                },
                Settlement::Unfinished,
            ),
        ];
        for (case, facts, expected) in settle_cases {
            assert_eq!(settle(facts), expected, "{case}");
        }

        // Each stop request feeds back the count the previous answer told the store to keep.
        let lead = |pass, stop_hook_active, blocks| StopFacts {
            role: CallerRole::Lead,
            pass: Some(pass),
            pending_question: false,
            stop_hook_active,
            blocks,
        };
        let gate_cases = [
            (
                "first stop blocks",
                lead(PassState::Open, false, 0),
                StopDecision::Block { blocks: 1 },
            ),
            (
                "second stop blocks",
                lead(PassState::Open, true, 1),
                StopDecision::Block { blocks: 2 },
            ),
            (
                "third stop releases",
                lead(PassState::Open, true, 2),
                StopDecision::Release { blocks: 2 },
            ),
            (
                "a fresh stop starts again",
                lead(PassState::Open, false, 2),
                StopDecision::Block { blocks: 1 },
            ),
            (
                "a waiting pass is never blocked",
                lead(PassState::Waiting, false, 0),
                StopDecision::Release { blocks: 0 },
            ),
        ];
        for (case, facts, expected) in gate_cases {
            assert_eq!(stop_decision(facts), expected, "{case}");
        }
    }
}
