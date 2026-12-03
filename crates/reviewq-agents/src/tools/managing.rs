//! The eight managing tools: the one switch the MCP server and the Claude bridge's management
//! route run, which answers with the result's JSON text, encoded and measured once, and the
//! tools' own shaping: list and page sizes, what the tools read and call, the run a call reads,
//! the dashboard address, the reply to an ambiguous target and what an agent reads of a launch
//! with no saved attempt.

use std::net::SocketAddr;

use reviewq_core::actor::Actor;
use reviewq_core::launch::{Unsaved, WaitCause};
use reviewq_core::queue::RunSummary;
use reviewq_core::{Core, Error};
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{ReviewId, RunId, SessionKey};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::{Tool, ToolNames};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use crate::mcp::server::fits;
use crate::providers::AGENT_PROVIDERS;
use crate::tools::{arguments, tool_error_text};

mod agents;
mod reviews;

/// Runs read when a call names no session and the review may have several to choose from.
const CHOICE_RUNS: u16 = 10;
/// Findings per page when the call names no limit; a finding with its full text can run to
/// about 40 KiB, so a default page stays near the size of a transcript page.
const DEFAULT_FINDINGS: u16 = 10;
/// Report versions per page when the call names no limit.
const DEFAULT_VERSIONS: u16 = 10;
const LAUNCH_QUEUED: &str = "A launch that has not started within a day of being queued ends. Check it with get_review, launchSubmissionId set to this submissionId.";
const LAUNCH_STARTING: &str =
    "Starting. Check it with get_review, launchSubmissionId set to this submissionId.";
const LAUNCH_UNKNOWN: &str = "ReviewQ has no launch for this submissionId.";
/// Reviews or runs per list when the call names no limit, and the most it may ask for.
const LIST_SIZE: u16 = 25;
/// The most findings or versions one page may ask for.
const MAX_PAGE: u16 = 25;

/// What the managing tools read and call: core, the provider names their texts give, and the
/// browser's address, which the service holds beside core.
#[derive(Clone, Copy)]
pub(crate) struct Services<'a> {
    pub(crate) core: &'a Core,
    pub(crate) names: &'a ToolNames,
    /// The browser's address, which every dashboard link names.
    pub(crate) browser: SocketAddr,
}

/// Runs one managing call for `actor`, cut off unanswered at `until`, and returns its result's
/// JSON text, which fits a tool result. A paged result was measured as its page was fitted, and
/// every other result is measured here.
///
/// Fails with `InvalidRequest` for a tool that is not a managing tool or an input the tool
/// cannot read, with `PayloadTooLarge` for a result above `MAX_MANAGEMENT_RESULT_BYTES`, and
/// otherwise as the tool does.
pub(crate) async fn call(
    services: Services<'_>,
    actor: Actor,
    tool: Tool,
    input: Map<String, Value>,
    until: Instant,
) -> Result<Box<RawValue>, Error> {
    let result = match tool {
        Tool::SearchReviews => return reviews::list(services, actor, arguments(input)?).await,
        Tool::GetReview => return reviews::get(services, actor, arguments(input)?).await,
        Tool::GetFindings => return reviews::findings(services, actor, arguments(input)?).await,
        Tool::ReadAgentTranscript => agents::transcript(services, actor, arguments(input)?).await,
        Tool::SendAgentMessage => agents::send(services, actor, arguments(input)?).await,
        Tool::StartReview => agents::start(services, actor, arguments(input)?, until).await,
        Tool::AnswerAgentQuestion => agents::answer(services, actor, arguments(input)?).await,
        Tool::SetThreadFollowups => agents::followups(services, actor, arguments(input)?).await,
        Tool::SaveFinding
        | Tool::SetFindingOutcome
        | Tool::SaveSection
        | Tool::ReadDraft
        | Tool::SubmitReview
        | Tool::WaitForUser
        | Tool::TrackAction => Err(Error::InvalidRequest),
    };
    measured(&result?)
}

/// `value` as JSON text, encoded once. A `String` becomes the text without being copied,
/// though the allocation is shrunk to its length.
fn encoded(value: &impl Serialize) -> Result<Box<RawValue>, Error> {
    serde_json::value::to_raw_value(value).map_err(|_| Error::Internal)
}

/// `value`'s JSON text, when it fits a tool result; otherwise `PayloadTooLarge`.
fn measured(value: &impl Serialize) -> Result<Box<RawValue>, Error> {
    let text = encoded(value)?;
    if fits(&text)? {
        Ok(text)
    } else {
        Err(Error::PayloadTooLarge)
    }
}

/// The reply to a target that names more than one review: the reviews' addresses to choose from.
fn alternatives(urls: Vec<String>) -> Value {
    json!({"state":"ambiguous", "choices": urls})
}

/// The dashboard address of `review`, at `run`'s agent tab when a run is named.
fn dashboard(services: Services<'_>, review: &ReviewId, run: Option<&RunId>) -> String {
    dashboard_session(services, review, run, None)
}

