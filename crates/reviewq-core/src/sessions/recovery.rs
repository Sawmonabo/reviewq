//! Recovery of a lead whose turn failed: episodes, the user's preferences, the failures an
//! agent observes, and cancelling or completing an episode.

use futures_util::future::BoxFuture;
use reviewq_protocol::api::sessions::recovery::{
    CancelRecoveryResponse, Episode as WireEpisode, RecoveryPreferences,
    RecoveryPreferencesResponse, RecoveryStateResponse,
};
use reviewq_protocol::api::sessions::{Kind as WireKind, RecoveryState as WireState};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{GitSha, ReportHash, ResourceId, RunId, SessionKey, TurnId};
use reviewq_protocol::labelled;
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;

use crate::Error;
use crate::actor::Actor;
use crate::events::Snapshot;
use crate::sessions::Sessions;
use crate::sessions::identity::LeadTarget;
use crate::sessions::readiness::ReadyWorkflow;

use crate::Core;
use crate::events::snapshot;
use crate::queue;
use crate::rows::parse;
use crate::sessions::identity::HostProvider;
use crate::sessions::interrupt::{self, InterruptClaim, InterruptState};
use crate::sessions::linking::allow_target;
use crate::settings;
use crate::transcripts::TranscriptSession;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::tools::Tool;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

pub use resume::run_due_recoveries;
pub(in crate::sessions) use resume::{
    advance, current, read_authorization, refresh_allowance, requirements,
};

mod resume;

const IN_SCOPE:&str="
   e.settings_revision=(SELECT revision FROM settings_revision WHERE singleton=1)
   AND r.state='open' AND r.head_sha=e.head_sha
   AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)
   AND NOT EXISTS(SELECT 1 FROM runs newer JOIN runs original ON original.run_id=e.run_id
      WHERE newer.review_id=e.review_id AND (newer.started_at_ms,newer.run_id)>(original.started_at_ms,original.run_id))";

labelled!(RecoveryKind { UsageLimit=>"usage_limit",ModelCapacity=>"model_capacity",Access=>"access" });
labelled!(RecoveryState {
    Disabled=>"disabled", Waiting=>"waiting", Queued=>"queued", Started=>"started",
    Uncertain=>"uncertain", Cancelled=>"cancelled", Complete=>"complete",
});

pub struct Preferences {
    pub revision: Revision,
    pub automatic: bool,
}
#[derive(Clone)]
pub struct Episode {
    pub id: String,
    pub revision: Revision,
    pub turn: TurnId,
    pub kind: RecoveryKind,
    pub state: RecoveryState,
    pub reason: Option<String>,
    pub due_at_ms: Option<i64>,
}
#[derive(Clone)]
pub struct Candidate {
    pub episode: Episode,
    pub lead: LeadTarget,
    pub identity: crate::providers::git_hosting::MrIdentity,
    pub head: GitSha,
    pub settings: Revision,
    pub account: Option<ReportHash>,
    pub model_provider: Option<String>,
    pub prior_capacity: Option<ReportHash>,
}
pub struct NativeFailure {
    pub turn: TurnId,
    pub kind: RecoveryKind,
    pub account: Option<ReportHash>,
    pub model_provider: Option<String>,
    pub at_ms: Option<i64>,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryAuthorization {
    pub episode: String,
    pub failed_turn: TurnId,
    pub root_turn: TurnId,
    pub kind: RecoveryKind,
    pub account: ReportHash,
    pub capacity: ReportHash,
    pub model_provider: String,
}
pub struct PreparedRecovery {
    pub candidate: Candidate,
    pub authorization: RecoveryAuthorization,
    pub ready: ReadyWorkflow,
    pub reviewer: u64,
}

pub enum ManagedInterruptTarget {
    Codex(LeadTarget),
    Claude(TurnId),
}

pub trait RecoveryStore: Send + Sync {
    fn due_recovery(&self) -> BoxFuture<'_, Result<Vec<Candidate>, Error>>;
    fn defer_recovery(
        &self,
        candidate: Candidate,
        reason: &'static str,
        cancel: bool,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn reserve_recovery(&self, input: PreparedRecovery) -> BoxFuture<'_, Result<(), Error>>;
    fn interrupt_target(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<Option<ManagedInterruptTarget>>, Error>>;
    fn claim_interrupt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        turn: TurnId,
    ) -> BoxFuture<'_, Result<InterruptClaim, Error>>;
    fn check_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<(), Error>>;
    fn finish_interrupt(
        &self,
        claim: InterruptClaim,
        state: InterruptState,
    ) -> BoxFuture<'_, Result<Snapshot<InterruptState>, Error>>;
}

impl RecoveryStore for Core {
    fn due_recovery(&self) -> BoxFuture<'_, Result<Vec<Candidate>, Error>> {
        Box::pin(async move {
            self.store()
                .write(|tx| {
                    retire_obsolete(tx)?;
                    due(tx)
                })
                .await
        })
    }

