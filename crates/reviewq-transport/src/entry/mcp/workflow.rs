use std::time::Duration;

use reviewq_agents::tools::managing::alternatives;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::followups::{
    MonitorCommand, MonitorReceipt, MonitorReplay, MonitorRequest, OriginalMonitorRequest,
    project_receipt, selection,
};
use reviewq_core::launch::{Cause, LaunchDoor, LaunchStage};
use reviewq_core::queue::resolve::{self as targets, ResolvedReview, resolve};
use reviewq_core::sessions::identity::HostProvider;
use reviewq_protocol::api::followups::MonitorState;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::ids::{ReviewId, RunId, SessionKey, SubmissionId};
use reviewq_protocol::tools::managing::{
    AnswerAgentQuestion, FollowupAction, SetThreadFollowups, StartReview,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, timeout_at};

use super::operations::{dashboard, run_summary};
use crate::entry::error::refusal_text;
use crate::entry::launch::queue::Unsaved;
use crate::entry::pages::parse;
use crate::entry::{Entry, launch, questions};

/// How long before its cut a `start_review` that waits for its own launch answers anyway, so
/// the answer is written before the call is cut off.
const ANSWER_MARGIN: Duration = Duration::from_secs(5);

/// Starts the review `args` asks for. The call ends by `until`, when the agent's call is cut
/// off unanswered.
pub(super) async fn start(
    entry: &Entry,
    actor: Actor,
    args: StartReview,
    until: Instant,
) -> Result<Value, Error> {
    let canonical = serde_json::to_vec(&args).map_err(|_| Error::Internal)?;
    let digest: [u8; 32] = Sha256::digest(canonical).into();
    let submission: SubmissionId = parse(args.submission_id.as_str())?;
    if let Some(found) = entry
        .store
        .launch_receipt(actor.clone(), None, submission.clone(), Some(digest))
        .await?
    {
        let stored = launch::reconcile(entry, actor, found).await?;
        return launch_output(entry, stored.value);
    }
    let review = match resolve(&entry.core, &entry.source, &actor, &args.target).await? {
        ResolvedReview::Review(id, _) => id,
        ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
    };
    let started = launch::execute(entry, actor.clone(), command(args, review.clone())?).await?;
    // Only a launch this call started on a free slot is waited for here: its wait is for its
    // work, and it ends before the call's cut. One in line, or another call's, is answered at
    // once, so a call that would only wait for its turn holds none of the turns the tool calls
    // share. Either way the launch goes on in the service.
    let entered = match started {
        launch::Started::Saved(stored) => return launch_output(entry, stored.value),
        launch::Started::Lined(entered) => entered,
    };
    let stage = Unsaved::of(entered.stage(), entered.since_ms());
    if entered.own() || matches!(entered.stage(), LaunchStage::Ended(_)) {
        let (reader, since) = (actor.clone(), entered.since_ms());
        // Waited for until it ends, the cut comes, or it goes back in line to wait out a
        // passing failure, which the agent reads as queued rather than waiting through it.
        let settled = launch::settled(entry, actor, entered);
        if let Ok(Some(stored)) = timeout_at(until - ANSWER_MARGIN, settled).await {
            return launch_output(entry, stored?.value);
        }
        // Where it is now: back in line, or starting, as one that just saved its attempt and
        // left the line is.
        let now = entry.launches.stage(&reader, &review, &submission);
        let unsaved = now.map_or(Unsaved::Starting(since), |now| {
            Unsaved::of(now.stage, now.since_ms)
        });
        return Ok(unsaved_output(entry, &review, unsaved));
    }
    Ok(unsaved_output(entry, &review, stage))
}

/// The launch `request` saved in line by `start_review` for `review`, as the tool reads it.
pub(in crate::entry) fn agent_command(
    request: &str,
    review: ReviewId,
) -> Result<launch::LaunchCommand, Error> {
    let args: StartReview = serde_json::from_str(request).map_err(|_| Error::InvalidRequest)?;
    command(args, review)
}

