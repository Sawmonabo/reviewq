//! The six reviewing tools: the one handler every reviewing call goes through, whichever way it
//! arrived, so a call is checked, bound and answered the same way on every path.

use reviewq_core::providers::agents::provider::CallerLookup;
use reviewq_core::reports;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::{Core, Error};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::reviewing::ReviewingInput;
use reviewq_protocol::tools::reviewing::results::{
    FindingReceipt, HeldReceipt, NoteReceipt, ReadDraftReply, SubmitReceipt,
};
use serde::Serialize;
use serde_json::Value;

use crate::tools::draft_cursor;

/// Largest tool route body: a 128 KiB input with its binding. The Claude bridge answers a
/// larger input itself with the validator's own refusal.
pub const MAX_TOOL_BODY_BYTES: usize = 160 * 1024;

/// What one reviewing tool returns, serialized as that tool's result.
#[derive(Serialize)]
#[serde(untagged)]
pub enum ReviewingResult {
    Finding(FindingReceipt),
    Note(NoteReceipt),
    Page(ReadDraftReply),
    Submitted(SubmitReceipt),
    Held(HeldReceipt),
}

/// Runs one reviewing tool call from `caller`, an agent of `provider`: checks `input` with
/// core's validators and makes core's call. A `read_draft` cursor is opened before the call
/// and the next page's position sealed after it.
///
/// Fails with `Unavailable` before start-up installed the provider names, with
/// `InvalidFields` listing every refused field, from the validator or from core, uncapped: the
/// reply writer caps the list. A call core cannot tie to a run's lead or a verified child
/// fails with core's error for it, and core's other errors pass through.
pub async fn call(
    core: &Core,
    provider: HostProvider,
    caller: CallerLookup,
    tool: Tool,
    input: &Value,
) -> Result<ReviewingResult, Error> {
    let input = core
        .validators()?
        .validate(tool, input)
        .map_err(Error::InvalidFields)?;
    let reports = core.reports();
    Ok(match input {
        ReviewingInput::SaveFinding(input) => ReviewingResult::Finding(
            reports::save_finding(&reports, provider, caller, input).await?,
        ),
        ReviewingInput::SetFindingOutcome(input) => ReviewingResult::Finding(
            reports::set_finding_outcome(&reports, provider, caller, input).await?,
        ),
        ReviewingInput::SaveSection(input) => {
            ReviewingResult::Note(reports::save_section(&reports, provider, caller, input).await?)
        }
        ReviewingInput::ReadDraft(input) => {
            let after = input
                .cursor
                .as_ref()
                .map(|cursor| draft_cursor::decode(core, cursor))
                .transpose()?;
            let seal = |next| draft_cursor::encode(core, next);
            ReviewingResult::Page(
                reports::read_draft(&reports, provider, caller, input, after, seal).await?,
            )
        }
        ReviewingInput::SubmitReview(input) => ReviewingResult::Submitted(
            reports::submit_review(&reports, provider, caller, input).await?,
        ),
        ReviewingInput::WaitForUser(input) => {
            ReviewingResult::Held(reports::wait_for_user(&reports, provider, caller, input).await?)
        }
    })
}