    fn defer_recovery(
        &self,
        candidate: Candidate,
        reason: &'static str,
        cancelled: bool,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                let changed=tx.execute(
                    "UPDATE recovery_episodes SET state=CASE WHEN ?3 THEN 'cancelled' ELSE state END,
                        reason=?4,due_at_ms=CASE WHEN ?3 THEN NULL ELSE ?5 END,
                        revision=revision+(reason IS NOT ?4 OR ?3)
                     WHERE episode_id=?1 AND revision=?2 AND state='waiting'",
                     params![candidate.episode.id,candidate.episode.revision.as_sqlite_integer(),
                        cancelled,reason,unix_millis().ok_or(Error::Internal)?.saturating_add(30_000)],
                )?;
                if changed != 0 {
                    if cancelled || candidate.episode.reason.as_deref() != Some(reason) {
                        emit(tx, &candidate.lead)?;
                    } else {
                        crate::events::record(tx, &[ResourceKey::Session(Some(candidate.lead.session_key().clone()))])?;
                    }
                }
                Ok(())
            }).await
        })
    }

    fn reserve_recovery(&self, input: PreparedRecovery) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| resume::reserve(tx, input))
                .await
        })
    }

    fn interrupt_target(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> BoxFuture<'_, Result<Snapshot<Option<ManagedInterruptTarget>>, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .read(move |db| snapshot(db, interrupt::target(db, &actor, &run, &session)?))
                .await
        })
    }

    fn claim_interrupt(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        turn: TurnId,
    ) -> BoxFuture<'_, Result<InterruptClaim, Error>> {
        Box::pin(async move {
            actor.require_operator()?;
            self.store()
                .write(move |tx| interrupt::claim(tx, actor, run, session, turn))
                .await
        })
    }

    fn check_interrupt(&self, claim: InterruptClaim) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| interrupt::check(db, &claim))
                .await
        })
    }

    fn finish_interrupt(
        &self,
        claim: InterruptClaim,
        state: InterruptState,
    ) -> BoxFuture<'_, Result<Snapshot<InterruptState>, Error>> {
        Box::pin(async move {
            self.store().write(move |tx| {
                if state==InterruptState::Reserved || !claim.acquired && state!=InterruptState::Interrupted {
                    return Err(Error::Conflict);
                }
                let changed = tx.execute(
                    "UPDATE interrupts SET state=?4 WHERE run_id=?1
                     AND lead_session_key=?2 AND agent_turn_id=?3 AND state IN ('reserved','uncertain')
                     AND agent_job_id IS ?5",
                    params![
                        claim.target.run_id().as_str(),
                        claim.target.session_key().as_str(),
                        claim.turn.as_str(),
                        state.to_string(),
                        claim.job,
                    ],
                )?;
                if changed!=1 {
                    let current:String=tx.query_row(
                        "SELECT state FROM interrupts WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3",
                        params![claim.target.run_id().as_str(),claim.target.session_key().as_str(),claim.turn.as_str()],|row|row.get(0),
                    )?;
                    if current!=state.to_string() {return Err(Error::Conflict);}
                } else {
                    emit(tx,&claim.target)?;
                }
                snapshot(tx, state)
            })
            .await
        })
    }
}

