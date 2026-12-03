//! The private re-check sent to the lead: the batches due for a check, the prompt that asks the
//! lead to reassess their discussions, the frozen manifest a reservation stores, and the executing
//! batches whose lead went idle.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use reviewq_protocol::api::followups::HoldReason;
use reviewq_protocol::api::queue::MergeRequestState;
use reviewq_protocol::api::reports::ReportReference;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::provider::{NoteId, UserId};
use reviewq_protocol::ids::{GitSha, ReviewId, RunId, TurnId};
use reviewq_protocol::tools::Tool;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{
    Followups, MonitoredReview, hold_batch, monitored_reviewers, preferences, reserve_batch,
    settle_idle_batch,
};
use crate::Error;
use crate::providers::agents::identity::LeadTarget;
use crate::providers::git_hosting::provider::ReviewListing;
use crate::queue;
use crate::reports::reminder::Rules;
use crate::rows::{listed, parse, stored, text};
use crate::sessions::readiness::{
    self, Readiness, ReadinessCheck, ReadinessHold, ReadyWorkflow, SelectedNote,
};
use crate::sessions::{DeliveryState, MessageBody};
use crate::{Core, settings};

/// How many due batches one round checks.
const DUE_BATCH: u16 = 4;
/// The most observations one check carries; the rest wait in a successor batch.
pub(crate) const MAX_FROZEN_OBSERVATIONS: u16 = 10;
/// A pending batch its monitor lets work now, over the batch `b`, its monitor `m` and its
/// review `r`.
pub(crate) static ELIGIBLE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "
  b.state='pending' AND b.authority_verified=1 AND m.binding_verified=1
  AND m.run_id=b.run_id AND m.generation=b.generation AND r.state='open' AND m.reason IS NULL
  AND (b.manual_requested=1 AND m.state IN ('enabled','paused') OR
       m.state='enabled' AND coalesce(m.policy_override,(SELECT automatic FROM followup_preferences WHERE singleton=1),0)=1)
  AND NOT EXISTS(SELECT 1 FROM followup_batches q WHERE q.review_id=b.review_id AND q.authority_verified=1
                 AND q.state IN ('reserved','executing'))
  AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)
  AND NOT EXISTS(SELECT 1 FROM messages s WHERE s.run_id=b.run_id AND s.session_key=b.lead_session_key
     AND s.actor_key IS NOT NULL AND s.state IN ({pending}))
  AND NOT EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id=b.run_id AND p.kind='full_review'
     AND p.state<>'closed')",
        pending = listed(DeliveryState::PENDING),
    )
});
/// The lead's own context is free for the check, over the batch `b`. The lead's activity is
/// proved by the provider; cached working states only hold work for a lead whose agent holds
/// messages while another session of the run works, and only for verified children of this run
/// and agent home.
pub(crate) const LEAD_CONTEXT_READY: &str = "NOT EXISTS (
  SELECT 1 FROM sessions lead WHERE lead.run_id=b.run_id
    AND lead.session_key=b.lead_session_key AND lead.run_activity_holds_messages=1 AND (
      EXISTS(SELECT 1 FROM sessions child WHERE child.run_id=lead.run_id
         AND child.provider=lead.provider AND child.agent_home=lead.agent_home AND child.parent_session_key IS NOT NULL
         AND child.state='working' AND child.agent_status IS NOT 'not_loaded')
      OR EXISTS(SELECT 1 FROM sessions s JOIN agent_questions q USING(run_id,session_key)
         WHERE s.run_id=lead.run_id AND s.provider=lead.provider AND s.agent_home=lead.agent_home
           AND q.state IN ('pending','submitting','uncertain'))))";
/// An executing batch whose lead's idle turn lets go of its slot, over the batch `b` and its
/// review `r`.
pub(crate) const AWAITING_IDLE: &str = "
    b.state='executing' AND b.authority_verified=1 AND b.agent_turn_id IS NOT NULL
    AND (r.state='open' AND b.holds_slot=1 AND b.hold_reason='followup_input_required'
         OR r.state IN ('closed','merged'))";

