//! The frontier: for each source of attention on a review, the newest item the page showed.
//! Saving a checkpoint marks everything up to it handled and nothing after it.

use reviewq_protocol::ids::ReviewId;
use rusqlite::{Connection, Row, params};

use super::{FollowupFrontier, Frontier, ObservedAttention, ReportFrontier, SessionFrontier};
use crate::Error;
use crate::queue::RunSummary;
use crate::rows::{parse, text};

/// What the review page shows as waiting: the Git hosting notifications and the agent sessions'
/// notifications not yet handled, each run's unhandled report, and the follow-up results not
/// yet handled.
pub(crate) fn capture_frontier(
    db: &Connection,
    review: &ReviewId,
    visible_runs: &[RunSummary],
) -> Result<Frontier, Error> {
    let mut source = db.prepare_cached(
        "SELECT ordinal, notification_id, kind, label FROM unhandled_source_attention
         WHERE review_id=?1 ORDER BY ordinal LIMIT 20",
    )?;
    let mut source_rows = source.query([review.as_str()])?;
    let mut frontier = Frontier::default();
    while let Some(row) = source_rows.next()? {
        frontier.source.push(attention(row)?);
    }
    let mut reports = db.prepare_cached(
        "SELECT receipt_id, attention_receipt_id FROM unhandled_reports
         WHERE run_id=?1 AND review_id=?2",
    )?;
    let mut sessions = db.prepare_cached(
        "SELECT ordinal, notification_id, kind, label FROM notifications n
         WHERE n.review_id=?1 AND n.run_id=?2 AND n.session_key=?3
            AND n.source='agent'
            AND n.provider=(SELECT s.provider FROM sessions s WHERE s.run_id=?2 AND s.session_key=?3)
            AND n.ordinal>coalesce((
                SELECT ordinal FROM review_handled_sessions h
                WHERE h.review_id=?1 AND h.run_id=?2 AND h.session_key=?3
            ), 0)
         ORDER BY n.ordinal LIMIT 3",
    )?;
    for run in visible_runs {
        let mut report = reports.query(params![run.run_id.as_str(), review.as_str()])?;
        if let Some(row) = report.next()? {
            frontier.reports.push(ReportFrontier {
                run: run.run_id.clone(),
                receipt: parse(text(row, 0)?)?,
                attention: parse(text(row, 1)?)?,
            });
        }
        let mut rows = sessions.query(params![
            review.as_str(),
            run.run_id.as_str(),
            run.lead_session_key.as_str()
        ])?;
        while let Some(row) = rows.next()? {
            frontier.sessions.push(SessionFrontier {
                run: run.run_id.clone(),
                session: run.lead_session_key.clone(),
                event: attention(row)?,
            });
        }
    }
    let mut followups = db.prepare_cached(
        "SELECT ordinal, run_id, batch_id, receipt_id, completed_at_ms
         FROM pending_followup_results WHERE review_id=?1 ORDER BY ordinal LIMIT 20",
    )?;
    let mut rows = followups.query([review.as_str()])?;
    while let Some(row) = rows.next()? {
        frontier.followups.push(FollowupFrontier {
            ordinal: row.get(0)?,
            run: parse(text(row, 1)?)?,
            batch_id: row.get(2)?,
            receipt: row
                .get::<_, Option<String>>(3)?
                .as_deref()
                .map(parse)
                .transpose()?,
            completed_at_ms: row.get(4)?,
        });
    }
    Ok(frontier)
}

/// Marks handled everything up to the frontier: the newest Git hosting notification it holds,
/// its reports, its sessions' newest notification and its follow-up results.
pub(crate) fn mark_handled(
    db: &Connection,
    review: &ReviewId,
    frontier: Frontier,
) -> Result<(), Error> {
    if let Some(ordinal) = frontier.source.last().map(|event| event.ordinal) {
        db.execute(
            "INSERT INTO review_handled_frontiers(review_id, source_ordinal) VALUES(?1, ?2)
             ON CONFLICT(review_id) DO UPDATE SET source_ordinal=max(coalesce(source_ordinal, 0), excluded.source_ordinal)",
            params![review.as_str(), ordinal],
        )?;
    }
    for report in frontier.reports {
        db.prepare_cached(
            "INSERT INTO review_handled_reports(review_id, run_id, attention_receipt_id) VALUES(?1, ?2, ?3)
             ON CONFLICT DO NOTHING",
        )?.execute(params![review.as_str(), report.run.as_str(), report.attention.as_str()])?;
    }
    for session in frontier.sessions {
        db.prepare_cached(
            "INSERT INTO review_handled_sessions(review_id, run_id, session_key, ordinal)
             VALUES(?1, ?2, ?3, ?4) ON CONFLICT(review_id, run_id, session_key) DO UPDATE
             SET ordinal=max(ordinal, excluded.ordinal)",
        )?
        .execute(params![
            review.as_str(),
            session.run.as_str(),
            session.session.as_str(),
            session.event.ordinal
        ])?;
    }
    for followup in frontier.followups {
        db.prepare_cached(
            "INSERT INTO review_handled_followup_results(result_ordinal)
             SELECT ordinal FROM followup_results
             WHERE ordinal=?1 AND review_id=?2 AND run_id=?3 AND batch_id=?4 AND receipt_id IS ?5
             ON CONFLICT DO NOTHING",
        )?
        .execute(params![
            followup.ordinal,
            review.as_str(),
            followup.run.as_str(),
            followup.batch_id,
            followup.receipt.as_ref().map(|id| id.as_str())
        ])?;
    }
    Ok(())
}

fn attention(row: &Row<'_>) -> Result<ObservedAttention, Error> {
    Ok(ObservedAttention {
        ordinal: row.get(0)?,
        id: parse(text(row, 1)?)?,
        kind: parse(text(row, 2)?)?,
        label: row.get(3)?,
    })
}