impl Sessions<'_> {
    /// Whether ReviewQ resumes a lead's failed turn by itself.
    pub async fn recovery_preferences(
        &self,
        actor: Actor,
    ) -> Result<RecoveryPreferencesResponse, Error> {
        actor.require_operator()?;
        let stored = self
            .core
            .store()
            .read(|db| snapshot(db, preferences(db)?))
            .await?;
        Ok(Success {
            data: project_preferences(stored.value),
            cursor: stored.cursor,
        })
    }

    pub async fn save_recovery_preferences(
        &self,
        actor: Actor,
        expected: Revision,
        automatic: bool,
    ) -> Result<RecoveryPreferencesResponse, Error> {
        actor.require_operator()?;
        let stored = self
            .core
            .store()
            .write(move |tx| set_preferences(tx, expected, automatic))
            .await?;
        Ok(Success {
            data: project_preferences(stored.value),
            cursor: stored.cursor,
        })
    }

    /// The latest recovery episode of the lead `session` of `run`.
    pub async fn recovery(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> Result<RecoveryStateResponse, Error> {
        let stored = self
            .core
            .store()
            .read(move |db| {
                let lead = lead(db, &actor, &run, &session)?;
                // Only a Codex lead is resumed, so another host's lead has no episode, and
                // the managing `get_review`, which reads this for every lead, still answers.
                let codex = lead.binding().identity().provider() == HostProvider::Codex;
                snapshot(db, if codex { latest(db, &lead)? } else { None })
            })
            .await?;
        Ok(Success {
            data: stored.value.map(project_episode).transpose()?,
            cursor: stored.cursor,
        })
    }

    pub async fn cancel_recovery(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
        episode_id: String,
        expected: Revision,
    ) -> Result<CancelRecoveryResponse, Error> {
        actor.require_operator()?;
        let stored = self.core.store().write(move |tx| {
            let lead=target(tx,&actor,&run,&session)?;
            let current=latest(tx,&lead)?.ok_or(Error::NotFound)?;
            if current.id!=episode_id || current.revision!=expected {return Err(Error::StaleRevision);}
            if matches!(current.state,crate::sessions::recovery::RecoveryState::Complete | crate::sessions::recovery::RecoveryState::Cancelled) {
                return snapshot(tx,current);
            }
            let changed=tx.execute(
                "UPDATE recovery_episodes SET state='cancelled',reason='recovery_cancelled_by_operator',
                    due_at_ms=NULL,revision=revision+1
                 WHERE episode_id=?1 AND run_id=?2 AND lead_session_key=?3 AND revision=?4",
                params![episode_id,run.as_str(),session.as_str(),expected.as_sqlite_integer()],
            )?;
            if changed!=1 {return Err(Error::StaleRevision);}
            emit(tx,&lead)?;
            snapshot(tx,latest(tx,&lead)?.ok_or(Error::NotFound)?)
        }).await?;
        Ok(Success {
            data: project_episode(stored.value)?,
            cursor: stored.cursor,
        })
    }
}

/// The Codex lead `session` of `run` whose recovery the actor may change.
fn target(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<LeadTarget, Error> {
    let lead = lead(db, actor, run, session)?;
    if lead.binding().identity().provider() != HostProvider::Codex {
        return Err(Error::NotFound);
    }
    Ok(lead)
}

/// The lead `session` of `run`, when the actor may read it.
fn lead(
    db: &Connection,
    actor: &Actor,
    run: &RunId,
    session: &SessionKey,
) -> Result<LeadTarget, Error> {
    let lead = crate::sessions::lead_for_run(db, run)?.ok_or(Error::NotFound)?;
    if lead.session_key() != session {
        return Err(Error::NotFound);
    }
    allow_target(db, actor, &lead)?;
    Ok(lead)
}

fn preferences(db: &Connection) -> Result<Preferences, Error> {
    let (revision, automatic) = db
        .query_row(
            "SELECT revision,automatic FROM recovery_preferences WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .unwrap_or((1, false));
    Ok(Preferences {
        revision: revision_for(revision)?,
        automatic,
    })
}

fn set_preferences(
    tx: &mut WriteTransaction<'_>,
    expected: Revision,
    automatic: bool,
) -> Result<Snapshot<Preferences>, Error> {
    let db = &**tx;
    let old = preferences(db)?;
    if old.revision != expected {
        return Err(Error::StaleRevision);
    }
    if old.automatic == automatic {
        return snapshot(db, old);
    }
    let now = unix_millis().ok_or(Error::Internal)?;
    let next = expected.checked_add(1).ok_or(Error::Internal)?;
    db.execute(
        "INSERT INTO recovery_preferences VALUES(1,?1,?2)
         ON CONFLICT(singleton) DO UPDATE SET revision=excluded.revision,automatic=excluded.automatic",
        params![next.as_sqlite_integer(),automatic],
    )?;
    if automatic {
        db.execute(
            "UPDATE recovery_episodes SET state='waiting',reason=NULL,due_at_ms=?1,revision=revision+1
             WHERE state='disabled' AND delivery_id IS NULL", [now],
        )?;
    } else {
        db.execute(
            "UPDATE recovery_episodes SET state='disabled',reason='recovery_disabled',due_at_ms=NULL,revision=revision+1
             WHERE state IN ('waiting','queued')", [],
        )?;
    }
    tx.touch(crate::sessions::DELIVERY);
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Settings,
            ResourceKey::Queue,
            ResourceKey::Run(None),
        ],
    )?;
    snapshot(
        tx,
        Preferences {
            revision: next,
            automatic,
        },
    )
}