/// One observation of a pending batch, with the original notes it answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CheckMember {
    pub(crate) observation_id: String,
    pub(crate) discussion_id: String,
    pub(crate) discussion_version: String,
    pub(crate) originals: Vec<SelectedNote>,
    pub(crate) finding_ids: Vec<String>,
    pub(crate) prior_batches: Vec<String>,
}

/// A due pending batch, with what its check reads against the merge request.
pub(crate) struct PendingCheck {
    pub(crate) batch_id: String,
    pub(crate) monitor: MonitoredReview,
    pub(crate) lead: LeadTarget,
    pub(crate) authenticated_reviewer: UserId,
    pub(crate) configured_reviewers: BTreeSet<UserId>,
    pub(crate) members: Vec<CheckMember>,
    pub(crate) base: Option<ReportReference>,
    pub(crate) disposition_version: Revision,
}

/// A pending batch that passed its check, with the prompt for its lead.
pub(crate) struct PreparedCheck {
    pub(crate) pending: PendingCheck,
    pub(crate) checked_head: GitSha,
    pub(crate) ready: ReadyWorkflow,
    pub(crate) prompt: MessageBody,
}

/// An executing batch whose lead's turn is asked whether it ended.
pub(crate) struct ExecutingCheck {
    pub(crate) batch_id: String,
    pub(crate) lead: LeadTarget,
    pub(crate) turn: TurnId,
}

