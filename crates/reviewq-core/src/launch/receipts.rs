//! A launch's receipt and what a run shows of how it was launched: the stored reads and their
//! protocol projections.

use reviewq_protocol::api::launch as dto;
use reviewq_protocol::api::launch::LaunchState;
use reviewq_protocol::api::sessions::ObservedInputDto;
use reviewq_protocol::api::settings::Skill;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::{
    AgentSessionId, DeliveryId, GitSha, InputId, ResourceId, ReviewId, RunId, SubmissionId,
    TranscriptGeneration, TranscriptItemId, TurnId,
};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, Row, params};

use super::Invocation;
use super::attempts::{
    LaunchLocator, LaunchReceipt, LocatorKeys, StoredInvocation, StoredSelection,
};
use super::queue::WaitCause;
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::events::{Snapshot, snapshot};
use crate::rows::{parse, parsed, path as stored_path, text};
use crate::sessions::ObservedInput;
use crate::settings;

const RECEIPT: &str = "review_id, submission_id, state, run_id,
     (SELECT r.lead_session_key FROM runs r WHERE r.run_id=launch_attempts.run_id),
     agent_id, created_at_ms, updated_at_ms, id, provider, agent_job_id, agent_turn_id,
     agent_input_id, agent_home, checkout, agent_locator, needs_turn";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LaunchDetails {
    pub source: GitSha,
    pub state: LaunchState,
    pub invocation: Invocation,
    pub context: Option<String>,
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    pub observed_model: Option<String>,
    pub observed_effort: Option<String>,
}