fn command(args: StartReview, review: ReviewId) -> Result<launch::LaunchCommand, Error> {
    let request = serde_json::to_string(&args).map_err(|_| Error::Internal)?;
    Ok(launch::LaunchCommand {
        review,
        provider: launch::provider(args.provider),
        submission: parse(args.submission_id.as_str())?,
        selection: launch::selection(args.invocation, args.context, args.model, args.effort)?,
        expected_revision: None,
        expected_sha: args
            .expected_sha
            .map(|sha| parse(sha.as_str()))
            .transpose()?,
        digest: Sha256::digest(&request).into(),
        door: LaunchDoor::Agent,
        request,
    })
}

/// The answer for a launch with no saved attempt yet.
fn unsaved_output(entry: &Entry, review: &ReviewId, unsaved: Unsaved) -> Value {
    json!({
        "session": null,
        "dashboard": dashboard(entry, review, None),
        "receipt": null,
        "status": unsaved_status(unsaved),
    })
}

/// What an agent reads of a launch with no saved attempt.
pub(super) fn unsaved_status(unsaved: Unsaved) -> String {
    match unsaved {
        Unsaved::Queued(_, cause) => queued_status(cause),
        Unsaved::Starting(_) => LAUNCH_STARTING.to_owned(),
        Unsaved::Refused(error) => format!(
            "Not started, and nothing was saved. {}",
            refusal_text(error)
        ),
        Unsaved::Unknown => LAUNCH_UNKNOWN.to_owned(),
    }
}

/// What an agent reads of a launch in line: what it waits for, as far as ReviewQ knows.
fn queued_status(cause: Option<Cause>) -> String {
    let waits = match cause {
        None => "Queued for a free slot; ReviewQ starts it by itself when one frees.",
        Some(Cause::Host(HostProvider::Codex)) => {
            "Queued: Codex was busy or could not be reached, so ReviewQ waits and tries again by itself."
        }
        Some(Cause::Host(HostProvider::Claude)) => {
            "Queued: Claude Code was busy or could not be reached, so ReviewQ waits and tries again by itself."
        }
        Some(Cause::GitLab) => {
            "Queued: GitLab was busy or could not be reached, so ReviewQ waits and tries again by itself."
        }
        Some(Cause::ReviewQ) => "Queued: ReviewQ was busy, so it waits and tries again by itself.",
    };
    format!("{waits} {LAUNCH_QUEUED}")
}

const LAUNCH_QUEUED: &str = "A launch that has not started within a day of being queued ends. Check it with get_review, launchSubmissionId set to this submissionId.";
const LAUNCH_STARTING: &str =
    "Starting. Check it with get_review, launchSubmissionId set to this submissionId.";
const LAUNCH_UNKNOWN: &str = "ReviewQ has no launch for this submissionId.";

fn launch_output(
    entry: &Entry,
    stored: reviewq_core::launch::LaunchReceipt,
) -> Result<Value, Error> {
    let url = dashboard(entry, &stored.review, stored.run.as_ref());
    let receipt = launch::project_receipt(stored)?;
    let session = if matches!(receipt.state, LaunchState::Confirmed) {
        Some(
            json!({"runId":receipt.run_id, "sessionKey":receipt.session_key,"nativeId":receipt.native_id}),
        )
    } else {
        None
    };
    Ok(json!({"session":session,"dashboard":url,"receipt":receipt}))
}

