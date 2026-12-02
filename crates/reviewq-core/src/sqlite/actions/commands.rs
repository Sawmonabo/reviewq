//! The declaration of an action, and whether the lead's presence is unknown, until each moves
//! to its own home.

use reviewq_protocol::api::actions::{ActionState, Approval, Intent};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReportHash, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::Error;
use crate::actions::{
    Action, ActionDeclaration, Actions, by_id, confirms_prior_target, emit, verified_lead,
};
use crate::events::Snapshot;
use crate::events::snapshot;
use crate::hosts::identity::LeadTarget;
use crate::providers::agents::provider::ActiveCall;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::WorkflowSnapshot;
use crate::settings;
use crate::sqlite::hosts::claude::watch;

impl Actions<'_> {
    /// The lead of the run whose registered lead is `session`, or `NotFound`.
    pub async fn run_lead(&self, session: SessionKey) -> Result<LeadTarget, Error> {
        self.core
            .store()
            .read(move |db| crate::sqlite::report_drafts::caller::run_lead(db, &session))
            .await
    }

    pub(crate) async fn action_source(
        &self,
        lead: LeadTarget,
    ) -> Result<(MrIdentity, Revision), Error> {
        self.core
            .store()
            .read(move |db| {
                let identity = verified_lead(db, &lead)?;
                Ok((identity, settings::revision(db)?))
            })
            .await
    }

    pub(crate) async fn declared_action(
        &self,
        call: ActiveCall,
        digest: ReportHash,
    ) -> Result<Option<Snapshot<Action>>, Error> {
        self.core
            .store()
            .read(move |db| {
                verified_lead(db, &call.lead)?;
                replay(db, &call, &digest)?
                    .map(|value| snapshot(db, value))
                    .transpose()
            })
            .await
    }

    pub(crate) async fn declare_action(
        &self,
        call: ActiveCall,
        input: ActionDeclaration,
        digest: ReportHash,
        observed: WorkflowSnapshot,
        settings: Revision,
    ) -> Result<Snapshot<Action>, Error> {
        input.validate()?;
        self.core
            .store()
            .write(move |tx| declare(tx, call, input, digest, observed, settings))
            .await
    }
}

fn replay(
    db: &Connection,
    call: &ActiveCall,
    digest: &ReportHash,
) -> Result<Option<Action>, Error> {
    let previous = db.query_row(
        "SELECT action_id, declaration_sha256, request_entry_id, source_generation, source_position
         FROM actions WHERE run_id=?1 AND lead_session_key=?2 AND native_turn_id=?3 AND native_call_id=?4",
        params![call.lead.run_id().as_str(), call.lead.session_key().as_str(), call.turn_id.as_str(), call.call_id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?,
                  row.get::<_, String>(3)?, row.get::<_, i64>(4)?)),
    ).optional()?;
    let Some((id, expected, input, generation, position)) = previous else {
        return Ok(None);
    };
    if expected != digest.as_str()
        || call.request_entry_id.as_ref().map(|id| id.as_str()) != Some(input.as_str())
        || call.source_generation != generation
        || i64::try_from(call.source_position).ok() != Some(position)
    {
        return Err(Error::IdempotencyConflict);
    }
    by_id(db, call.lead.run_id(), &id)
}

