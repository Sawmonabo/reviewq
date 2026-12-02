use futures_util::future::BoxFuture;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReviewId, RunId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::Core;
use crate::Error;
use crate::followups::{
    CheckMember, ExecutingCheck, FollowupWorkerStore, MAX_FROZEN_OBSERVATIONS, MonitoredReview,
    PendingCheck, PreparedCheck, hold_batch, monitored_reviewers, preferences, reserve_batch,
    settle_idle_batch,
};
use crate::reports::ReportReference;
use crate::rows::{parse, stored, text};
use crate::settings;
use crate::sqlite::queue::{identity_for_review, lead_for_run};
use crate::sqlite::workspace::advance_queue;
use crate::workflow::SelectedNote;

pub(crate) mod idle;

/// A pending batch its monitor lets work now, over the batch `b`, its monitor `m` and its
/// review `r`.
pub(crate) const ELIGIBLE: &str = "
  b.state='pending' AND b.authority_verified=1 AND m.binding_verified=1
  AND m.run_id=b.run_id AND m.generation=b.generation AND r.state='open' AND m.reason IS NULL
  AND (b.manual_requested=1 AND m.state IN ('enabled','paused') OR
       m.state='enabled' AND coalesce(m.policy_override,(SELECT automatic FROM followup_preferences WHERE singleton=1),0)=1)
  AND NOT EXISTS(SELECT 1 FROM followup_batches q WHERE q.review_id=b.review_id AND q.authority_verified=1
                 AND q.state IN ('reserved','executing'))
  AND EXISTS(SELECT 1 FROM settings_projects p WHERE p.origin=r.origin AND p.project_id=r.project_id)
  AND NOT EXISTS(SELECT 1 FROM messages s WHERE s.run_id=b.run_id AND s.session_key=b.lead_session_key
     AND s.actor_key IS NOT NULL AND s.state IN ('queued','dispatching','uncertain'))
  AND NOT EXISTS(SELECT 1 FROM review_passes p WHERE p.run_id=b.run_id AND p.kind='full_review'
     AND p.state<>'closed')";

// The lead's activity is proved by the provider. Cached working states only
// hold work for verified children of this Codex run and profile.
pub(crate) const CODEX_CONTEXT_READY: &str = "NOT EXISTS (
  SELECT 1 FROM sessions lead WHERE lead.run_id=b.run_id
    AND lead.session_key=b.lead_session_key AND lead.provider='codex' AND (
      EXISTS(SELECT 1 FROM sessions child WHERE child.run_id=lead.run_id
         AND child.provider=lead.provider AND child.profile=lead.profile AND child.parent_session_key IS NOT NULL
         AND child.host_activity='working' AND child.native_status IS NOT 'not_loaded')
      OR EXISTS(SELECT 1 FROM sessions s JOIN native_async_questions q USING(run_id,session_key)
         WHERE s.run_id=lead.run_id AND s.provider=lead.provider AND s.profile=lead.profile
           AND q.state IN ('pending','submitting','uncertain'))))";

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
    pub(crate) note_id: u64,
    pub(crate) reviewer_id: u64,
}

impl FollowupWorkerStore for Core {
    fn checks_awaiting_idle(&self) -> BoxFuture<'_, Result<Vec<ExecutingCheck>, Error>> {
        Box::pin(async move { self.store().read(|db| idle::checks(db)).await })
    }

    fn observe_check_idle(&self, check: ExecutingCheck) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| settle_idle_batch(tx, check))
                .await
        })
    }

    fn due_checks(&self, limit: u16) -> BoxFuture<'_, Result<Vec<PendingCheck>, Error>> {
        Box::pin(async move {
            if !(1..=16).contains(&limit) {
                return Err(Error::InvalidRequest);
            }
            self.store().read(move |db| due(db, limit)).await
        })
    }

    fn hold_check(
        &self,
        check: PendingCheck,
        reason: &'static str,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| {
                    if hold_batch(tx, &check, parse(reason)?)? {
                        emit(tx, &check.monitor.review, &check.monitor.run)?;
                    }
                    Ok(())
                })
                .await
        })
    }

    fn reserve_check(&self, check: PreparedCheck) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { self.store().write(move |tx| reserve_batch(tx, check)).await })
    }
}

fn due(db: &Connection, limit: u16) -> Result<Vec<PendingCheck>, Error> {
    let slots = free_slots(db)?;
    if slots == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT b.batch_id,b.review_id,b.run_id,b.generation,b.lead_session_key,m.reviewer_id
         FROM followup_batches b JOIN followup_monitors m USING(review_id) JOIN reviews r USING(review_id)
         WHERE b.due_at_ms<=?1 AND {ELIGIBLE} AND {CODEX_CONTEXT_READY}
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
        let lead = lead_for_run(db, &run)?.ok_or(Error::NotFound)?;
        if lead.review_id() != &review || lead.session_key().as_str() != text(row, 4)? {
            continue;
        }
        let (base, disposition_version) = baseline(db, &run)?;
        let members = members(db, &review, &batch_id)?;
        if members.is_empty() {
            continue;
        }
        let authenticated_reviewer = text(row, 5)?.parse().map_err(|_| Error::Internal)?;
        result.push(PendingCheck {
            batch_id,
            lead,
            authenticated_reviewer,
            configured_reviewers: monitored_reviewers(db, authenticated_reviewer)?,
            monitor: MonitoredReview {
                identity: identity_for_review(db, &review)?,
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
                hash: parse(text(row, 1)?)?,
            }),
            stored::<_, i64>(row.get(2)?)?,
        ));
    }
    Ok((None, stored::<_, i64>(0)?))
}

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

pub(crate) fn free_slots(db: &Connection) -> Result<u8, Error> {
    let count: i64 = db.query_row(
        "SELECT count(*) FROM followup_batches WHERE authority_verified=1 AND holds_slot=1",
        [],
        |row| row.get(0),
    )?;
    let cap = preferences(db)?.concurrency;
    Ok(cap.saturating_sub(u8::try_from(count).unwrap_or(u8::MAX)))
}

pub(crate) fn emit(
    tx: &mut WriteTransaction<'_>,
    review: &ReviewId,
    run: &RunId,
) -> Result<(), Error> {
    advance_queue(tx)?;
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
