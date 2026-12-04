//! The eight managing tools: the one switch the MCP server and the plugin bridge's management
//! route run, which answers with the result's JSON text, encoded and measured once, and the
//! tools' own shaping: list and page sizes, what the tools read and call, the run a call reads,
//! the dashboard address, the reply to an ambiguous target and what an agent reads of a launch
//! with no saved attempt.

use std::net::SocketAddr;

use reviewq_core::actor::Actor;
use reviewq_core::launch::{Unsaved, WaitCause};
use reviewq_core::queue::RunSummary;
use reviewq_core::queue::resolve::{self as targets, ResolvedReview, resolve};
use reviewq_core::{Core, Error};
use reviewq_protocol::api::queue::UnfinishedLookup;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{PageCursor, ReviewId, RunId, SessionKey};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_protocol::tools::{Tool, ToolNames};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::mcp::server::fits;
use crate::providers::AGENT_PROVIDERS;
use crate::tools::{arguments, tool_error_text};

mod agents;
mod reviews;

/// The `state` of a reply that asks the caller to choose: among reviews, or among runs.
const AMBIGUOUS: &str = "ambiguous";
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

/// One run of a review as a list of runs shows it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListedRun<'a> {
    run_id: &'a str,
    lead_session_key: &'a str,
    provider: &'a str,
    lead_name: Option<&'a str>,
    started_at: Option<Timestamp>,
    dashboard: String,
}

/// The reply to a target that names more than one review: the reviews' addresses to choose from.
#[derive(Serialize)]
struct Alternatives {
    state: &'static str,
    choices: Vec<String>,
}

/// The reply to a target that names no one review yet: the reviews to choose from, or a lookup
/// that has not finished, with the cursor the same call goes on from.
#[derive(Serialize)]
#[serde(untagged)]
enum Unresolved {
    Alternatives(Alternatives),
    Unfinished(UnfinishedLookup),
}

/// The runs a call that names no session chooses among when the review has more than one: the
/// newest `CHOICE_RUNS` of them and how many there are.
struct AmbiguousRuns {
    choices: Vec<RunSummary>,
    total: u64,
}

/// Runs one managing call for `actor`, cut off unanswered at `until`, and returns its result's
/// JSON text, which fits a tool result. A paged result was measured as its page was fitted, and
/// every other result is measured as its tool writes it.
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
    match tool {
        Tool::SearchReviews => reviews::list(services, actor, arguments(input)?).await,
        Tool::GetReview => reviews::get(services, actor, arguments(input)?).await,
        Tool::GetFindings => reviews::findings(services, actor, arguments(input)?).await,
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
    }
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

/// The reply to a target that names more than one review.
fn alternatives(urls: Vec<String>) -> Alternatives {
    Alternatives {
        state: AMBIGUOUS,
        choices: urls,
    }
}

/// The review `target` names and the session it or `session_key` names. `Err` holds the reply
/// to a target that names more than one review, or whose lookup has not finished. `cursor` is
/// the one an earlier call's unfinished lookup answered.
async fn target(
    services: Services<'_>,
    actor: &Actor,
    target: &str,
    session_key: Option<&SessionKey>,
    cursor: Option<PageCursor>,
) -> Result<Result<(ReviewId, Option<SessionKey>), Unresolved>, Error> {
    let (review, found) = match resolve(services.core, actor, target, cursor).await? {
        ResolvedReview::Review(id, session) => (id, session),
        ResolvedReview::Alternatives(urls) => {
            return Ok(Err(Unresolved::Alternatives(alternatives(urls))));
        }
        ResolvedReview::Unfinished(unfinished) => {
            return Ok(Err(Unresolved::Unfinished(unfinished)));
        }
    };
    let session = targets::session(found, session_key.map(|key| key.as_str()))?;
    Ok(Ok((review, session)))
}

/// The only run of `review`, for a call that names no session. `Err` holds the runs to choose
/// from when there are more; `NotFound` when there is none.
async fn only_run(
    services: Services<'_>,
    actor: &Actor,
    review: &ReviewId,
) -> Result<Result<RunSummary, AmbiguousRuns>, Error> {
    let page = services
        .core
        .queue()
        .management_runs(actor.clone(), review.clone(), 0, CHOICE_RUNS)
        .await?
        .value;
    if page.total > 1 {
        return Ok(Err(AmbiguousRuns {
            choices: page.runs,
            total: page.total,
        }));
    }
    page.runs.into_iter().next().map(Ok).ok_or(Error::NotFound)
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
fn run_summary<'a>(
    services: Services<'_>,
    review: &ReviewId,
    run: &'a RunSummary,
) -> ListedRun<'a> {
    ListedRun {
        run_id: run.run_id.as_str(),
        lead_session_key: run.lead_session_key.as_str(),
        provider: run.provider.as_str(),
        lead_name: run.lead_name.as_deref(),
        started_at: Timestamp::from_unix_milliseconds(run.started_at_ms),
        dashboard: dashboard(services, review, Some(&run.run_id)),
    }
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
