//! The declaration of an action: the lead's active call checked, the declaration read from the
//! request and checked, its replay digest, and the write that makes it the run's current action.

use std::collections::HashSet;
use std::sync::LazyLock;

use reviewq_protocol::api::actions::{
    ActionReason, ActionState, Approval, DeclareCommand, Intent, PublicationAction,
};
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::NoteId;
use reviewq_protocol::ids::{GitSha, ReportHash, SessionKey, TranscriptItemId, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::text::bounded_line;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Action, Actions, by_id, confirms_prior_target, emit, project, verified_lead};
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::ActiveCall;
use crate::providers::git_hosting::MrIdentity;
use crate::providers::git_hosting::provider::WorkflowSnapshot;
use crate::rows::listed;
use crate::sessions::readiness::pending_agent_input;
use crate::sessions::{DeliveryState, run_lead};
use crate::{Core, Error, settings};

/// Most comments one declaration names.
const MAX_TARGETS: usize = 50;
/// Longest discussion ID a declared comment names, in bytes.
const MAX_TARGET_TEXT_BYTES: usize = 256;
/// Largest declaration, as the JSON its digest is taken over, in bytes.
const MAX_DECLARATION_BYTES: usize = 64 * 1024;
/// Whether a sent message of session `?2` of run `?1` refuses the declaring call: a user
/// message still on its way, or another message tied to the call's turn `?3` and input `?4`.
static CROSSED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE run_id=?1 AND session_key=?2 AND actor_key IS NOT NULL
           AND ((purpose IN ('user','report_feedback') AND state IN ({}))
             OR (agent_turn_id=?3 AND agent_input_id=?4 AND purpose NOT IN ('user','report_feedback'))))",
        listed(DeliveryState::PENDING)
    )
});
/// The run's open action, which a new declaration replaces.
static SUPERSEDE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "UPDATE actions SET state='cancelled', reason='{new_declaration}', due_at_ms=NULL,
            revision=revision+1, updated_at_ms=max(updated_at_ms,?2)
         WHERE action_id=(SELECT action_id FROM action_heads WHERE run_id=?1)
           AND state NOT IN ('completed','cancelled')",
        new_declaration = ActionReason::NewDeclaration.as_str(),
    )
});

/// One comment a declaration names: its body's hash and the thread it belongs in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommentTarget {
    pub hash: ReportHash,
    pub discussion: Option<String>,
}

/// What the lead's active call declares it will publish.
struct ActionDeclaration {
    intent: Intent,
    reviewed_sha: GitSha,
    targets: Vec<CommentTarget>,
}

impl ActionDeclaration {
    fn validate(&self) -> Result<(), Error> {
        let requires_comments = matches!(self.intent, Intent::Comments | Intent::Both);
        if requires_comments == self.targets.is_empty() || self.targets.len() > MAX_TARGETS {
            return Err(Error::InvalidRequest);
        }
        let mut distinct = HashSet::new();
        for target in &self.targets {
            if target
                .discussion
                .as_ref()
                .is_some_and(|id| !bounded_line(id, MAX_TARGET_TEXT_BYTES))
                || !distinct.insert((&target.hash, target.discussion.as_deref()))
            {
                return Err(Error::InvalidRequest);
            }
        }
        Ok(())
    }
}

impl Actions<'_> {
    /// Declares what the lead's active call will publish, after the size check, the Git hosting
    /// connection, the lead, `request_proof` for the lead and the active call. A repeat of the
    /// same call with the same declaration answers the stored action.
    pub async fn declare(
        &self,
        request_proof: impl AsyncFnOnce(&LeadTarget) -> Result<(), Error>,
        command: DeclareCommand,
    ) -> Result<Snapshot<PublicationAction>, Error> {
        let encoded = serde_json::to_vec(&command.declaration).map_err(|_| Error::Internal)?;
        if encoded.len() > MAX_DECLARATION_BYTES {
            return Err(Error::PayloadTooLarge);
        }
        let source = self.core.settings().reader().await?;
        let lead = self.run_lead(command.session_key).await?;
        request_proof(&lead).await?;
        let call = active_call(
            self.core,
            lead,
            command.turn_id,
            command.call_id.as_str(),
            command.request_entry_id.as_ref(),
        )
        .await?;
        let input = ActionDeclaration {
            intent: command.declaration.intent,
            reviewed_sha: command.declaration.reviewed_sha,
            targets: command
                .declaration
                .comments
                .into_iter()
                .map(|target| CommentTarget {
                    hash: target.body_sha256,
                    discussion: target.discussion_id.map(|id| id.as_str().to_owned()),
                })
                .collect(),
        };
        let digest = ReportHash::from_sha256(Sha256::digest(encoded).into());
        input.validate()?;
        let request_entry = call.request_entry_id.as_ref().ok_or(Error::Conflict)?;
        if request_entry.as_str().is_empty() {
            return Err(Error::Forbidden);
        }
        let stored = match self.declared_action(call.clone(), digest.clone()).await? {
            Some(previous) => previous,
            None => {
                let (identity, settings) = self.action_source(call.lead.clone()).await?;
                let observed = source.workflow_snapshot(identity.clone()).await?;
                if observed.review.identity != identity
                    || observed.review.head_sha != input.reviewed_sha
                {
                    return Err(Error::StaleRevision);
                }
                if observed.review.state != MergeRequestState::Open {
                    return Err(Error::Conflict);
                }
                for target in &input.targets {
                    if let Some(discussion) = &target.discussion
                        && !observed.discussions.iter().any(|row| row.id == *discussion)
                    {
                        return Err(Error::NotFound);
                    }
                }
                let current =
                    verify_active_call(self.core, &call.lead, Some(&call.turn_id), &call.call_id)
                        .await?;
                if current != call {
                    return Err(Error::Conflict);
                }
                self.core
                    .store()
                    .write(move |tx| declare_action(tx, call, input, digest, observed, settings))
                    .await?
            }
        };
        Ok(Snapshot {
            value: project(stored.value)?,
            cursor: stored.cursor,
        })
    }

    /// The lead of the run whose registered lead is `session`, or `NotFound`.
    pub(super) async fn run_lead(&self, session: SessionKey) -> Result<LeadTarget, Error> {
        self.core
            .store()
            .read(move |db| run_lead(db, &session))
            .await
    }

    async fn action_source(&self, lead: LeadTarget) -> Result<(MrIdentity, Revision), Error> {
        self.core
            .store()
            .read(move |db| {
                let identity = verified_lead(db, &lead)?;
                Ok((identity, settings::revision(db)?))
            })
            .await
    }

    async fn declared_action(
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
}

