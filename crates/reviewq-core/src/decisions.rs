//! Your own mark on a merge request: the disposition you save, the checkpoint the review page
//! hands out, and the attention a save marks handled.

use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::BoxFuture;
use reviewq_protocol::api::decisions::{self as dto, Disposition};
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{
    CheckpointId, GitSha, NotificationId, ReceiptId, ResourceId, ReviewId, RunId, SessionKey,
    SubmissionId,
};
use reviewq_protocol::labelled;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_store::Schema;
use rusqlite::{Connection, Row};

pub(crate) use frontier::{capture_frontier, mark_handled};

use crate::actor::Actor;
use crate::events::Snapshot;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::providers::git_hosting::reviews::ReviewSource;
use crate::rows::{parse, stored};
use crate::settings::RuntimeSources;
use crate::{Core, Error};
use checkpoints::Checkpoints;

mod checkpoints;
mod frontier;

labelled!(
    /// The save a replay receipt records.
    DecisionOperation {
        Decision => "review_decision",
        Checkpoint => "review_checkpoint",
        Terminal => "terminal_review_decision",
    }
);

/// The decisions tables: each review's current decision, the receipt of every save, what each
/// save marked handled, and the two views of what is not handled yet.
pub(crate) const SCHEMA: Schema = Schema::new("decisions", &[include_str!("decisions/tables.sql")]);

/// What decisions does for a caller: saves a disposition or a checkpoint and hands out the
/// checkpoints the review page shows.
pub struct Decisions<'a> {
    pub(crate) core: &'a Core,
}

impl Decisions<'_> {
    /// Saves the reviewer's disposition, from the save route's body.
    pub async fn save(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: ReviewId,
        request: dto::DecisionRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        self.execute(
            sources,
            actor,
            DecisionRequest {
                review,
                submission: request.submission_id,
                expected_revision: request.expected_revision,
                expected_settings: request.expected_settings_revision,
                source_sha: request.source_sha,
                checkpoint_id: request.checkpoint_id.map(|id| id.as_str().to_owned()),
                disposition: Some(request.disposition),
                terminal_target: None,
            },
        )
        .await
    }

    /// Marks handled what the page showed under a checkpoint, from the checkpoint route's body.
    pub async fn save_checkpoint(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        review: ReviewId,
        request: dto::CheckpointRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        self.execute(
            sources,
            actor,
            DecisionRequest {
                review,
                submission: request.submission_id,
                expected_revision: request.expected_revision,
                expected_settings: request.expected_settings_revision,
                source_sha: request.source_sha,
                checkpoint_id: Some(request.checkpoint_id.as_str().to_owned()),
                disposition: None,
                terminal_target: None,
            },
        )
        .await
    }

    /// Saves one decision against the live merge request, as the API sends the result.
    pub async fn execute(
        &self,
        sources: &RuntimeSources,
        actor: Actor,
        request: DecisionRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        let source = sources.current().await?.reader;
        let stored = execute_decision(
            self.core,
            source
                .as_ref()
                .map(|connection| connection.reviews.as_ref()),
            &self.core.0.decisions.checkpoints,
            actor,
            request,
        )
        .await?;
        Ok(Snapshot {
            value: project_result(stored.value)?,
            cursor: stored.cursor,
        })
    }

    /// Keeps what the review page showed for a later checkpoint save by the same actor on the
    /// same review and settings revision, and returns the new checkpoint's ID.
    pub fn remember_checkpoint(
        &self,
        actor: Actor,
        review: ReviewId,
        settings: Revision,
        frontier: Frontier,
    ) -> Result<CheckpointId, Error> {
        let mut token = [0_u8; 32];
        getrandom::fill(&mut token).map_err(|_| Error::Internal)?;
        let id = URL_SAFE_NO_PAD.encode(token);
        self.core
            .0
            .decisions
            .checkpoints
            .lock()
            .map_err(|_| Error::Internal)?
            .remember(id.clone(), actor, review, settings, frontier)?;
        CheckpointId::new(&id).map_err(|_| Error::Internal)
    }
}

impl Core {
    pub fn decisions(&self) -> Decisions<'_> {
        Decisions { core: self }
    }
}

