//! The managing tools that act on the agents of a review: `read_agent_transcript`,
//! `send_agent_message`, `start_review`, `answer_agent_question` and `set_thread_followups`.
//! Each reads and calls through the core reads and commands the browser uses, so the actor's
//! scope and the session's checks are the browser's.

use std::time::Duration;

use reviewq_core::actor::Actor;
use reviewq_core::events::Snapshot;
use reviewq_core::followups::{
    MonitorCommand, MonitorReceipt, MonitorReplay, MonitorRequest, OriginalMonitorRequest,
    project_receipt, selection,
};
use reviewq_core::launch::{LaunchCommand, LaunchQueueState, LaunchReceipt, Started, Unsaved};
use reviewq_core::providers::agents::services::Presence;
use reviewq_core::queue::resolve::{self as targets, ResolvedReview, resolve};
use reviewq_core::sessions::messages::{feedback_reference, project};
use reviewq_core::sessions::{DeliveryReceipt, MessageBody, MessageReplay, Submission};
use reviewq_core::transcripts::{ContentRequest, PageRequest};
use reviewq_core::{Error, Result};
use reviewq_protocol::api::followups::{EnrollmentState, MonitorState};
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::api::transcripts::Direction;
use reviewq_protocol::ids::{ReviewId, RunId, SessionKey, SubmissionId};
use reviewq_protocol::tools::managing::{
    AnswerAgentQuestion, FollowupAction, ReadAgentTranscript, SendAgentMessage, SetThreadFollowups,
    StartReview, TranscriptRead,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

use super::{CHOICE_RUNS, Services, alternatives, dashboard, run_summary, select, unsaved_status};
use crate::tools::parse;

/// How long before its cut a `start_review` that waits for its own launch answers anyway, so
/// the answer is written before the call is cut off.
const ANSWER_MARGIN: Duration = Duration::from_secs(5);
/// The most bytes of one transcript part's content a call reads.
const CONTENT_BUDGET: u32 = 8 * 1024;
/// Transcript items per page when the call names no limit.
const DEFAULT_PAGE_ITEMS: u16 = 10;
/// The most transcript items one page may ask for.
const MAX_PAGE_ITEMS: u16 = 25;
/// The bytes of a transcript page when the call names its limit.
const NAMED_PAGE_BUDGET: usize = 32 * 1024;
/// The bytes of a transcript page when the call names no limit.
const PAGE_BUDGET: usize = 16 * 1024;

/// `answer_agent_question`: answers a question of the session the call names, or of the only
/// run's lead.
pub(super) async fn answer(
    services: Services<'_>,
    actor: Actor,
    args: AnswerAgentQuestion,
) -> Result<Value> {
    let core = services.core;
    let (review, target_session) =
        match resolve(core, services.settings, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let (run, session) = if let Some(session) = session {
        let run = core
            .sessions()
            .run_for_session(actor.clone(), review.clone(), session.clone())
            .await?;
        (run, session)
    } else {
        let choices = core
            .queue()
            .management_runs(actor.clone(), review.clone(), 0, CHOICE_RUNS)
            .await?
            .value;
        if choices.total > 1 {
            let choices: Vec<_> = choices
                .runs
                .iter()
                .map(|run| run_summary(services, &review, run))
                .collect();
            return Ok(
                json!({"state":"ambiguous","choices":choices,"dashboard":dashboard(services,&review,None)}),
            );
        }
        let selected = choices.runs.into_iter().next().ok_or(Error::NotFound)?;
        (selected.run_id, selected.lead_session_key)
    };
    let result = core
        .sessions()
        .answer_question(
            actor,
            run,
            session,
            Submission {
                request: args.request_id.as_str().to_owned(),
                id: parse(args.submission_id.as_str())?,
                answers: args.answers,
                address: None,
            },
            services.transcripts,
            services.sends_allowed,
        )
        .await?;
    serde_json::to_value(result.value).map_err(|_| Error::Internal)
}

/// `set_thread_followups`: configures, pauses, resumes or runs now the follow-up review of the
/// threads of a run's lead.
pub(super) async fn followups(
    services: Services<'_>,
    actor: Actor,
    args: SetThreadFollowups,
) -> Result<Value> {
    let core = services.core;
    let submission: SubmissionId = parse(args.submission_id.as_str())?;
    let canonical = serde_json::to_vec(&args).map_err(|_| Error::Internal)?;
    let digest = Sha256::digest(canonical).into();
    if let Some(found) = core
        .followups()
        .monitor_replay(
            actor.clone(),
            MonitorReplay::Original {
                submission: submission.clone(),
                digest,
            },
        )
        .await?
    {
        return followup_output(services, found.value);
    }
    let (review, target_session) =
        match resolve(core, services.settings, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let run = args
        .run_id
        .map(|value| parse::<RunId>(value.as_str()))
        .transpose()?;
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let explicit = exact_lead(services, &actor, &review, run, session.as_ref()).await?;
    let (command, transition_run) = match args.action {
        FollowupAction::Configure => {
            let run = match explicit {
                Some(run) => run,
                None => {
                    let choices = core
                        .queue()
                        .management_runs(actor.clone(), review.clone(), 0, CHOICE_RUNS)
                        .await?
                        .value;
                    if choices.total > 1 {
                        let choices: Vec<_> = choices
                            .runs
                            .iter()
                            .map(|run| run_summary(services, &review, run))
                            .collect();
                        return Ok(
                            json!({"state":"ambiguous","choices":choices,"dashboard":dashboard(services,&review,None)}),
                        );
                    }
                    choices
                        .runs
                        .into_iter()
                        .next()
                        .ok_or(Error::NotFound)?
                        .run_id
                }
            };
            let state = match args.state.unwrap_or(EnrollmentState::Enabled) {
                EnrollmentState::Enabled => MonitorState::Enabled,
                EnrollmentState::Paused => MonitorState::Paused,
            };
            let selections = args
                .threads
                .ok_or(Error::InvalidRequest)?
                .into_iter()
                .map(selection)
                .collect();
            (
                MonitorCommand::Configure {
                    run,
                    state,
                    selections,
                },
                None,
            )
        }
        other => {
            if args.threads.is_some() || args.state.is_some() {
                return Err(Error::InvalidRequest);
            }
            let command = match other {
                FollowupAction::Pause => MonitorCommand::Pause,
                FollowupAction::Resume => MonitorCommand::Resume,
                FollowupAction::ReviewNow if services.sends_allowed => MonitorCommand::ReviewNow,
                _ => return Err(Error::Forbidden),
            };
            (command, explicit)
        }
    };
    let result = core
        .followups()
        .execute(
            services.settings,
            actor,
            MonitorRequest {
                review,
                submission,
                expected_generation: args.expected_generation,
                command,
                original: Some(OriginalMonitorRequest {
                    digest,
                    transition_run,
                }),
            },
        )
        .await?;
    followup_output(services, result.value)
}

/// `send_agent_message`: sends a message to the lead of the run the call names or the only
/// run of the review, and answers with its delivery receipt.
pub(super) async fn send(
    services: Services<'_>,
    actor: Actor,
    args: SendAgentMessage,
) -> Result<Value> {
    let core = services.core;
    if !services.sends_allowed {
        return Err(Error::Forbidden);
    }
    let (review, target_session) =
        match resolve(core, services.settings, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let text = MessageBody::new(args.text.as_str())?;
    let submission: SubmissionId = parse(args.submission_id.as_str())?;
    let report = args
        .finding
        .map(|finding| {
            feedback_reference(
                finding.receipt_id,
                finding.report_hash,
                &finding.quote,
                finding.quote_ref,
            )
        })
        .transpose()?;
    if let Some(receipt) = core
        .sessions()
        .replay_message(
            actor.clone(),
            MessageReplay {
                review: review.clone(),
                session: session.clone(),
                submission: submission.clone(),
                text: text.clone(),
                report: report.clone(),
            },
        )
        .await?
    {
        return message_output(services, actor, receipt).await;
    }
    let (run, session) = if let Some(session) = session {
        select(services, &actor, review.clone(), Some(session)).await?
    } else {
        let choices = core
            .queue()
            .management_runs(actor.clone(), review.clone(), 0, CHOICE_RUNS)
            .await?
            .value;
        if choices.total > 1 {
            let runs: Vec<_> = choices
                .runs
                .iter()
                .map(|run| run_summary(services, &review, run))
                .collect();
            return Ok(json!({
                "state":"ambiguous", "choices":runs, "total":choices.total,
                "dashboard":dashboard(services, &review, None),
            }));
        }
        let lead = choices.runs.into_iter().next().ok_or(Error::NotFound)?;
        (lead.run_id, lead.lead_session_key)
    };
    let receipt = core
        .sessions()
        .send_to_lead(actor.clone(), run, Some(session), submission, text, report)
        .await?;
    message_output(services, actor, receipt).await
}

/// `read_agent_transcript`: a page, one part's content, or a search of the selected session's
/// transcript.
pub(super) async fn transcript(
    services: Services<'_>,
    actor: Actor,
    args: ReadAgentTranscript,
) -> Result<Value> {
    let core = services.core;
    let (review, target_session) =
        match resolve(core, services.settings, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let (run, session) = select(services, &actor, review, session).await?;
    match args.read {
        TranscriptRead::Page {
            cursor,
            limit,
            direction,
            around_id,
            locator,
        } => {
            let budget = if limit.is_none() {
                PAGE_BUDGET
            } else {
                NAMED_PAGE_BUDGET
            };
            let limit = limit.unwrap_or(DEFAULT_PAGE_ITEMS);
            if !(1..=MAX_PAGE_ITEMS).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            let encoded = core
                .transcripts()
                .page(
                    services.transcripts,
                    actor,
                    (run, session),
                    PageRequest {
                        limit: Some(limit),
                        cursor,
                        around_id: around_id.map(|id| id.as_str().to_owned()),
                        locator,
                        direction,
                    },
                    budget,
                    None,
                )
                .await?;
            let mut value: Value = serde_json::from_slice(&encoded).map_err(|_| Error::Internal)?;
            Ok(value.get_mut("data").ok_or(Error::Internal)?.take())
        }
        TranscriptRead::Content { reference, cursor } => {
            let source = core
                .transcripts()
                .content(
                    services.transcripts,
                    actor,
                    run,
                    session,
                    ContentRequest { reference, cursor },
                    CONTENT_BUDGET,
                )
                .await?;
            serde_json::to_value(source.data).map_err(|_| Error::Internal)
        }
        TranscriptRead::Search {
            query,
            cursor,
            direction,
        } => {
            let target = (run, session);
            search(
                services,
                actor,
                target,
                &query,
                cursor.as_deref(),
                direction,
            )
            .await
        }
    }
}

/// `start_review`: starts the review `args` asks for. The call ends by `until`, when the
/// agent's call is cut off unanswered.
pub(super) async fn start(
    services: Services<'_>,
    actor: Actor,
    args: StartReview,
    until: Instant,
) -> Result<Value> {
    let core = services.core;
    let canonical = serde_json::to_vec(&args).map_err(|_| Error::Internal)?;
    let digest: [u8; 32] = Sha256::digest(canonical).into();
    let submission: SubmissionId = parse(args.submission_id.as_str())?;
    let launch = core.launch();
    if let Some(stored) = launch
        .saved(services.launch, actor.clone(), submission.clone(), digest)
        .await?
    {
        return launch_output(services, stored.value);
    }
    let review = match resolve(core, services.settings, &actor, &args.target).await? {
        ResolvedReview::Review(id, _) => id,
        ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
    };
    let command = LaunchCommand::from_tool(args, review.clone())?;
    let started = launch
        .execute(services.launch, actor.clone(), command)
        .await?;
    // Only a launch this call started on a free slot is waited for here: its wait is for its
    // work, and it ends before the call's cut. One in line, or another call's, is answered at
    // once, so a call that would only wait for its turn holds none of the turns the tool calls
    // share. Either way the launch goes on in the service.
    let entered = match started {
        Started::Saved(stored) => return launch_output(services, stored.value),
        Started::Lined(entered) => entered,
    };
    let stage = Unsaved::of(entered.stage(), entered.since_ms());
    if entered.own() || matches!(entered.stage(), LaunchQueueState::Ended(_)) {
        let (reader, since) = (actor.clone(), entered.since_ms());
        // Waited for until it ends, the cut comes, or it goes back in line to wait out a
        // passing failure, which the agent reads as queued rather than waiting through it.
        let settled = launch.settled(services.launch, actor, entered);
        if let Ok(Some(stored)) = timeout_at(until - ANSWER_MARGIN, settled).await {
            return launch_output(services, stored?.value);
        }
        // Where it is now: back in line, or starting, as one that just saved its attempt and
        // left the line is.
        let now = services.launch.stage(&reader, &review, &submission);
        let unsaved = now.map_or(Unsaved::Starting(since), |now| {
            Unsaved::of(now.stage, now.since_ms)
        });
        return Ok(unsaved_output(services, &review, unsaved));
    }
    Ok(unsaved_output(services, &review, stage))
}

/// The run that `run` or `session` names exactly, checked to be a lead of `review`: `None`
/// when the call names neither.
async fn exact_lead(
    services: Services<'_>,
    actor: &Actor,
    review: &ReviewId,
    mut run: Option<RunId>,
    session: Option<&SessionKey>,
) -> Result<Option<RunId>> {
    if let Some(session) = session {
        let found = services
            .core
            .sessions()
            .run_for_session(actor.clone(), review.clone(), session.clone())
            .await?;
        if run.as_ref().is_some_and(|run| run != &found) {
            return Err(Error::NotFound);
        }
        run = Some(found);
    }
    if let Some(run) = &run {
        let found = services
            .core
            .sessions()
            .resolve_selection(actor.clone(), review.clone(), Some(run.clone()))
            .await?
            .value;
        let lead = found.lead().ok_or(Error::NotFound)?;
        if session.is_some_and(|session| session != lead.session_key()) {
            return Err(Error::NotFound);
        }
    }
    Ok(run)
}

/// The answer for a follow-up command: its receipt and the review's dashboard.
fn followup_output(services: Services<'_>, receipt: MonitorReceipt) -> Result<Value> {
    let url = dashboard(services, &receipt.review, None);
    let projected = project_receipt(receipt)?;
    Ok(json!({"submissionId":projected.submission_id,"followups":projected,"dashboard":url}))
}

/// The answer for a launch with a saved attempt: its session once confirmed, the dashboard and
/// the receipt.
fn launch_output(services: Services<'_>, stored: LaunchReceipt) -> Result<Value> {
    let url = dashboard(services, &stored.review, stored.run.as_ref());
    let receipt = reviewq_core::launch::project_receipt(stored)?;
    let session = if matches!(receipt.state, LaunchState::Confirmed) {
        Some(
            json!({"runId":receipt.run_id, "sessionKey":receipt.session_key,"agentSessionId":receipt.agent_session_id}),
        )
    } else {
        None
    };
    Ok(json!({"session":session,"dashboard":url,"receipt":receipt}))
}

/// The answer for a message: its receipt, the run's dashboard, and, for a Claude Code lead,
/// whether its plugin's presence is live.
async fn message_output(
    services: Services<'_>,
    actor: Actor,
    receipt: Snapshot<DeliveryReceipt>,
) -> Result<Value> {
    let target = receipt.value.target.clone();
    let companion = services
        .core
        .claude_companion_available(actor, target.clone())
        .await?
        .map(|available| json!({"available": available}));
    Ok(json!({
        "receipt":project(receipt)?.data,
        "dashboard":dashboard(services, target.review_id(), Some(target.run_id())),
        "companion":companion,
    }))
}

/// One page of the transcript search for the selected session, through the search the
/// browser's transcript uses. Each match keeps its `entryId`, which a page read takes as
/// `aroundId`, and the text around it.
async fn search(
    services: Services<'_>,
    actor: Actor,
    target: (RunId, SessionKey),
    query: &str,
    cursor: Option<&str>,
    direction: Option<Direction>,
) -> Result<Value> {
    let (run, session) = target;
    let reverse = matches!(direction, Some(Direction::Older));
    let (page, _) = services
        .core
        .transcripts()
        .search(
            services.transcripts,
            actor,
            (run, session),
            query,
            cursor,
            reverse,
        )
        .await?;
    let hits: Vec<Value> = page
        .hits
        .iter()
        .map(|hit| {
            json!({
                "entryId": hit.entry_id,
                "before": hit.before,
                "matched": hit.matched,
                "after": hit.after,
            })
        })
        .collect();
    Ok(json!({
        "runId": page.run_id,
        "sessionKey": page.session_key,
        "generation": page.generation,
        "availability": page.availability,
        "hits": hits,
        "nextCursor": page.next_cursor,
    }))
}

/// The answer for a launch with no saved attempt yet.
fn unsaved_output(services: Services<'_>, review: &ReviewId, unsaved: Unsaved) -> Value {
    json!({
        "session": null,
        "dashboard": dashboard(services, review, None),
        "receipt": null,
        "status": unsaved_status(unsaved),
    })
}
