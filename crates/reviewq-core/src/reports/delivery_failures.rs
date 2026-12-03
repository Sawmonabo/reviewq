//! Delivery failures: one unresolved row per run, pass and kind, with its notification, until
//! a publish resolves it.

use reviewq_protocol::api::notifications::NotificationSource;
use reviewq_protocol::api::reports::FailureKind;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{NotificationId, ReviewId, RunId, TurnId};
use reviewq_protocol::labelled;
use rusqlite::{Connection, params};

use crate::Error;
use crate::notifications::Observation;
use crate::notifications::record_notification;
use crate::providers::agents::identity::LeadTarget;
use crate::reports::{PassId, ReportNotice};
use crate::rows::{parse, text};

labelled!(
    /// Whether a delivery failure still stands, as its row stores it. A publish resolves it.
    ReportFailureState {
        Unresolved => "unresolved",
        Resolved => "resolved",
    }
);

/// What recording a failure did.
pub(crate) enum Noted {
    /// The unresolved failure of its run, pass and kind was updated in place.
    Repeated,
    /// A new failure, with the notification it raised; `None` when it is stored resolved
    /// because its pass is already closed.
    First(Option<NotificationId>),
}

/// A delivery failure, recorded once per run, pass and kind: `unfinished_review` for a pass
/// found unfinished by settling, `closing_refused` for a refused closing call and its pass if
/// one is open, `update_failed` for an update of a run with no pass.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FailureRecord {
    pub run: RunId,
    pub pass: Option<PassId>,
    pub kind: FailureKind,
    /// Shown with the failed delivery: 1–2,048 bytes.
    pub reason: String,
    /// The run's draft sequence the failure was found at. Settling leaves out a run whose
    /// unresolved failure carries the current sequence.
    pub sequence: Revision,
    /// The agent's turn of a refused closing call, when the host named it. `None` for a
    /// failure found by settling, which belongs to no call.
    pub turn: Option<TurnId>,
}

/// Records `failure` for `lead`'s run once per run, pass and kind. A repeat updates the
/// reason, sequence and turn in place; a failure whose pass is closed is stored resolved and
/// raises nothing.
pub(crate) fn note(
    db: &Connection,
    lead: &LeadTarget,
    failure: &FailureRecord,
    time: i64,
) -> Result<Noted, Error> {
    let run = failure.run.as_str();
    let pass = failure.pass.map(|pass| pass.get());
    let kind = failure.kind.as_str();
    let turn = failure.turn.as_ref().map(|turn| turn.as_str());
    let sequence = failure.sequence.as_sqlite_integer();
    let repeated = db
        .prepare_cached(
            "UPDATE report_delivery_failures SET reason=?4, draft_sequence=?5,
               agent_turn_id=coalesce(?6, agent_turn_id), updated_at_ms=max(updated_at_ms, ?7)
             WHERE run_id=?1 AND coalesce(pass_id, 0)=coalesce(?2, 0) AND kind=?3
               AND state='unresolved'",
        )?
        .execute(params![
            run,
            pass,
            kind,
            failure.reason,
            sequence,
            turn,
            time
        ])?;
    if repeated != 0 {
        return Ok(Noted::Repeated);
    }
    let closed: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM review_passes WHERE pass_id=?1 AND state='closed')",
        )?
        .query_row([pass], |row| row.get(0))?;
    let notification = if closed {
        None
    } else {
        let notice = ReportNotice::Failed;
        let occurrence = notice.occurrence("");
        record_notification(
            db,
            Observation {
                source: NotificationSource::Report,
                provider: None,
                occurrence_id: occurrence.clone(),
                kind: notice.kind(),
                review: lead.review_id().clone(),
                run: Some(lead.run_id().clone()),
                session: Some(lead.session_key().clone()),
                event_ref: Some(occurrence),
                label: notice.label().to_owned(),
                occurred_at_ms: time,
                desktop_episode: None,
            },
        )?
    };
    db.prepare_cached(
        "INSERT INTO report_delivery_failures(notification_id, run_id, pass_id, kind, agent_turn_id,
           reason, draft_sequence, occurred_at_ms, updated_at_ms, state)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
    )?
    .execute(params![
        notification.as_ref().map(|id| id.as_str()),
        run,
        pass,
        kind,
        turn,
        failure.reason,
        sequence,
        time,
        if closed {
            ReportFailureState::Resolved
        } else {
            ReportFailureState::Unresolved
        }
        .as_str()
    ])?;
    Ok(Noted::First(notification))
}

/// Resolves every unresolved failure on `run` once a publish recorded or kept a version, and
/// returns the notifications those failures raised. The failure rows are kept.
pub(crate) fn resolve(db: &Connection, run: &str) -> Result<Vec<NotificationId>, Error> {
    let mut statement = db.prepare_cached(
        "UPDATE report_delivery_failures SET state='resolved'
         WHERE run_id=?1 AND state='unresolved' RETURNING notification_id",
    )?;
    let mut rows = statement.query([run])?;
    let mut raised = Vec::new();
    while let Some(row) = rows.next()? {
        raised.push(parse(text(row, 0)?)?);
    }
    Ok(raised)
}

/// The notifications raised by unresolved failures on `review`'s runs: on every run, or with
/// `before`, on the runs that started before that run.
pub(crate) fn unresolved_alerts(
    db: &Connection,
    review: &ReviewId,
    before: Option<&str>,
) -> Result<Vec<NotificationId>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT f.notification_id FROM report_delivery_failures f JOIN runs r USING(run_id)
         WHERE r.review_id=?1 AND f.state='unresolved' AND f.notification_id IS NOT NULL
           AND (?2 IS NULL OR (r.started_at_ms, r.run_id)
                < (SELECT b.started_at_ms, b.run_id FROM runs b WHERE b.run_id=?2))",
    )?;
    let mut rows = statement.query(params![review.as_str(), before])?;
    let mut alerts = Vec::new();
    while let Some(row) = rows.next()? {
        alerts.push(parse(text(row, 0)?)?);
    }
    Ok(alerts)
}
