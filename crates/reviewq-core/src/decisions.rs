//! Your own mark on a merge request: the disposition you save, the checkpoint the review page
//! hands out, and the attention a save marks handled.

use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reviewq_protocol::api::decisions::{self as dto, Disposition};
use reviewq_protocol::api::notifications::NotificationKind;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{
    CheckpointId, GitSha, NotificationId, ReceiptId, ResourceId, ReviewId, RunId, SessionKey,
    SubmissionId,
};
use reviewq_protocol::labelled;
use reviewq_protocol::timestamp::Timestamp;
use reviewq_store::Schema;
use reviewq_utils::text::bounded_line;
use rusqlite::{Connection, Row};

pub(crate) use frontier::{capture_frontier, mark_handled};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::queue::resolve::{ResolvedReview, resolve};
use crate::rows::{parse, stored};
use crate::{Core, Error};
use checkpoints::Checkpoints;

mod checkpoints;
mod frontier;
mod saving;

/// Longest review target a terminal decision names, in bytes.
const MAX_TARGET_BYTES: usize = 2048;

/// The decisions tables: each review's current decision, the receipt of every save, what each
/// save marked handled, and the two views of what is not handled yet.
pub(crate) const SCHEMA: Schema = Schema::new("decisions", &[include_str!("decisions/tables.sql")]);

labelled!(
    /// The save a replay receipt records.
    DecisionOperation {
        Decision => "review_decision",
        Checkpoint => "review_checkpoint",
        Terminal => "terminal_review_decision",
    }
);

/// What decisions does for a caller: saves a disposition or a checkpoint and hands out the
/// checkpoints the review page shows.
pub struct Decisions<'a> {
    pub(crate) core: &'a Core,
}

impl Decisions<'_> {
    /// Saves the reviewer's disposition, from the save route's body.
    pub async fn save(
        &self,
        actor: Actor,
        review: ReviewId,
        request: dto::DecisionRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        self.execute(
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
        actor: Actor,
        review: ReviewId,
        request: dto::CheckpointRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        self.execute(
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

    /// Saves a disposition from the terminal, from the control route's body, for the review its
    /// target names. A repeat of a saved request answers the saved result at once; otherwise the
    /// target is resolved and both expected revisions come from the review's page read. A target
    /// ticket whose lookup has not finished saves nothing yet and answers the cursor the same
    /// request goes on from.
    pub async fn save_terminal(
        &self,
        actor: Actor,
        request: dto::TerminalDecision,
    ) -> Result<Snapshot<dto::TerminalOutcome>, Error> {
        if !bounded_line(&request.target, MAX_TARGET_BYTES) {
            return Err(Error::InvalidRequest);
        }
        let dto::TerminalDecision {
            target,
            submission_id: submission,
            source_sha,
            disposition,
            cursor,
        } = request;
        let replay = TerminalDecision {
            target: target.clone(),
            submission: submission.clone(),
            source_sha: source_sha.clone(),
            disposition,
        };
        if let Some(previous) = saving::terminal_replay(self.core, actor.clone(), replay).await? {
            return Ok(Snapshot {
                value: dto::TerminalOutcome::Saved(project_result(previous.value)?),
                cursor: previous.cursor,
            });
        }
        let review = match resolve(self.core, &actor, &target, cursor).await? {
            ResolvedReview::Review(id, _) => id,
            ResolvedReview::Alternatives(_) => return Err(Error::Conflict),
            ResolvedReview::Unfinished(unfinished) => {
                let outcome = dto::TerminalOutcome::Unfinished(unfinished);
                return self
                    .core
                    .store()
                    .read(move |db| snapshot(db, outcome))
                    .await;
            }
        };
        let page = self
            .core
            .queue()
            .overview(actor.clone(), review.clone(), None, 1)
            .await?;
        self.execute(
            actor,
            DecisionRequest {
                review,
                submission,
                source_sha,
                disposition: Some(disposition),
                checkpoint_id: None,
                terminal_target: Some(target),
                expected_revision: page.value.item.decision.revision,
                expected_settings: page.value.settings_revision,
            },
        )
        .await
        .map(|saved| Snapshot {
            value: dto::TerminalOutcome::Saved(saved.value),
            cursor: saved.cursor,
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

    /// Saves one decision against the live merge request, as the API sends the result.
    async fn execute(
        &self,
        actor: Actor,
        request: DecisionRequest,
    ) -> Result<Snapshot<dto::DecisionResult>, Error> {
        let source = self.core.settings().connections().await?.reader;
        let stored = saving::decide(
            self.core,
            source
                .as_ref()
                .map(|connection| connection.reviews.as_ref()),
            actor,
            request,
        )
        .await?;
        Ok(Snapshot {
            value: project_result(stored.value)?,
            cursor: stored.cursor,
        })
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
struct DecisionRequest {
    review: ReviewId,
    submission: SubmissionId,
    expected_revision: Revision,
    expected_settings: Revision,
    source_sha: GitSha,
    checkpoint_id: Option<String>,
    disposition: Option<Disposition>,
    terminal_target: Option<String>,
}

/// A disposition saved from the terminal for the review its target names.
struct TerminalDecision {
    target: String,
    submission: SubmissionId,
    source_sha: GitSha,
    disposition: Disposition,
}

/// The decision a save left, with the checkpoint it used.
struct DecisionResult {
    review: ReviewId,
    decision: Decision,
    checkpoint_id: Option<String>,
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

/// A save's result as the API sends it.
fn project_result(result: DecisionResult) -> Result<dto::DecisionResult, Error> {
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