pub(crate) fn observe_failure(
    tx: &mut WriteTransaction<'_>,
    session: &TranscriptSession,
    failure: NativeFailure,
) -> Result<(), Error> {
    let db = &**tx;
    let lease = &session.target;
    let Some(lead) = crate::sessions::lead_for_run(db, lease.run_id())? else {
        return Ok(());
    };
    if lead.target() != lease || lead.binding() != &session.binding {
        return Ok(());
    }
    let existing:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_episodes WHERE run_id=?1 AND lead_session_key=?2 AND failed_turn_id=?3)",
        params![lead.run_id().as_str(),lead.session_key().as_str(),failure.turn.as_str()],|row|row.get(0),
    )?;
    if existing {
        return Ok(());
    }
    let observed = unix_millis().ok_or(Error::Internal)?;
    let Some(timing) = failure.at_ms else {
        return Ok(());
    };
    let active: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM runs WHERE run_id=?1 AND started_at_ms<=?2)",
        params![lead.run_id().as_str(), timing],
        |row| row.get(0),
    )?;
    if !active {
        return Ok(());
    }
    let stopped:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM recovery_episodes e LEFT JOIN outbox o ON o.delivery_id=e.delivery_id
           WHERE e.run_id=?1 AND e.lead_session_key=?2 AND e.state='cancelled'
             AND e.reason IN ('recovery_cancelled_by_operator','recovery_cancelled_by_interrupt','recovery_superseded_by_user_message')
             AND (e.resumed_turn_id=?3 OR o.uncertain_turn_id=?3))",
         params![lead.run_id().as_str(),lead.session_key().as_str(),failure.turn.as_str()],|row|row.get(0),
    )?;
    db.execute(
        "UPDATE recovery_episodes SET state=CASE WHEN resumed_turn_id=?3 THEN 'complete' ELSE 'cancelled' END,
            reason=CASE WHEN resumed_turn_id=?3 THEN 'recovery_resumed_turn_failed' ELSE 'recovery_turn_changed' END,
            revision=revision+1,due_at_ms=NULL WHERE run_id=?1 AND lead_session_key=?2 AND state IN ('waiting','disabled','started')",
        params![lead.run_id().as_str(),lead.session_key().as_str(),failure.turn.as_str()],
    )?;
    let automatic = preferences(db)?.automatic;
    let head: String = db.query_row(
        "SELECT head_sha FROM reviews WHERE review_id=?1",
        [lead.review_id().as_str()],
        |row| row.get(0),
    )?;
    let attempts: i64 = db.query_row(
        "SELECT coalesce(max(attempted_count),0) FROM recovery_episodes
         WHERE run_id=?1 AND lead_session_key=?2 AND resumed_turn_id=?3 AND kind=?4",
        params![
            lead.run_id().as_str(),
            lead.session_key().as_str(),
            failure.turn.as_str(),
            failure.kind.to_string()
        ],
        |row| row.get(0),
    )?;
    let wait = 30_000_i64.saturating_mul(1 << attempts.min(4)).min(300_000);
    // A closing call accepted in the failed turn ended its recovery eligibility.
    // The name is written into the SQL, not bound, so SQLite uses `report_tool_call_closing`.
    let closed: bool = db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM report_tool_calls WHERE run_id=?1 AND tool='{}'
               AND agent_turn_id=?2)",
            Tool::SubmitReview.as_str()
        ),
        params![lead.run_id().as_str(), failure.turn.as_str()],
        |row| row.get(0),
    )?;
    let (state, reason, due) = if closed {
        ("complete", None, None)
    } else if stopped {
        ("cancelled", Some("prior_recovery_cancelled"), None)
    } else if automatic {
        ("waiting", None, Some(observed.saturating_add(wait)))
    } else {
        ("disabled", Some("recovery_disabled"), None)
    };
    db.execute(
        "INSERT INTO recovery_episodes(episode_id,review_id,run_id,lead_session_key,failed_turn_id,kind,state,
         revision,head_sha,settings_revision,attempted_count,observed_at_ms,due_at_ms,reason,account_hash,model_provider)
         VALUES(?1,?2,?3,?4,?5,?6,?7,1,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![Uuid::new_v4().to_string(),lead.review_id().as_str(),lead.run_id().as_str(),lead.session_key().as_str(),
            failure.turn.as_str(),failure.kind.to_string(),state,
            head,settings::revision(db)?.as_sqlite_integer(),attempts,observed,due,
            reason,failure.account.as_ref().map(|hash|hash.as_str()),failure.model_provider],
    )?;
    emit(tx, &lead)?;
    Ok(())
}