/// `dashboard`, with `session` selected.
fn dashboard_session(
    services: Services<'_>,
    review: &ReviewId,
    run: Option<&RunId>,
    session: Option<&SessionKey>,
) -> String {
    let root = services.browser;
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("view", if run.is_some() { "runs" } else { "queue" });
    query.append_pair("reviewId", review.as_str());
    if let Some(run) = run {
        query
            .append_pair("runId", run.as_str())
            .append_pair("tab", "agent");
    }
    if let Some(session) = session {
        query.append_pair("sessionKey", session.as_str());
    }
    format!("http://{root}/?{}", query.finish())
}

/// The size of a list of reviews or runs: `value`, or `LIST_SIZE` when the call names none.
/// `InvalidRequest` outside 1 to `LIST_SIZE`.
fn list_limit(value: Option<u16>) -> Result<u16, Error> {
    let value = value.unwrap_or(LIST_SIZE);
    (1..=LIST_SIZE)
        .contains(&value)
        .then_some(value)
        .ok_or(Error::InvalidRequest)
}

/// One run of `review` as a list of runs shows it.
fn run_summary(services: Services<'_>, review: &ReviewId, run: &RunSummary) -> Value {
    json!({
        "runId":run.run_id.as_str(),
        "leadSessionKey":run.lead_session_key.as_str(),
        "provider":run.provider.as_str(),
        "leadName":run.lead_name,
        "startedAt":Timestamp::from_unix_milliseconds(run.started_at_ms),
        "dashboard":dashboard(services, review, Some(&run.run_id)),
    })
}

/// `selection`, for a call that needs a run.
async fn select(
    services: Services<'_>,
    actor: &Actor,
    id: ReviewId,
    session: Option<SessionKey>,
) -> Result<(RunId, SessionKey), Error> {
    selection(services, actor, id, session)
        .await?
        .ok_or(Error::NotFound)
}

/// The run a call on review `id` reads: the run of `session`, or the lead's, which a review
/// with no registered lead lacks.
async fn selection(
    services: Services<'_>,
    actor: &Actor,
    id: ReviewId,
    session: Option<SessionKey>,
) -> Result<Option<(RunId, SessionKey)>, Error> {
    if let Some(session) = session {
        let run = services
            .core
            .sessions()
            .run_for_session(actor.clone(), id, session.clone())
            .await?;
        return Ok(Some((run, session)));
    }
    Ok(services
        .core
        .sessions()
        .resolve_selection(actor.clone(), id, None)
        .await?
        .value
        .lead()
        .map(|lead| (lead.run_id().clone(), lead.session_key().clone())))
}

/// What an agent reads of a launch with no saved attempt, with the provider names of `names`.
fn unsaved_status(names: &ToolNames, unsaved: Unsaved) -> String {
    match unsaved {
        Unsaved::Queued(_, cause) => queued_status(names, cause),
        Unsaved::Starting(_) => LAUNCH_STARTING.to_owned(),
        Unsaved::Refused(error) => format!(
            "Not started, and nothing was saved. {}",
            tool_error_text(error)
        ),
        Unsaved::Unknown => LAUNCH_UNKNOWN.to_owned(),
    }
}

/// The display name of the agent `provider`, as its descriptor gives it; `None` for another
/// kind of provider.
fn agent_name(provider: &ProviderId) -> Option<&'static str> {
    AGENT_PROVIDERS
        .iter()
        .map(|registration| registration.descriptor)
        .find(|descriptor| descriptor.owns(provider))
        .map(|descriptor| descriptor.name)
}

/// The sentence for a launch in line because `name` was busy or out of reach.
fn busy(name: &str) -> String {
    format!(
        "Queued: {name} was busy or could not be reached, so ReviewQ waits and tries again by itself."
    )
}

/// The size of a page of findings or versions: `limit`, or `default` when the call names none.
/// `InvalidRequest` outside 1 to `MAX_PAGE`.
fn page_limit(limit: Option<u16>, default: u16) -> Result<u16, Error> {
    let limit = limit.unwrap_or(default);
    (1..=MAX_PAGE)
        .contains(&limit)
        .then_some(limit)
        .ok_or(Error::InvalidRequest)
}

/// What an agent reads of a launch in line: what it waits for, as far as ReviewQ knows.
fn queued_status(names: &ToolNames, cause: Option<WaitCause>) -> String {
    let waits = match cause {
        None => "Queued for a free slot; ReviewQ starts it by itself when one frees.".to_owned(),
        // A launch waits on its agent or on the Git hosting provider.
        Some(WaitCause::Provider(provider)) => {
            busy(agent_name(&provider).unwrap_or(&names.git_hosting))
        }
        Some(WaitCause::ReviewQ) => {
            "Queued: ReviewQ was busy, so it waits and tries again by itself.".to_owned()
        }
    };
    format!("{waits} {LAUNCH_QUEUED}")
}
