//! Codex's stop hook report: the stop check's Codex condition and write, and the read of
//! whether the hook has ever reported.

use rusqlite::Connection;

use crate::Error;
use crate::sessions::HookSession;

/// Whether a stop request must be answered in a write to store that Codex's stop hook
/// reported: a Codex request while no report is stored yet.
pub(crate) fn codex_report_pending(db: &Connection, session: &HookSession) -> Result<bool, Error> {
    Ok(matches!(session, HookSession::Codex(_)) && !stop_hook_reported(db)?)
}

/// Stores, for a Codex stop request, that Codex's stop hook reported.
pub(crate) fn record_codex_report(db: &Connection, session: &HookSession) -> Result<(), Error> {
    if matches!(session, HookSession::Codex(_)) {
        db.prepare_cached(
            "INSERT INTO codex_stop_hook_reported(singleton) VALUES(1) ON CONFLICT DO NOTHING",
        )?
        .execute([])?;
    }
    Ok(())
}

/// Whether Codex's stop hook has ever reported on this installation.
pub(crate) fn stop_hook_reported(db: &Connection) -> Result<bool, Error> {
    Ok(db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM codex_stop_hook_reported)")?
        .query_row([], |row| row.get(0))?)
}