/// The memory decisions keeps between calls: the checkpoints handed out.
#[derive(Default)]
pub(crate) struct State {
    checkpoints: Mutex<Checkpoints>,
}

/// A review's current decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Decision {
    pub revision: Revision,
    pub disposition: Option<Disposition>,
    pub reviewed_sha: Option<GitSha>,
    pub reviewed_at_ms: Option<i64>,
}

/// A run's report version whose attention is not handled yet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportFrontier {
    pub run: RunId,
    pub receipt: ReceiptId,
    pub attention: ReceiptId,
}

/// A follow-up result not handled yet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FollowupFrontier {
    pub ordinal: i64,
    pub run: RunId,
    pub batch_id: String,
    pub receipt: Option<ReceiptId>,
    pub completed_at_ms: i64,
}

/// A notification the page showed as waiting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedAttention {
    pub ordinal: i64,
    pub id: NotificationId,
    pub kind: NotificationKind,
    pub label: String,
}

/// A notification of a run's lead session the page showed as waiting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionFrontier {
    pub run: RunId,
    pub session: SessionKey,
    pub event: ObservedAttention,
}

/// For each source of attention on a review, the items the page showed as waiting.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Frontier {
    pub source: Vec<ObservedAttention>,
    pub reports: Vec<ReportFrontier>,
    pub sessions: Vec<SessionFrontier>,
    pub followups: Vec<FollowupFrontier>,
}

/// One save: a disposition, a checkpoint, or both, against the revisions the page read.
#[derive(Clone)]
pub struct DecisionRequest {
    pub review: ReviewId,
    pub submission: SubmissionId,
    pub expected_revision: Revision,
    pub expected_settings: Revision,
    pub source_sha: GitSha,
    pub checkpoint_id: Option<String>,
    pub disposition: Option<Disposition>,
    pub terminal_target: Option<String>,
}

/// A disposition saved from the terminal for the review its target names.
pub struct TerminalDecision {
    pub target: String,
    pub submission: SubmissionId,
    pub source_sha: GitSha,
    pub disposition: Disposition,
}

/// The decision a save left, with the checkpoint it used.
pub struct DecisionResult {
    pub review: ReviewId,
    pub decision: Decision,
    pub checkpoint_id: Option<String>,
}

