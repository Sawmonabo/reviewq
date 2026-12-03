//! Subagents: the sessions a lead starts, as its agent reports them or as a poll of the
//! agent discovers them, stored under their lead.

use std::os::unix::ffi::OsStrExt;

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{AgentSessionId, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::fs::AbsolutePath;
use rusqlite::{Connection, OptionalExtension, params};

use crate::Error;
use crate::providers::agents::identity::AgentBinding;
use crate::providers::agents::provider::DiscoveredChildren;
use crate::queue;
use crate::rows::parse;
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::linking::{bytes, ensure_lead};
use crate::sessions::session_state::{
    MetadataUpdate, activity_columns, record_metadata, session_facts,
};
use crate::sqlite::hosts::children::child_session_key;
use crate::transcripts::TranscriptSession;

pub struct ClaudeChild {
    pub generation: String,
    pub sequence: u64,
    pub id: AgentSessionId,
    pub parent: Option<AgentSessionId>,
    pub cwd: AbsolutePath,
    pub activity: super::HostActivity,
    pub metadata: super::SessionMetadata,
}

pub struct ProvenSubagent {
    pub generation: String,
    pub sequence: u64,
    pub binding: AgentBinding,
    pub parent: Option<AgentSessionId>,
    pub source: AbsolutePath,
    pub activity: super::HostActivity,
    pub metadata: super::SessionMetadata,
}

pub(crate) fn record_discovered_subagents(
    db: &Connection,
    parent: &TranscriptSession,
    page: DiscoveredChildren,
) -> Result<Vec<SessionKey>, Error> {
    let parent_key = parent.target.session_key().as_str();
    let run = parent.target.run_id().as_str();
    let owner = parent.binding.identity();
    let profile = bytes(owner.profile());
    let mut updates = Vec::new();
    for child in page.children {
        let native = child.binding.identity();
        if native.provider() != HostProvider::Codex
            || native.profile() != owner.profile()
            || native.native_id() == owner.native_id()
        {
            continue;
        }
        let id = native.native_id().as_str();
        let session_key = child_session_key(profile, id);
        let cwd = bytes(child.binding.cwd());
        let (phase, questions) = activity_columns(child.activity);
        let source = child.source.as_ref().map(bytes);
        let facts = session_facts(HostProvider::Codex);
        let changed = db.execute(
            "INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,source_path,
               state,questions_pending,parent_session_key,delivery,reports_presence,run_activity_holds_messages)
             VALUES(?1,?2,'codex',?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(provider,agent_home,agent_id) DO UPDATE SET
               source_path=coalesce(excluded.source_path,sessions.source_path)
             WHERE sessions.run_id=excluded.run_id AND sessions.parent_session_key=excluded.parent_session_key
               AND sessions.cwd=excluded.cwd
               AND coalesce(excluded.source_path,sessions.source_path) IS DISTINCT FROM sessions.source_path
             ON CONFLICT(session_key) DO NOTHING",
            params![session_key, run, profile, id, cwd, source, phase, questions, parent_key,
                facts.delivery, facts.reports_presence, facts.run_activity_holds_messages],
        )? != 0;
        if !changed {
            continue;
        }
        let bound = db
            .query_row(
                "SELECT session_key FROM sessions WHERE run_id=?1 AND provider='codex'
               AND agent_home=?2 AND agent_id=?3 AND cwd=?4 AND parent_session_key=?5",
                params![run, profile, id, cwd, parent_key],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(key) = bound {
            record_metadata(db, &key, &child.metadata, MetadataUpdate::Partial)?;
            updates.push(parse(&key)?);
        }
    }
    let next = page.next.as_ref().map(|next| next.cursor.as_str());
    let archived = page.next.as_ref().map(|next| next.archived);
    db.execute(
        "UPDATE sessions SET child_scan_cursor=?2,child_scan_archived=?3 WHERE session_key=?1
           AND (child_scan_cursor,child_scan_archived) IS DISTINCT FROM (?2,?3)",
        params![parent_key, next, archived],
    )?;
    Ok(updates)
}

pub(in crate::sessions) fn record_reported_subagent(
    tx: &mut WriteTransaction<'_>,
    lead: LeadTarget,
    child: ProvenSubagent,
) -> Result<(), Error> {
    let db = &**tx;
    ensure_lead(db, &lead)?;
    let root = lead.binding().identity();
    let native = child.binding.identity();
    if root.profile() != native.profile()
        || root.provider() != native.provider()
        || native.native_id() == root.native_id()
    {
        return Err(Error::Forbidden);
    }
    let profile = root.profile().as_path().as_os_str().as_bytes();
    let run = lead.run_id().as_str();
    let parent = if let Some(parent) = child.parent {
        db.query_row(
            "SELECT session_key FROM sessions WHERE run_id=?1 AND provider='claude' AND agent_home=?2 AND agent_id=?3",
            params![run,profile,parent.as_str()], |row| row.get::<_, String>(0),
        ).optional()?.ok_or(Error::NotFound)?
    } else {
        lead.session_key().to_string()
    };
    let live: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_presence WHERE session_key=?1 AND generation=?2 AND reviewq_presence_live(seen_at_ms))",
        params![lead.session_key().as_str(), child.generation],
        |row| row.get(0),
    )?;
    let sequence = i64::try_from(child.sequence).map_err(|_| Error::InvalidRequest)?;
    if !live || sequence <= 0 {
        return Err(Error::StaleRevision);
    }
    let (phase, _) = activity_columns(Some(child.activity));
    let id = native.native_id().as_str();
    let cwd = child.binding.cwd().as_path().as_os_str().as_bytes();
    let source = child.source.as_path().as_os_str().as_bytes();
    let key = format!("claude:{}:{id}", root.native_id());
    if key == parent {
        return Err(Error::Conflict);
    }
    let facts = session_facts(HostProvider::Claude);
    let changed = db.execute(
        "INSERT INTO sessions(session_key,run_id,provider,agent_home,agent_id,cwd,source_path,state,parent_session_key,
           delivery,reports_presence,run_activity_holds_messages)
         VALUES(?1,?2,'claude',?3,?4,?5,?6,?7,?8,?11,?12,?13)
         ON CONFLICT(provider,agent_home,agent_id) DO UPDATE SET state=excluded.state
         WHERE sessions.run_id=excluded.run_id AND sessions.parent_session_key=excluded.parent_session_key
           AND sessions.cwd=excluded.cwd AND sessions.source_path=excluded.source_path
           AND (sessions.state IS DISTINCT FROM excluded.state OR NOT EXISTS (
                SELECT 1 FROM session_subagents c WHERE c.session_key=sessions.session_key
                  AND c.generation=?9
           ))
           AND NOT EXISTS (
                SELECT 1 FROM session_subagents c WHERE c.session_key=sessions.session_key
                  AND c.generation=?9 AND c.sequence>=?10
           )",
        params![key,run,profile,id,cwd,source,phase,parent,child.generation,sequence,
            facts.delivery,facts.reports_presence,facts.run_activity_holds_messages],
    )?;
    let bound = db.query_row(
        "SELECT session_key FROM sessions WHERE run_id=?1 AND provider='claude' AND agent_home=?2 AND agent_id=?3
           AND cwd=?4 AND source_path=?5 AND parent_session_key=?6",
        params![run,profile,id,cwd,source,parent], |row| row.get::<_,String>(0),
    ).optional()?.ok_or(Error::Conflict)?;
    let accepted = db.execute(
        "INSERT INTO session_subagents(session_key,generation,sequence) VALUES(?1,?2,?3)
         ON CONFLICT(session_key) DO UPDATE SET generation=excluded.generation,sequence=excluded.sequence
         WHERE generation<>excluded.generation OR sequence<excluded.sequence",
        params![bound, child.generation, sequence],
    )?;
    let metadata_changed =
        accepted != 0 && record_metadata(db, &bound, &child.metadata, MetadataUpdate::Partial)?;
    if changed != 0 {
        queue::advance(db)?;
    }
    if changed != 0 || metadata_changed {
        let child = parse(&bound)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Queue,
                ResourceKey::Run(Some(lead.run_id().clone())),
                ResourceKey::Session(Some(child)),
            ],
        )?;
    }
    Ok(())
}