/// The manifest a reservation freezes: what the lead was asked to reassess.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrozenManifest {
    pub(crate) batch_id: String,
    pub(crate) submission_id: String,
    pub(crate) generation: u64,
    pub(crate) source_sha: String,
    pub(crate) target_sha: Option<String>,
    pub(crate) report_receipt_id: Option<String>,
    pub(crate) report_hash: Option<String>,
    pub(crate) disposition_version: u64,
    pub(crate) model: String,
    pub(crate) effort: String,
    pub(crate) observations: Vec<FrozenMember>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrozenMember {
    pub(crate) id: String,
    pub(crate) discussion_id: String,
    pub(crate) discussion_version: String,
    pub(crate) originals: Vec<FrozenOriginal>,
    pub(crate) finding_ids: Vec<String>,
    pub(crate) prior_batches: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FrozenOriginal {
    pub(crate) note_id: NoteId,
    pub(crate) reviewer_id: UserId,
}

impl Followups<'_> {
    /// Lets go of the slots of executing batches whose lead's turn ended, as its agent says,
    /// then checks up to `DUE_BATCH` due batches against the merge request: each is reserved
    /// for its lead or held with its reason. A lost race or a busy slot on one batch skips it;
    /// any other error ends the round.
    pub async fn run_due(&self, source: &dyn ReviewListing) -> Result<(), Error> {
        let store = self.core.store();
        for check in store.read(|db| checks(db)).await? {
            if ended_and_idle(self.core, &check).await == Ok(true)
                && let Err(error) = store.write(move |tx| settle_idle_batch(tx, check)).await
                && !matches!(error, Error::StaleRevision | Error::Conflict)
            {
                return Err(error);
            }
        }
        for pending in store.read(move |db| due(db, DUE_BATCH)).await? {
            let rules = self.core.reports().rules()?;
            match prepare(self.core, &pending, source, rules).await {
                Ok((checked_head, ready, prompt)) => {
                    let check = PreparedCheck {
                        pending,
                        checked_head,
                        ready,
                        prompt,
                    };
                    let result = store.write(move |tx| reserve_batch(tx, check)).await;
                    if let Err(error) = result
                        && !matches!(error, Error::StaleRevision | Error::Conflict | Error::Busy)
                    {
                        return Err(error);
                    }
                }
                Err(reason) => {
                    let result = store
                        .write(move |tx| {
                            if hold_batch(tx, &pending, reason)? {
                                emit(tx, &pending.monitor.review, &pending.monitor.run)?;
                            }
                            Ok(())
                        })
                        .await;
                    if let Err(error) = result
                        && !matches!(error, Error::StaleRevision | Error::Conflict)
                    {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }
}

impl From<ReadinessHold> for HoldReason {
    fn from(hold: ReadinessHold) -> Self {
        match hold {
            ReadinessHold::ProviderUnavailable => Self::AgentUnavailable,
            ReadinessHold::SessionNotLoaded => Self::SessionNotLoaded,
            ReadinessHold::ActiveWork => Self::WorkActive,
            ReadinessHold::PendingInput => Self::InputRequired,
            ReadinessHold::UnknownSettings => Self::SettingsUnproved,
            ReadinessHold::PresenceUnavailable => Self::PresenceUnavailable,
            ReadinessHold::IdleSendUnavailable => Self::IdleOnlyDeliveryUnavailable,
        }
    }
}

/// The run's accepted report: its receipt and hash, with its disposition version (0 with no
/// report).
pub(crate) fn baseline(
    db: &Connection,
    run: &RunId,
) -> Result<(Option<ReportReference>, Revision), Error> {
    let mut statement = db.prepare_cached(
        "SELECT h.receipt_id,a.sha256,h.disposition_version FROM report_heads h
         JOIN report_versions v USING(run_id,receipt_id) JOIN artifacts a USING(artifact_id)
         WHERE h.run_id=?1",
    )?;
    let mut rows = statement.query([run.as_str()])?;
    if let Some(row) = rows.next()? {
        return Ok((
            Some(ReportReference {
                receipt_id: parse(text(row, 0)?)?,
                sha256: parse(text(row, 1)?)?,
            }),
            stored::<_, i64>(row.get(2)?)?,
        ));
    }
    Ok((None, stored::<_, i64>(0)?))
}

/// The batch's first `MAX_FROZEN_OBSERVATIONS` observations in observation order, each with its
/// original notes, finding IDs and earlier batches.
pub(crate) fn members(
    db: &Connection,
    review: &ReviewId,
    batch: &str,
) -> Result<Vec<CheckMember>, Error> {
    let mut statement = db.prepare_cached(
           "SELECT o.observation_id,o.discussion_id,o.discussion_version,o.original_note_id,
          (SELECT json_group_array(prior.predecessor_batch_id) FROM (
             SELECT DISTINCT predecessor_batch_id FROM followup_member_predecessors
             WHERE review_id=m.review_id AND batch_id=m.batch_id AND observation_id=m.observation_id
             ORDER BY predecessor_batch_id LIMIT 32) prior),
          (SELECT json_group_array(f.finding_id) FROM (
             SELECT DISTINCT finding_id FROM followup_thread_findings
             WHERE review_id=o.review_id AND generation=o.generation AND (
                 original_note_id=o.original_note_id OR original_note_id IN (
                     SELECT original_note_id FROM followup_observation_origins l
                      WHERE l.review_id=o.review_id AND l.observation_id=o.observation_id))
             ORDER BY length(finding_id), finding_id) f),
          (SELECT json_group_array(json_array(l.original_note_id,t.reviewer_id)) FROM followup_threads t
             JOIN followup_observation_origins l USING(review_id,generation,original_note_id)
             WHERE l.review_id=o.review_id AND l.observation_id=o.observation_id)
         FROM followup_members m JOIN followup_observations o USING(review_id,observation_id)
         WHERE m.review_id=?1 AND m.batch_id=?2
         ORDER BY o.observed_at_ms,o.observation_id LIMIT ?3",
    )?;
    let mut rows = statement.query(params![review.as_str(), batch, MAX_FROZEN_OBSERVATIONS])?;
    let mut output = Vec::new();
    while let Some(row) = rows.next()? {
        output.push(CheckMember {
            observation_id: row.get(0)?,
            discussion_id: row.get(1)?,
            discussion_version: row.get(2)?,
            originals: {
                let raw: Vec<(String, String)> =
                    serde_json::from_str(text(row, 6)?).map_err(|_| Error::Internal)?;
                let mut values = raw
                    .into_iter()
                    .map(|(note, reviewer)| {
                        Ok(SelectedNote {
                            note_id: note.parse().map_err(|_| Error::Internal)?,
                            reviewer_id: reviewer.parse().map_err(|_| Error::Internal)?,
                        })
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                values.sort_unstable();
                if values.is_empty() {
                    return Err(Error::Conflict);
                }
                values
            },
            prior_batches: serde_json::from_str(text(row, 4)?).map_err(|_| Error::Internal)?,
            finding_ids: serde_json::from_str(text(row, 5)?).map_err(|_| Error::Internal)?,
        });
    }
    Ok(output)
}

/// How many more batches may hold a slot under the concurrency preference.
pub(crate) fn free_slots(db: &Connection) -> Result<u8, Error> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM followup_batches WHERE authority_verified=1 AND holds_slot=1",
        [],
        |row| row.get(0),
    )?;
    let cap = preferences(db)?.concurrency;
    Ok(cap.saturating_sub(u8::try_from(count).unwrap_or(u8::MAX)))
}

/// Announces a changed batch: advances the queue and records the follow-up, run, review and
/// queue keys.
pub(crate) fn emit(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    run: &RunId,
) -> Result<(), Error> {
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Followup(Some(review.clone())),
            ResourceKey::Run(Some(run.clone())),
            ResourceKey::Review(Some(review.clone())),
            ResourceKey::Queue,
        ],
    )?;
    Ok(())
}

/// Reads the merge request again and asks the lead's readiness: the checked head, the ready
/// lead and the prompt, or the reason the batch is held.
async fn prepare(
    core: &Core,
    check: &PendingCheck,
    source: &dyn ReviewListing,
    rules: &Rules,
) -> Result<(GitSha, ReadyWorkflow, MessageBody), HoldReason> {
    let source = source
        .workflow_snapshot(check.monitor.identity.clone())
        .await
        .map_err(|_| HoldReason::SourceUnavailable)?;
    if source.review.identity != check.monitor.identity
        || source.review.state != MergeRequestState::Open
    {
        return Err(HoldReason::MergeRequestUnavailable);
    }
    if source.authenticated_actor != check.authenticated_reviewer {
        return Err(HoldReason::ReviewerChanged);
    }
    match source.reviewer_approval(&check.configured_reviewers) {
        Some(false) => {}
        Some(true) => return Err(HoldReason::ApprovalConfirmed),
        None => return Err(HoldReason::ApprovalUnknown),
    }
    for member in &check.members {
        if !source.discussions.iter().any(|discussion| {
            discussion.id == member.discussion_id
                && member.originals.iter().all(|original| {
                    check.configured_reviewers.contains(&original.reviewer_id)
                        && discussion.notes.iter().any(|note| {
                            note.author == original.reviewer_id && note.id == original.note_id
                        })
                })
        }) {
            return Err(HoldReason::SelectedDiscussionUnavailable);
        }
    }
    let ready = match readiness::ask(core, &check.lead, ReadinessCheck::Followup).await {
        Ok(Readiness::Ready(ready)) => ready,
        Ok(Readiness::Held(hold)) => return Err(hold.into()),
        Err(_) => return Err(HoldReason::AgentUnavailable),
    };
    if ready.model.is_empty()
        || ready.model.len() > 128
        || ready.effort.is_empty()
        || ready.effort.len() > 64
    {
        return Err(HoldReason::SettingsUnproved);
    }
    let mut prompt = format!(
        concat!(
            "Privately reassess selected ReviewQ discussions for {} !{} at source SHA {}. Batch {}. ",
            "Read each identified discussion and the current code. {} ",
            "Close this check with {} and one assessment per listed discussion, each covering that discussion's finding IDs."
        ),
        source.review.project_path,
        source.review.identity.iid(),
        source.review.head_sha,
        check.batch_id,
        rules.private_work(),
        Tool::SubmitReview.as_str(),
    );
    if let Some(base) = &check.base {
        prompt.push_str(&format!(
            "\nAccepted baseline receipt {} (SHA-256 {}).",
            base.receipt_id, base.sha256
        ));
    }
    for member in &check.members {
        prompt.push_str(&format!(
            "\nDiscussion {} original note {} observation {} at {}. Finding IDs: {}.",
            member.discussion_id,
            member
                .originals
                .iter()
                .map(|original| original.note_id.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            member.observation_id,
            member.discussion_version,
            member.finding_ids.join(", ")
        ));
        if !member.prior_batches.is_empty() {
            prompt.push_str(&format!(
                " Reconciles earlier batches {}.",
                member.prior_batches.join(", ")
            ));
        }
    }
    rules.append(&mut prompt);
    let prompt = MessageBody::new(&prompt).map_err(|_| HoldReason::PromptTooLarge)?;
    Ok((source.review.head_sha, ready, prompt))
}

/// Whether the lead's turn `check` waits on ended with its session idle, as the lead's agent
/// says.
async fn ended_and_idle(core: &Core, check: &ExecutingCheck) -> Result<bool, Error> {
    core.providers()?
        .agents()
        .get(check.lead.binding().identity().provider())?
        .provider
        .sessions()
        .ended_and_idle(&check.lead, &check.turn)
        .await
}

/// Up to `limit` due pending batches its monitor lets work, as many as free slots allow, oldest
/// due first, each with its lead, members and report baseline.
fn due(db: &Connection, limit: u16) -> Result<Vec<PendingCheck>, Error> {
    let slots = free_slots(db)?;
    if slots == 0 {
        return Ok(Vec::new());
    }
    let eligible = ELIGIBLE.as_str();
    let sql = format!(
        "SELECT b.batch_id,b.review_id,b.run_id,b.generation,b.lead_session_key,m.reviewer_id
         FROM followup_batches b JOIN followup_monitors m USING(review_id) JOIN reviews r USING(review_id)
         WHERE b.due_at_ms<=?1 AND {eligible} AND {LEAD_CONTEXT_READY}
         ORDER BY b.due_at_ms,b.batch_id LIMIT ?2");
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query(params![
        unix_millis().ok_or(Error::Internal)?,
        u16::from(slots).min(limit)
    ])?;
    let settings = settings::revision(db)?;
    let mut result = Vec::new();
    while let Some(row) = rows.next()? {
        let batch_id = text(row, 0)?.to_owned();
        let review = parse(text(row, 1)?)?;
        let run = parse(text(row, 2)?)?;
        let lead = crate::sessions::lead_for_run(db, &run)?.ok_or(Error::NotFound)?;
        if lead.review_id() != &review || lead.session_key().as_str() != text(row, 4)? {
            continue;
        }
        let (base, disposition_version) = baseline(db, &run)?;
        let members = members(db, &review, &batch_id)?;
        if members.is_empty() {
            continue;
        }
        let authenticated_reviewer: UserId = text(row, 5)?.parse().map_err(|_| Error::Internal)?;
        result.push(PendingCheck {
            batch_id,
            lead,
            configured_reviewers: monitored_reviewers(db, &authenticated_reviewer)?,
            authenticated_reviewer,
            monitor: MonitoredReview {
                identity: queue::identity(db, &review)?,
                review,
                run,
                generation: stored::<_, i64>(row.get(3)?)?,
                settings,
            },
            members,
            base,
            disposition_version,
        });
    }
    Ok(result)
}

/// Up to 8 executing batches awaiting their lead's idle turn, those holding a slot first, each
/// with the run's current lead.
fn checks(db: &Connection) -> Result<Vec<ExecutingCheck>, Error> {
    let sql = format!(
        "SELECT b.batch_id,b.run_id,b.lead_session_key,coalesce(b.continuation_turn_id,b.agent_turn_id)
           FROM followup_batches b JOIN reviews r USING(review_id)
           WHERE {AWAITING_IDLE} ORDER BY b.holds_slot DESC,b.latest_observed_at_ms,b.batch_id LIMIT 8"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut output = Vec::new();
    for row in rows {
        let (batch_id, run, session, turn) = row?;
        let Some(lead) = crate::sessions::lead_for_run(db, &parse(&run)?)? else {
            continue;
        };
        if lead.session_key().as_str() != session {
            continue;
        }
        output.push(ExecutingCheck {
            batch_id,
            lead,
            turn: parse(&turn)?,
        });
    }
    Ok(output)
}