pub(in crate::sessions) fn cancel_interrupted(
    db: &Connection,
    lead: &LeadTarget,
    turn: &TurnId,
) -> Result<(), Error> {
    db.execute(
        "UPDATE recovery_episodes SET state='cancelled',reason='recovery_cancelled_by_interrupt',due_at_ms=NULL,revision=revision+1
         WHERE run_id=?1 AND lead_session_key=?2 AND (failed_turn_id=?3 OR resumed_turn_id=?3)
           AND state IN ('waiting','disabled','queued','started')",
        params![lead.run_id().as_str(),lead.session_key().as_str(),turn.as_str()],
    )?;
    Ok(())
}

pub(in crate::sessions) fn cancel(
    db: &Connection,
    lead: &LeadTarget,
    reason: &str,
) -> Result<(), Error> {
    db.execute(
        "UPDATE recovery_episodes SET state='cancelled',reason=?3,due_at_ms=NULL,revision=revision+1
         WHERE run_id=?1 AND lead_session_key=?2 AND state IN ('waiting','disabled','queued','started','uncertain')",
        params![lead.run_id().as_str(),lead.session_key().as_str(),reason],
    )?;
    Ok(())
}

fn latest(db: &Connection, lead: &LeadTarget) -> Result<Option<Episode>, Error> {
    let mut query=db.prepare_cached(
        "SELECT episode_id,revision,failed_turn_id,kind,state,reason,due_at_ms FROM recovery_episodes
         WHERE run_id=?1 AND lead_session_key=?2 ORDER BY observed_at_ms DESC,episode_id DESC LIMIT 1"
    )?;
    let mut rows = query.query(params![lead.run_id().as_str(), lead.session_key().as_str()])?;
    rows.next()?.map(|row| decode(row, 6)).transpose()
}

fn retire_obsolete(tx: &mut WriteTransaction<'_>) -> Result<(), Error> {
    let sql = format!(
        "UPDATE recovery_episodes SET state='cancelled',reason='recovery_binding_changed',
             due_at_ms=NULL,revision=revision+1
         WHERE episode_id IN (
            SELECT e.episode_id FROM recovery_episodes e JOIN reviews r USING(review_id)
             WHERE e.state IN ('waiting','disabled','queued') AND NOT ({IN_SCOPE})
             ORDER BY e.observed_at_ms,e.episode_id LIMIT 32)",
    );
    if tx.execute(&sql, [])? > 0 {
        tx.touch(crate::sessions::DELIVERY);
        queue::advance(tx)?;
        crate::events::record(tx, &[ResourceKey::Queue, ResourceKey::Run(None)])?;
    }
    Ok(())
}

