//! The callbacks an agent's code makes into sessions: the lead of a session, a reported
//! subagent, and the launch a new session belongs to.

use std::os::unix::ffi::OsStrExt;

use futures_util::future::BoxFuture;
use reviewq_utils::clock::unix_millis;
use rusqlite::params;

use crate::providers::agents::services::SessionCallbacks;
use crate::sessions::identity::LeadTarget;
use crate::sessions::subagents::record_reported_subagent;
use crate::{Core, Error};

impl SessionCallbacks for Core {
    fn pending_claude_launch(
        &self,
        context: crate::sessions::ClaudeContext,
    ) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move {
            self.store().read(move |db| {
                let profile = context.profile.as_path().as_os_str().as_bytes();
                let reserved_profile = serde_json::to_string(profile).map_err(|_| Error::Internal)?;
                // The provisional hint only drives the companion's bounded startup retries.
                // Linkage still requires the exact registered native identity and transcript.
                Ok(db.query_row(
                    "SELECT EXISTS(
                       SELECT 1 FROM launch_attempts l JOIN reviews r USING(review_id)
                       JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
                       WHERE l.provider='claude' AND l.checkout=?2 AND l.created_at_ms>?3
                         AND l.native_id=?1 AND l.profile=?4 AND l.state IN ('pending','confirmed','uncertain')
                       UNION ALL
                       SELECT 1 FROM launch_attempts l JOIN reviews r USING(review_id)
                       JOIN settings_projects p ON p.origin=r.origin AND p.project_id=r.project_id
                       JOIN settings_repositories b ON b.project_id=r.project_id AND b.checkout=l.checkout AND b.common_dir=l.common_dir
                       WHERE l.provider='claude' AND l.checkout=?2 AND l.created_at_ms>?3
                         AND l.native_id IS NULL AND l.state='pending'
                         AND json_extract(l.invocation,'$.claude.profile')=?5)",
                    params![
                        context.session_id.as_str(),
                        context.cwd.as_path().as_os_str().as_bytes(),
                        unix_millis().ok_or(Error::Internal)?.saturating_sub(30_000),
                        profile,
                        reserved_profile,
                    ],
                    |row| row.get(0),
                )?)
            })
            .await
        })
    }

    fn record_claude_child(
        &self,
        lead: LeadTarget,
        child: crate::sessions::ProvenSubagent,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record_reported_subagent(tx, lead, child))
                .await
        })
    }
}