/// Independently recorded request metadata scoped to the exact lead of a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestEvidence {
    pub requested_model: Option<String>,
    pub requested_effort: Option<String>,
    pub skill_name: String,
    pub input: Option<RequestInput>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestInput {
    pub slot: RequestInputSlot,
    pub turn: TurnId,
    pub entry: InputId,
    pub generation: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestInputSlot {
    ReviewRequest,
    SkillArguments,
}

pub(crate) fn request_evidence(
    db: &Connection,
    run: &RunId,
) -> Result<Option<RequestEvidence>, Error> {
    let mut query = db.prepare_cached(
        "SELECT requested_model, requested_effort, skill_name, input_slot,
                agent_turn_id, agent_input_id, source_generation
         FROM run_request_evidence WHERE run_id=?1",
    )?;
    let mut rows = query.query([run.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let input = match row.get::<_, Option<String>>(3)? {
        Some(slot) => Some(RequestInput {
            slot: match slot.as_str() {
                "review_request" => RequestInputSlot::ReviewRequest,
                "skill_arguments" => RequestInputSlot::SkillArguments,
                _ => return Err(Error::Internal),
            },
            turn: parse(text(row, 4)?)?,
            entry: parse(text(row, 5)?)?,
            generation: row.get(6)?,
        }),
        None => None,
    };
    Ok(Some(RequestEvidence {
        requested_model: row.get(0)?,
        requested_effort: row.get(1)?,
        skill_name: row.get(2)?,
        input,
    }))
}

pub(crate) fn run_launch_details(
    db: &Connection,
    run: &RunId,
) -> Result<Option<LaunchDetails>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT source_sha,state,invocation,requested_model,requested_effort,observed_model,observed_effort
         FROM launch_attempts WHERE run_id=?1"
    )?;
    let mut rows = statement.query([run.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let selection: StoredSelection =
        serde_json::from_str(text(row, 2)?).map_err(|_| Error::Internal)?;
    let value = LaunchDetails {
        source: parse(text(row, 0)?)?,
        state: match text(row, 1)? {
            "pending" => LaunchState::Pending,
            "confirmed" => LaunchState::Confirmed,
            "rejected" => LaunchState::Rejected,
            _ => return Err(Error::Internal),
        },
        invocation: match selection.invocation {
            StoredInvocation::Custom { prompt } => Invocation::Custom { prompt },
            StoredInvocation::Skill { path, name, args } => Invocation::Skill {
                skill: settings::Skill {
                    name,
                    path: AbsolutePath::from_canonical(path).map_err(|_| Error::Internal)?,
                },
                args,
            },
        },
        context: selection.context,
        requested_model: row.get(3)?,
        requested_effort: row.get(4)?,
        observed_model: row.get(5)?,
        observed_effort: row.get(6)?,
    };
    Ok(Some(value))
}

pub fn project_receipt(receipt: LaunchReceipt) -> Result<dto::Receipt, Error> {
    Ok(dto::Receipt {
        review_id: receipt.review.clone(),
        submission_id: receipt.submission.clone(),
        state: receipt.state,
        run_id: receipt.run,
        session_key: receipt.session,
        agent_session_id: receipt
            .agent_session_id
            .map(|id| ResourceId::new(id.as_str()).map_err(|_| Error::Internal))
            .transpose()?,
        agent_job_id: receipt
            .job
            .map(|id| ResourceId::new(&id).map_err(|_| Error::Internal))
            .transpose()?,
        observed_input: receipt
            .observed_input
            .map(|input| {
                Ok::<_, Error>(ObservedInputDto {
                    turn_id: input.turn_id.clone(),
                    entry_id: Some(
                        TranscriptItemId::new(input.entry_id.as_str())
                            .map_err(|_| Error::Internal)?,
                    ),
                })
            })
            .transpose()?,
        created_at: Timestamp::from_unix_milliseconds(receipt.created_at_ms)
            .ok_or(Error::Internal)?,
        updated_at: Timestamp::from_unix_milliseconds(receipt.updated_at_ms)
            .ok_or(Error::Internal)?,
        waiting: None,
    })
}

pub fn project_request_evidence(value: RequestEvidence) -> Result<dto::RequestEvidence, Error> {
    let input = value
        .input
        .map(|input| {
            Ok::<_, Error>(dto::RequestInput {
                slot: match input.slot {
                    RequestInputSlot::ReviewRequest => dto::RequestInputSlot::ReviewRequest,
                    RequestInputSlot::SkillArguments => dto::RequestInputSlot::SkillArguments,
                },
                turn_id: input.turn.clone(),
                entry_id: TranscriptItemId::new(input.entry.as_str())
                    .map_err(|_| Error::Internal)?,
                generation: TranscriptGeneration::new(&input.generation)
                    .map_err(|_| Error::Internal)?,
            })
        })
        .transpose()?;
    Ok(dto::RequestEvidence {
        requested_model: value.requested_model,
        requested_effort: value.requested_effort,
        skill_name: value.skill_name,
        input,
    })
}

pub fn project_run_launch(value: LaunchDetails) -> Result<dto::RunLaunchDetails, Error> {
    Ok(dto::RunLaunchDetails {
        source_sha: value.source.clone(),
        state: value.state,
        invocation: project_invocation(value.invocation)?,
        context: value.context,
        requested_model: value.requested_model,
        requested_effort: value.requested_effort,
        observed_model: value.observed_model,
        observed_effort: value.observed_effort,
    })
}

pub(super) fn previous(
    db: &Connection,
    actor: &Actor,
    review: Option<&ReviewId>,
    submission: &SubmissionId,
    digest: Option<[u8; 32]>,
) -> Result<Option<Snapshot<LaunchReceipt>>, Error> {
    if let Some(review) = review {
        authorize(db, actor, review)?;
    }
    let query = format!(
        "SELECT {RECEIPT}, request_digest FROM launch_attempts WHERE actor=?1 AND submission_id=?2"
    );
    let mut query = db.prepare_cached(&query)?;
    let mut rows = query.query(params![actor.key().as_slice(), submission.as_str()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let value = receipt(row)?;
    let saved: Vec<u8> = row.get("request_digest")?;
    authorize(db, actor, &value.review)?;
    if review.is_some_and(|review| review != &value.review)
        || digest.is_some_and(|digest| saved != digest)
    {
        return Err(if digest.is_some() {
            Error::Conflict
        } else {
            Error::NotFound
        });
    }
    Ok(Some(snapshot(db, value)?))
}

pub(super) fn authorize(db: &Connection, actor: &Actor, review: &ReviewId) -> Result<(), Error> {
    if matches!(actor.scope(), ActorScope::AgentSession(_)) {
        return Err(Error::Forbidden);
    }
    let identity = crate::queue::identity(db, review)?;
    crate::queue::allowed(db, crate::sessions::scope(db, actor)?, review, &identity)
}

pub(super) fn receipt_by_id(db: &Connection, id: &DeliveryId) -> Result<LaunchReceipt, Error> {
    let query = format!("SELECT {RECEIPT} FROM launch_attempts WHERE id=?1");
    let mut query = db.prepare_cached(&query)?;
    let mut rows = query.query([id.as_str()])?;
    receipt(rows.next()?.ok_or(Error::NotFound)?)
}

/// How the dashboard reads a launch that ended unsaved. A review gone from the queue or its
/// project reads as stale, which a card shows as final, rather than as a launch with no
/// record, which it would offer to check again.
pub(super) fn unsaved_refusal(error: Error) -> Error {
    match error {
        Error::NotFound => Error::StaleRevision,
        error => error,
    }
}

/// The receipt of a launch in line and not saved yet: nothing about it is known but when it
/// entered the line, and what it waits out when a passing failure holds it.
pub(super) fn queued(
    review: &ReviewId,
    submission: &SubmissionId,
    since_ms: i64,
    cause: Option<WaitCause>,
) -> Result<dto::Receipt, Error> {
    let since = || Timestamp::from_unix_milliseconds(since_ms).ok_or(Error::Internal);
    Ok(dto::Receipt {
        review_id: review.clone(),
        submission_id: submission.clone(),
        state: dto::LaunchState::Queued,
        run_id: None,
        session_key: None,
        agent_session_id: None,
        agent_job_id: None,
        observed_input: None,
        created_at: since()?,
        updated_at: since()?,
        waiting: cause.map(waiting),
    })
}

pub(super) fn project_invocation(value: Invocation) -> Result<dto::Invocation, Error> {
    Ok(match value {
        Invocation::Custom { prompt } => dto::Invocation::Custom { prompt },
        Invocation::Skill { skill, args } => dto::Invocation::Skill {
            name: skill.name,
            path: Some(path(&skill.path)?),
            args,
        },
    })
}

pub(super) fn skill(value: settings::Skill) -> Result<Skill, Error> {
    Ok(Skill {
        name: value.name,
        path: path(&value.path)?,
    })
}

pub(super) fn path(value: &AbsolutePath) -> Result<String, Error> {
    value
        .as_path()
        .to_str()
        .map(str::to_owned)
        .ok_or(Error::Internal)
}

fn receipt(row: &Row<'_>) -> Result<LaunchReceipt, Error> {
    let optional = |column| row.get::<_, Option<String>>(column);
    let provider: ProviderId = parsed(row, 9)?;
    let agent_session_id: Option<AgentSessionId> =
        optional(5)?.map(|value| parse(&value)).transpose()?;
    let job = optional(10)?;
    // Only an attempt its job confirms carries a locator, and only its check reads the home
    // folder and the checkout.
    let (locator, agent_home, checkout) = if row.get("needs_turn")? {
        (None, None, None)
    } else {
        let locator = row
            .get::<_, Option<String>>("agent_locator")?
            .map(LaunchLocator);
        let stored: Option<LocatorKeys> = locator
            .as_ref()
            .map(|locator| serde_json::from_str(&locator.0))
            .transpose()
            .map_err(|_| Error::Internal)?;
        let home = match stored {
            Some(stored) => Some((stored.agent_home, stored.job)),
            None => row
                .get::<_, Option<Vec<u8>>>("agent_home")?
                .map(|home| (home, None)),
        };
        match home {
            Some((home, acknowledged)) => (
                locator,
                Some((stored_path(home)?, acknowledged)),
                Some(stored_path(row.get("checkout")?)?),
            ),
            None => (locator, None, None),
        }
    };
    let (agent_home, acknowledged) = agent_home.unzip();
    Ok(LaunchReceipt {
        id: parse(text(row, 8)?)?,
        review: parse(text(row, 0)?)?,
        submission: parse(text(row, 1)?)?,
        state: match text(row, 2)? {
            "pending" => LaunchState::Pending,
            "confirmed" => LaunchState::Confirmed,
            "rejected" => LaunchState::Rejected,
            _ => return Err(Error::Internal),
        },
        run: optional(3)?.map(|value| parse(&value)).transpose()?,
        session: optional(4)?.map(|value| parse(&value)).transpose()?,
        agent_session_id,
        provider,
        job: job.or(acknowledged.flatten()),
        locator,
        agent_home,
        checkout,
        observed_input: match (optional(11)?, optional(12)?) {
            (Some(turn), Some(entry)) => Some(ObservedInput {
                turn_id: parse(&turn)?,
                entry_id: parse(&entry)?,
            }),
            // A turn without an entry is a launch its success reply proved, on an agent whose
            // record names no input: no input was observed.
            (_, None) => None,
            (None, Some(_)) => return Err(Error::Internal),
        },
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    })
}

/// What a launch in line waits out, as the receipt names it.
fn waiting(cause: WaitCause) -> dto::Waiting {
    match cause {
        WaitCause::Provider(provider) => dto::Waiting::Provider { provider },
        WaitCause::ReviewQ => dto::Waiting::Reviewq,
    }
}
