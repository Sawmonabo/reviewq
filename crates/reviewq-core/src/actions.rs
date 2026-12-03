//! The comments and approvals an agent posts on a merge request: the declared action, its exact
//! targets, and the evidence read back from the merge request.

use reviewq_protocol::api::actions::{
    ActionState, Approval, Evidence, Intent, PublicationAction, Target as TargetReply,
};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{
    ActionId, GitSha, InputId, ReportHash, ResourceId, RunId, SubmissionId, TranscriptItemId,
    TurnId,
};
use reviewq_protocol::timestamp::Timestamp;
use reviewq_store::Schema;
use rusqlite::{Connection, OptionalExtension, params};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::rows::{parse, parsed_optional, text};
use crate::sessions::authorize_run;
use crate::{Core, Error};

pub(crate) use checks::{emit, verified_lead};
pub use declaration::CommentTarget;
pub use evidence::{ActionWork, PublicationEvidence, TargetObservation};
pub(crate) use evidence::{confirms_prior_target, proves_target_absence};
pub(crate) use retry::apply_retry_delivery;

mod checks;
mod declaration;
mod evidence;
mod retry;

/// The actions tables: each declared action, the run's current one, and its targets.
pub(crate) const SCHEMA: Schema = Schema::new("actions", &[include_str!("actions/tables.sql")]);
/// The route under `/api/v1` a lead's declaration of a publication action is posted to.
pub const DECLARE: &str = "/tools/action/declare";
/// The route under `/api/v1` that reads back the action a tool call declared.
pub const RECONCILE: &str = "/tools/action/reconcile";

/// What actions does for a caller: reads the run's current action and checks it against the
/// merge request.
pub struct Actions<'a> {
    pub(crate) core: &'a Core,
}

impl Actions<'_> {
    /// The run's current action, for an actor who may see the run.
    pub async fn current(
        &self,
        actor: Actor,
        run: RunId,
    ) -> Result<Snapshot<Option<PublicationAction>>, Error> {
        self.core
            .store()
            .read(move |db| {
                authorize_run(db, &actor, &run)?;
                let action = current(db, &run)?.map(project).transpose()?;
                snapshot(db, action)
            })
            .await
    }
}

impl Core {
    pub fn actions(&self) -> Actions<'_> {
        Actions { core: self }
    }
}

/// One stored action with its targets in order.
pub struct Action {
    pub id: ActionId,
    pub run: RunId,
    pub request_entry: Option<InputId>,
    pub turn: Option<TurnId>,
    pub call_id: Option<String>,
    pub reviewed_sha: Option<GitSha>,
    pub revision: Revision,
    pub intent: Intent,
    pub state: ActionState,
    pub targets: Vec<Target>,
    pub approval: Approval,
    pub approval_observed_at_ms: Option<i64>,
    pub checked_at_ms: Option<i64>,
    pub attempts: u8,
    pub pending_submission: Option<SubmissionId>,
    pub last_executed_submission: Option<SubmissionId>,
    pub last_executed_turn: Option<TurnId>,
    pub next_check_at_ms: Option<i64>,
    pub reason: Option<String>,
}

/// One comment the action declared: its body's hash and the thread it belongs in.
pub struct Target {
    pub body_sha256: ReportHash,
    pub discussion_id: Option<String>,
    pub evidence: Evidence,
    pub note_id: Option<String>,
    pub observed_at_ms: Option<i64>,
}