pub(super) async fn followups(
    entry: &Entry,
    actor: Actor,
    args: SetThreadFollowups,
) -> Result<Value, Error> {
    let submission: SubmissionId = parse(args.submission_id.as_str())?;
    let canonical = serde_json::to_vec(&args).map_err(|_| Error::Internal)?;
    let digest = Sha256::digest(canonical).into();
    if let Some(found) = entry
        .core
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
        return followup_output(entry, found.value);
    }
    let (review, target_session) =
        match resolve(&entry.core, &entry.source, &actor, &args.target).await? {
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
    let explicit = exact_lead(entry, &actor, &review, run, session.as_ref()).await?;
    let (command, transition_run) = match args.action {
        FollowupAction::Configure => {
            let run = match explicit {
                Some(run) => run,
                None => {
                    let choices = entry
                        .core
                        .queue()
                        .management_runs(actor.clone(), review.clone(), 0, 10)
                        .await?
                        .value;
                    if choices.total > 1 {
                        let choices: Vec<_> = choices
                            .runs
                            .iter()
                            .map(|run| run_summary(entry, &review, run))
                            .collect();
                        return Ok(
                            json!({"state":"ambiguous","choices":choices,"dashboard":dashboard(entry,&review,None)}),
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
            let state = match args
                .state
                .unwrap_or(reviewq_protocol::api::followups::EnrollmentState::Enabled)
            {
                reviewq_protocol::api::followups::EnrollmentState::Enabled => MonitorState::Enabled,
                reviewq_protocol::api::followups::EnrollmentState::Paused => MonitorState::Paused,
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
                FollowupAction::ReviewNow if entry.sends_allowed => MonitorCommand::ReviewNow,
                _ => return Err(Error::Forbidden),
            };
            (command, explicit)
        }
    };
    let result = entry
        .core
        .followups()
        .execute(
            entry.source.as_ref(),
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
    followup_output(entry, result.value)
}

fn followup_output(entry: &Entry, receipt: MonitorReceipt) -> Result<Value, Error> {
    let url = dashboard(entry, &receipt.review, None);
    let projected = project_receipt(receipt)?;
    Ok(json!({"submissionId":projected.submission_id,"followups":projected,"dashboard":url}))
}

pub(super) async fn answer(
    entry: &Entry,
    actor: Actor,
    args: AnswerAgentQuestion,
) -> Result<Value, Error> {
    let (review, target_session) =
        match resolve(&entry.core, &entry.source, &actor, &args.target).await? {
            ResolvedReview::Review(id, session) => (id, session),
            ResolvedReview::Alternatives(urls) => return Ok(alternatives(urls)),
        };
    let session = targets::session(
        target_session,
        args.session_key.as_ref().map(|key| key.as_str()),
    )?;
    let (run, session) = if let Some(session) = session {
        let run = entry
            .core
            .queue()
            .run_for_session(actor.clone(), review.clone(), session.clone())
            .await?;
        (run, session)
    } else {
        let choices = entry
            .core
            .queue()
            .management_runs(actor.clone(), review.clone(), 0, 10)
            .await?
            .value;
        if choices.total > 1 {
            let choices: Vec<_> = choices
                .runs
                .iter()
                .map(|run| run_summary(entry, &review, run))
                .collect();
            return Ok(
                json!({"state":"ambiguous","choices":choices,"dashboard":dashboard(entry,&review,None)}),
            );
        }
        let selected = choices.runs.into_iter().next().ok_or(Error::NotFound)?;
        (selected.run_id, selected.lead_session_key)
    };
    let result = questions::respond(
        entry,
        actor,
        run,
        session,
        questions::Submission {
            request: args.request_id.as_str().to_owned(),
            id: parse(args.submission_id.as_str())?,
            answers: args.answers,
            address: None,
        },
    )
    .await?;
    serde_json::to_value(result.data).map_err(|_| Error::Internal)
}

async fn exact_lead(
    entry: &Entry,
    actor: &Actor,
    review: &ReviewId,
    mut run: Option<RunId>,
    session: Option<&SessionKey>,
) -> Result<Option<RunId>, Error> {
    if let Some(session) = session {
        let found = entry
            .core
            .queue()
            .run_for_session(actor.clone(), review.clone(), session.clone())
            .await?;
        if run.as_ref().is_some_and(|run| run != &found) {
            return Err(Error::NotFound);
        }
        run = Some(found);
    }
    if let Some(run) = &run {
        let found = entry
            .core
            .queue()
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