pub trait DecisionStore: Send + Sync {
    fn terminal_decision_replay(
        &self,
        actor: Actor,
        input: TerminalDecision,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DecisionResult>>, Error>>;

    fn read_decision_replay(
        &self,
        actor: Actor,
        input: DecisionRequest,
    ) -> BoxFuture<'_, Result<Option<Snapshot<DecisionResult>>, Error>>;
    fn decision_source(
        &self,
        actor: Actor,
        review: ReviewId,
    ) -> BoxFuture<'_, Result<ReviewSource, Error>>;
    fn commit_decision(
        &self,
        actor: Actor,
        input: DecisionRequest,
        prior: ReviewSource,
        observed: ReviewSource,
        checkpoint: Option<Frontier>,
    ) -> BoxFuture<'_, Result<Snapshot<DecisionResult>, Error>>;
}

/// A save's result as the API sends it.
pub fn project_result(result: DecisionResult) -> Result<dto::DecisionResult, Error> {
    Ok(dto::DecisionResult {
        review_id: result.review,
        decision_revision: result.decision.revision,
        decision: project(&result.decision)?,
        checkpoint_id: result
            .checkpoint_id
            .map(|value| CheckpointId::new(&value).map_err(|_| Error::Internal))
            .transpose()?,
    })
}

/// A decision as the API sends it.
pub fn project(value: &Decision) -> Result<dto::DecisionView, Error> {
    Ok(dto::DecisionView {
        disposition: value.disposition,
        reviewed_sha: value.reviewed_sha.clone(),
        reviewed_at: value
            .reviewed_at_ms
            .map(|time| Timestamp::from_unix_milliseconds(time).ok_or(Error::Internal))
            .transpose()?,
    })
}

/// What the review page shows as waiting, as the API sends it.
pub fn project_attention(frontier: &Frontier) -> Result<dto::Attention, Error> {
    let resource = |value: &str| ResourceId::new(value).map_err(|_| Error::Internal);
    let occurrence = |event: &ObservedAttention| -> Result<dto::ObservedAttention, Error> {
        Ok(dto::ObservedAttention {
            event_id: resource(event.id.as_str())?,
            kind: event.kind.to_string(),
            label: event.label.clone(),
        })
    };
    let source = frontier
        .source
        .iter()
        .map(occurrence)
        .collect::<Result<_, _>>()?;
    let reports = frontier
        .reports
        .iter()
        .map(|report| {
            Ok::<_, Error>(dto::ReportAttention {
                run_id: report.run.clone(),
                receipt_id: resource(report.receipt.as_str())?,
                attention_receipt_id: resource(report.attention.as_str())?,
            })
        })
        .collect::<Result<_, _>>()?;
    let sessions = frontier
        .sessions
        .iter()
        .map(|session| {
            Ok::<_, Error>(dto::SessionAttention {
                run_id: session.run.clone(),
                session_key: session.session.clone(),
                event: occurrence(&session.event)?,
            })
        })
        .collect::<Result<_, _>>()?;
    let followups = frontier
        .followups
        .iter()
        .map(|followup| {
            Ok::<_, Error>(dto::FollowupAttention {
                run_id: followup.run.clone(),
                batch_id: resource(&followup.batch_id)?,
                receipt_id: followup
                    .receipt
                    .as_ref()
                    .map(|id| resource(id.as_str()))
                    .transpose()?,
                completed_at: Timestamp::from_unix_milliseconds(followup.completed_at_ms)
                    .ok_or(Error::Internal)?,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(dto::Attention {
        source,
        reports,
        sessions,
        followups,
    })
}

/// The review's current decision; revision 0 and nothing else when none is saved.
pub(crate) fn current(db: &Connection, review: &ReviewId) -> Result<Decision, Error> {
    let mut statement = db.prepare_cached(
        "SELECT revision, disposition, reviewed_sha, reviewed_at_ms FROM review_decisions WHERE review_id=?1",
    )?;
    let mut rows = statement.query([review.as_str()])?;
    match rows.next()? {
        Some(row) => decode(row, 0),
        None => Ok(Decision {
            revision: stored(0_i64)?,
            disposition: None,
            reviewed_sha: None,
            reviewed_at_ms: None,
        }),
    }
}

/// A decision from the four columns that start at `column`: revision, disposition, reviewed
/// SHA and time.
pub(crate) fn decode(row: &Row<'_>, column: usize) -> Result<Decision, Error> {
    Ok(Decision {
        revision: stored(row.get::<_, i64>(column)?)?,
        disposition: row
            .get::<_, Option<String>>(column + 1)?
            .as_deref()
            .map(parse)
            .transpose()?,
        reviewed_sha: row
            .get::<_, Option<String>>(column + 2)?
            .as_deref()
            .map(parse)
            .transpose()?,
        reviewed_at_ms: row.get(column + 3)?,
    })
}

async fn execute_decision(
    store: &(impl DecisionStore + ?Sized),
    source: Option<&dyn ReviewListing>,
    checkpoints: &Mutex<Checkpoints>,
    actor: Actor,
    input: DecisionRequest,
) -> Result<Snapshot<DecisionResult>, Error> {
    if input.disposition.is_none() && input.checkpoint_id.is_none() {
        return Err(Error::InvalidRequest);
    }
    if let Some(previous) = store
        .read_decision_replay(actor.clone(), input.clone())
        .await?
    {
        return Ok(previous);
    }
    let checkpoint = input
        .checkpoint_id
        .as_deref()
        .map(|id| {
            checkpoints
                .lock()
                .map_err(|_| Error::Internal)?
                .resolve(id, &actor, &input)
        })
        .transpose()?;
    let prior = store
        .decision_source(actor.clone(), input.review.clone())
        .await?;
    let current = source
        .ok_or(Error::Unavailable)?
        .review(prior.identity.clone())
        .await?;
    if current.identity != prior.identity || current.head_sha != input.source_sha {
        return Err(Error::StaleRevision);
    }
    if current.state != MergeRequestState::Open {
        return Err(Error::Conflict);
    }
    store
        .commit_decision(actor, input, prior, current, checkpoint)
        .await
}