fn due(db: &Connection) -> Result<Vec<Candidate>, Error> {
    if !preferences(db)?.automatic {
        return Ok(Vec::new());
    }
    let sql=format!(
        "SELECT e.episode_id,e.revision,e.failed_turn_id,e.kind,e.state,e.reason,e.run_id,e.lead_session_key,
            e.head_sha,e.settings_revision,e.account_hash,
            (SELECT p.capacity_hash FROM recovery_episodes p WHERE p.run_id=e.run_id
               AND p.lead_session_key=e.lead_session_key AND p.kind=e.kind AND p.attempted_count>0
               AND p.resumed_turn_id IS NOT NULL AND p.capacity_hash IS NOT NULL
               ORDER BY p.observed_at_ms DESC,p.episode_id DESC LIMIT 1),e.model_provider,e.due_at_ms
         FROM recovery_episodes e JOIN reviews r USING(review_id)
         WHERE e.state='waiting' AND e.due_at_ms<=?1 AND ({IN_SCOPE})
         ORDER BY e.due_at_ms,e.episode_id LIMIT 2"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query([unix_millis().ok_or(Error::Internal)?])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        let run: RunId = parse(&row.get::<_, String>(6)?)?;
        let Some(lead) = crate::sessions::lead_for_run(db, &run)? else {
            continue;
        };
        if lead.session_key().as_str() != row.get::<_, String>(7)? {
            continue;
        }
        output.push(Candidate {
            episode: decode(row, 13)?,
            identity: queue::identity(db, lead.review_id())?,
            lead,
            head: parse(&row.get::<_, String>(8)?)?,
            settings: revision_for(row.get(9)?)?,
            account: row
                .get::<_, Option<String>>(10)?
                .as_deref()
                .map(parse)
                .transpose()?,
            prior_capacity: row
                .get::<_, Option<String>>(11)?
                .as_deref()
                .map(parse)
                .transpose()?,
            model_provider: row.get(12)?,
        });
    }
    Ok(output)
}

fn decode(row: &Row<'_>, due_column: usize) -> Result<Episode, Error> {
    Ok(Episode {
        id: row.get(0)?,
        revision: revision_for(row.get(1)?)?,
        turn: parse(&row.get::<_, String>(2)?)?,
        kind: parse(&row.get::<_, String>(3)?)?,
        state: parse(&row.get::<_, String>(4)?)?,
        reason: row.get(5)?,
        due_at_ms: row.get(due_column)?,
    })
}

fn project_preferences(value: Preferences) -> RecoveryPreferences {
    RecoveryPreferences {
        revision: value.revision,
        auto_resume_codex_reviews: value.automatic,
    }
}

fn project_episode(value: Episode) -> Result<WireEpisode, Error> {
    Ok(WireEpisode {
        episode_id: ResourceId::new(&value.id).map_err(|_| Error::Internal)?,
        revision: value.revision,
        failed_turn_id: value.turn.clone(),
        kind: match value.kind {
            RecoveryKind::UsageLimit => WireKind::UsageLimit,
            RecoveryKind::ModelCapacity => WireKind::ModelCapacity,
            RecoveryKind::Access => WireKind::Access,
        },
        state: match value.state {
            RecoveryState::Disabled => WireState::Disabled,
            RecoveryState::Waiting => WireState::Waiting,
            RecoveryState::Queued => WireState::Queued,
            RecoveryState::Started => WireState::Started,
            RecoveryState::Uncertain => WireState::Uncertain,
            RecoveryState::Cancelled => WireState::Cancelled,
            RecoveryState::Complete => WireState::Complete,
        },
        reason: value.reason,
        next_attempt_at: if matches!(
            (value.kind, value.state),
            (RecoveryKind::ModelCapacity, RecoveryState::Waiting)
        ) {
            value.due_at_ms.and_then(Timestamp::from_unix_milliseconds)
        } else {
            None
        },
    })
}

fn revision_for(value: i64) -> Result<Revision, Error> {
    Revision::try_from(value).map_err(|_| Error::Internal)
}

pub(crate) fn emit(tx: &mut WriteTransaction<'_>, lead: &LeadTarget) -> Result<(), Error> {
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Run(Some(lead.run_id().clone())),
            ResourceKey::Review(Some(lead.review_id().clone())),
        ],
    )?;
    Ok(())
}