fn declare(
    tx: &mut WriteTransaction<'_>,
    call: ActiveCall,
    input: ActionDeclaration,
    digest: ReportHash,
    observed: WorkflowSnapshot,
    settings: Revision,
) -> Result<Snapshot<Action>, Error> {
    let db = &**tx;
    let identity = verified_lead(db, &call.lead)?;
    if let Some(previous) = replay(db, &call, &digest)? {
        return snapshot(db, previous);
    }
    if call.source_generation.is_empty()
        || call.source_generation.len() > 512
        || call.call_id.is_empty()
        || call.call_id.len() > 512
    {
        return Err(Error::InvalidRequest);
    }
    let request = call.request_entry_id.as_ref().ok_or(Error::Conflict)?;
    if settings != settings::revision(db)?
        || observed.review.identity != identity
        || observed.authenticated_actor == 0
        || observed.review.head_sha != input.reviewed_sha
        || observed.review.state != MergeRequestState::Open
        || !at_open_head(db, &call.lead, input.reviewed_sha.as_str())?
    {
        return Err(Error::StaleRevision);
    }
    let run = call.lead.run_id().as_str();
    let session = call.lead.session_key().as_str();
    if let Some(hold) =
        crate::sqlite::hosts::unresolved_workflow_input(db, &call.lead, &call.turn_id)?
    {
        return Err(hold);
    }
    let invalid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE run_id=?1 AND session_key=?2 AND actor_key IS NOT NULL
           AND ((purpose IN ('user','report_feedback') AND state IN ('queued','dispatching','uncertain'))
             OR (native_turn_id=?3 AND native_input_id=?4 AND purpose NOT IN ('user','report_feedback'))))",
        params![run, session, call.turn_id.as_str(), request.as_str()], |row| row.get(0),
    )?;
    if invalid {
        return Err(Error::Conflict);
    }
    let position = i64::try_from(call.source_position).map_err(|_| Error::InvalidRequest)?;
    // A declaration answers a later input than the head's, or the same one: calls under one
    // input share its position, and the later to arrive here replaces the head.
    let current_order: Option<(String, i64, String)> = db.query_row(
        "SELECT a.source_generation,a.source_position,a.request_entry_id FROM action_heads h JOIN actions a USING(run_id,action_id)
         WHERE h.run_id=?1",
        [run], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    if current_order.is_some_and(|(generation, prior, input)| {
        generation != call.source_generation
            || prior > position
            || (prior == position && input != request.as_str())
    }) {
        return Err(Error::Conflict);
    }
    let id = Uuid::new_v4().to_string();
    let time = unix_millis().ok_or(Error::Internal)?;
    db.execute(
        "UPDATE actions SET state='cancelled', reason='new_native_declaration', due_at_ms=NULL,
            revision=revision+1, updated_at_ms=max(updated_at_ms,?2)
         WHERE action_id=(SELECT action_id FROM action_heads WHERE run_id=?1)
           AND state NOT IN ('completed','cancelled')",
        params![run, time],
    )?;
    let state = if input.intent == Intent::Cancel {
        ActionState::Cancelled
    } else {
        ActionState::Working
    };
    let approval = if matches!(input.intent, Intent::Approval | Intent::Both) {
        Approval::Unknown
    } else {
        Approval::NotRequested
    };
    db.execute(
        "INSERT INTO actions(action_id,run_id,lead_session_key,native_turn_id,native_call_id,request_entry_id,
            declaration_sha256,reviewed_sha,authenticated_actor_id,intent,state,
            approval_state,attempts,revision,due_at_ms,created_at_ms,updated_at_ms,
            source_generation,source_position,settings_revision)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,0,1,?13,?14,?14,?15,?16,?17)",
        params![
            id, run, session, call.turn_id.as_str(), call.call_id, request.as_str(), digest.as_str(),
            input.reviewed_sha.as_str(), observed.authenticated_actor.to_string(),
            input.intent.to_string(), state.to_string(), approval.to_string(),
            (state != ActionState::Cancelled).then_some(time.saturating_add(10_000)), time,
            call.source_generation, position, settings.as_sqlite_integer(),
        ],
    )?;
    let mut prior = db.prepare_cached(
        "SELECT t.note_id,t.observed_at_ms FROM action_targets t JOIN actions a USING(action_id)
         WHERE a.run_id=?1 AND a.reviewed_sha=?2 AND a.authenticated_actor_id=?3
           AND t.body_sha256=?4 AND t.discussion_id IS ?5 AND t.evidence_state='confirmed'
           AND t.note_id IS NOT NULL ORDER BY t.observed_at_ms DESC LIMIT 1",
    )?;
    for (index, target) in input.targets.iter().enumerate() {
        let known = prior
            .query_row(
                params![
                    run,
                    input.reviewed_sha.as_str(),
                    observed.authenticated_actor.to_string(),
                    target.hash.as_str(),
                    target.discussion
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .optional()?
            .filter(|(note, _)| {
                note.parse::<u64>().ok().is_some_and(|id| {
                    confirms_prior_target(&observed, target, id, &input.reviewed_sha)
                })
            });
        let (note, time) = known.map_or((None, None), |(id, time)| (Some(id), time));
        db.prepare_cached(
            "INSERT INTO action_targets(action_id,ordinal,body_sha256,discussion_id,evidence_state,note_id,observed_at_ms)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
        )?.execute(params![id, (index + 1) as i64, target.hash.as_str(), target.discussion,
            if note.is_some() {"confirmed"} else {"unknown"},note,time])?;
    }
    drop(prior);
    db.execute(
        "INSERT INTO action_heads(run_id,action_id) VALUES(?1,?2)
         ON CONFLICT(run_id) DO UPDATE SET action_id=excluded.action_id",
        params![run, id],
    )?;
    emit(tx, &call.lead, None)?;
    let action = by_id(tx, call.lead.run_id(), &id)?.ok_or(Error::Internal)?;
    snapshot(tx, action)
}

pub(crate) fn at_open_head(
    db: &Connection,
    target: &LeadTarget,
    head: &str,
) -> Result<bool, Error> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM reviews WHERE review_id=?1 AND head_sha=?2 AND state='open')",
        params![target.review_id().as_str(), head],
        |row| row.get(0),
    )?)
}

/// Whether `lead`'s Claude companion is neither live nor gone.
pub(crate) fn companion_unknown(db: &Connection, lead: &LeadTarget) -> Result<bool, Error> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM claude_companions WHERE session_key=?1 AND {})",
        watch::unknown("seen_at_ms")
    );
    Ok(db
        .prepare_cached(&sql)?
        .query_row([lead.session_key().as_str()], |row| row.get(0))?)
}
