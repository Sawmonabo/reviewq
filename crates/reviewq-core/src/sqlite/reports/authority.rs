//! Who may write a run's report: the configured project, and the run's lead.

use reviewq_protocol::ids::{ReportHash, SessionKey};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::Error;
use crate::hosts::identity::LeadTarget;
use crate::providers::git_hosting::MrIdentity;
use crate::reports::ReportAuthority;
use crate::rows::parse;
use crate::sqlite::queue::lead_for_run;

/// Hashes the configured project, its GitLab principal and its checkout, or `None` when the
/// project is not configured. A changed hash means the report's authority changed.
pub(crate) fn for_project(
    db: &Connection,
    mr: &MrIdentity,
) -> Result<Option<ReportAuthority>, Error> {
    let material: Option<String> = db.query_row(
        "SELECT json_array(p.origin, p.project_id, s.origin, s.identity_id, hex(r.checkout), hex(r.common_dir))
         FROM settings_projects p
         LEFT JOIN connections s ON s.kind='git_hosting'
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
pub(crate) fn run_lead(db: &Connection, session: &SessionKey) -> Result<LeadTarget, Error> {
    let run = db
        .query_row(
            "SELECT r.run_id FROM sessions s
             JOIN runs r ON r.run_id=s.run_id AND r.lead_session_key=s.session_key
             WHERE s.session_key=?1",
            [session.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let lead = lead_for_run(db, &parse(&run)?)?.ok_or(Error::NotFound)?;
    if lead.session_key() != session {
        return Err(Error::NotFound);
    }
    Ok(lead)
}
