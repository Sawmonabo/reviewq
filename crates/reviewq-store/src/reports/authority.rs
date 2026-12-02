//! Who may write a run's report: the configured project, and the run's lead.

use reviewq_app::access::AppError;
use reviewq_app::git_hosting::MrIdentity;
use reviewq_app::hosts::identity::LeadTarget;
use reviewq_app::reports::ReportAuthority;
use reviewq_protocol::ids::{ReportHash, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::StoreError;
use crate::queue::{lead_for_run, parse};

/// Hashes the configured project, its GitLab principal and its checkout, or `None` when the
/// project is not configured. A changed hash means the report's authority changed.
pub(crate) fn for_project(
    db: &Connection,
    mr: &MrIdentity,
) -> Result<Option<ReportAuthority>, StoreError> {
    let material: Option<String> = db.query_row(
        "SELECT json_array(p.origin, p.project_id, s.origin, s.identity_id, hex(r.checkout), hex(r.common_dir))
         FROM configured_projects p
         LEFT JOIN settings s ON s.provider='gitlab'
         LEFT JOIN settings_repositories r USING(project_id)
         WHERE p.origin=?1 AND p.project_id=?2",
        params![mr.origin().as_str(), mr.project_id().as_sqlite_integer()],
        |row| row.get(0),
    ).optional()?;
    Ok(
        material
            .map(|value| ReportAuthority(ReportHash::from_sha256(Sha256::digest(value).into()))),
    )
}

/// The lead of the run whose registered lead session is `session`, or `NotFound`.
pub(crate) fn run_lead(db: &Connection, session: &SessionKey) -> Result<LeadTarget, StoreError> {
    let run = db
        .query_row(
            "SELECT r.run_id FROM sessions s
             JOIN runs r ON r.run_id=s.run_id AND r.lead_session_key=s.session_key
             WHERE s.session_key=?1",
            [session.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(AppError::NotFound)?;
    let lead = lead_for_run(db, &parse(&run)?)?.ok_or(AppError::NotFound)?;
    if lead.session_key() != session {
        return Err(AppError::NotFound.into());
    }
    Ok(lead)
}