/// The action as the API sends it.
pub(crate) fn project(value: Action) -> Result<PublicationAction, Error> {
    let time = |value| Timestamp::from_unix_milliseconds(value).ok_or(Error::Internal);
    let targets = value
        .targets
        .into_iter()
        .map(|target| {
            Ok::<_, Error>(TargetReply {
                body_sha256: target.body_sha256.clone(),
                discussion_id: target.discussion_id.map(resource).transpose()?,
                evidence: target.evidence,
                note_id: target.note_id.map(resource).transpose()?,
                observed_at: target.observed_at_ms.map(time).transpose()?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(PublicationAction {
        action_id: resource(value.id.as_str())?,
        run_id: value.run.clone(),
        request_entry_id: value
            .request_entry
            .map(|id| TranscriptItemId::new(id.as_str()).map_err(|_| Error::Internal))
            .transpose()?,
        turn_id: value.turn,
        call_id: value.call_id.map(resource).transpose()?,
        reviewed_sha: value.reviewed_sha,
        revision: value.revision,
        intent: value.intent,
        state: value.state,
        targets,
        approval: value.approval,
        approval_observed_at: value.approval_observed_at_ms.map(time).transpose()?,
        checked_at: value.checked_at_ms.map(time).transpose()?,
        attempts: value.attempts,
        pending_submission_id: value.pending_submission,
        last_executed_submission_id: value.last_executed_submission,
        last_executed_turn_id: value.last_executed_turn,
        next_check_at: value.next_check_at_ms.map(time).transpose()?,
        reason: value.reason,
    })
}

/// The run's current action, if it has one.
pub(crate) fn current(db: &Connection, run: &RunId) -> Result<Option<Action>, Error> {
    let id = db
        .query_row(
            "SELECT action_id FROM action_heads WHERE run_id=?1",
            [run.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let Some(id) = id else { return Ok(None) };
    by_id(db, run, &id)
}

/// One action of the run, with its targets.
pub(crate) fn by_id(db: &Connection, run: &RunId, action: &str) -> Result<Option<Action>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT a.action_id, a.request_entry_id, a.native_turn_id, a.native_call_id, a.reviewed_sha,
            a.revision, a.intent, a.state, a.approval_state, a.approval_observed_at_ms,
            a.attempts, a.pending_submission_id, a.last_executed_submission_id, a.last_executed_turn_id,
            a.due_at_ms, a.reason, a.checked_at_ms
         FROM actions a WHERE a.run_id=?1 AND a.action_id=?2",
    )?;
    let mut rows = statement.query(params![run.as_str(), action])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let id = parse(text(row, 0)?)?;
    let action = Action {
        targets: targets(db, &id)?,
        id,
        run: run.clone(),
        request_entry: parsed_optional(row, 1)?,
        turn: parsed_optional(row, 2)?,
        call_id: row.get(3)?,
        reviewed_sha: parsed_optional(row, 4)?,
        revision: Revision::try_from(row.get::<_, i64>(5)?).map_err(|_| Error::Internal)?,
        intent: parse(text(row, 6)?)?,
        state: parse(text(row, 7)?)?,
        approval: parse(text(row, 8)?)?,
        approval_observed_at_ms: row.get(9)?,
        attempts: row.get(10)?,
        pending_submission: parsed_optional(row, 11)?,
        last_executed_submission: parsed_optional(row, 12)?,
        last_executed_turn: parsed_optional(row, 13)?,
        next_check_at_ms: row.get(14)?,
        reason: row.get(15)?,
        checked_at_ms: row.get(16)?,
    };
    Ok(Some(action))
}

fn targets(db: &Connection, action: &ActionId) -> Result<Vec<Target>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT body_sha256, discussion_id, evidence_state, note_id, observed_at_ms
         FROM action_targets WHERE action_id=?1 ORDER BY ordinal",
    )?;
    let mut rows = statement.query(params![action.as_str()])?;
    let mut targets = Vec::new();
    while let Some(row) = rows.next()? {
        targets.push(Target {
            body_sha256: parse(text(row, 0)?)?,
            discussion_id: row.get(1)?,
            evidence: parse(text(row, 2)?)?,
            note_id: row.get(3)?,
            observed_at_ms: row.get(4)?,
        });
    }
    Ok(targets)
}

fn resource(value: impl AsRef<str>) -> Result<ResourceId, Error> {
    ResourceId::new(value.as_ref()).map_err(|_| Error::Internal)
}