/// The lead's active call with the ID `call_id`, or `NotFound` when the lead has none, or it is
/// not that lead's, or it is in another turn or answers another request entry than the request
/// names.
pub(super) async fn active_call(
    core: &Core,
    lead: LeadTarget,
    turn: Option<TurnId>,
    call_id: &str,
    request_entry: Option<&TranscriptItemId>,
) -> Result<ActiveCall, Error> {
    let call = verify_active_call(core, &lead, turn.as_ref(), call_id).await?;
    if call.lead != lead
        || call.call_id != call_id
        || turn.as_ref().is_some_and(|turn| turn != &call.turn_id)
        || request_entry.is_some_and(|requested| {
            call.request_entry_id.as_ref().map(|id| id.as_str()) != Some(requested.as_str())
        })
    {
        return Err(Error::NotFound);
    }
    Ok(call)
}

/// The tool call `call` still running in `lead`'s session, in `turn` when one is named, as
/// the lead's agent shows it.
pub(super) async fn verify_active_call(
    core: &Core,
    lead: &LeadTarget,
    turn: Option<&TurnId>,
    call: &str,
) -> Result<ActiveCall, Error> {
    core.providers()?
        .agents()
        .get(lead.binding().identity().provider())?
        .provider
        .sessions()
        .verify_active_call(lead, turn, call)
        .await
}

/// Whether the review of `target` is open at `head`.
pub(super) fn at_open_head(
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

fn replay(
    db: &Connection,
    call: &ActiveCall,
    digest: &ReportHash,
) -> Result<Option<Action>, Error> {
    let previous = db.query_row(
        "SELECT action_id, declaration_sha256, request_item_id, source_generation, source_position
         FROM actions WHERE run_id=?1 AND lead_session_key=?2 AND agent_turn_id=?3 AND agent_call_id=?4",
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

fn declare_action(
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
        || observed.review.head_sha != input.reviewed_sha
        || observed.review.state != MergeRequestState::Open
        || !at_open_head(db, &call.lead, input.reviewed_sha.as_str())?
    {
        return Err(Error::StaleRevision);
    }
    let run = call.lead.run_id().as_str();
    let session = call.lead.session_key().as_str();
    if let Some(hold) = pending_agent_input(db, &call.lead, &call.turn_id)? {
        return Err(hold);
    }
    let invalid: bool = db.query_row(
        CROSSED.as_str(),
        params![run, session, call.turn_id.as_str(), request.as_str()],
        |row| row.get(0),
    )?;
    if invalid {
        return Err(Error::Conflict);
    }
    let position = i64::try_from(call.source_position).map_err(|_| Error::InvalidRequest)?;
    // A declaration answers a later input than the head's, or the same one: calls under one
    // input share its position, and the later to arrive here replaces the head.
    let current_order: Option<(String, i64, String)> = db.query_row(
        "SELECT a.source_generation,a.source_position,a.request_item_id FROM action_heads h JOIN actions a USING(run_id,action_id)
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
    supersede_action(db, run, time)?;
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
        "INSERT INTO actions(action_id,run_id,lead_session_key,agent_turn_id,agent_call_id,request_item_id,
            declaration_sha256,reviewed_sha,authenticated_actor_id,intent,state,
            approval_state,revision,due_at_ms,created_at_ms,updated_at_ms,
            source_generation,source_position,settings_revision)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13,?14,?14,?15,?16,?17)",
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
                note.parse::<NoteId>().ok().is_some_and(|id| {
                    confirms_prior_target(&observed, target, &id, &input.reviewed_sha)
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

/// Cancels the run's open action, if any, because a new declaration replaces it.
fn supersede_action(db: &Connection, run: &str, time: i64) -> Result<(), Error> {
    db.execute(&SUPERSEDE, params![run, time])?;
    Ok(())
}
