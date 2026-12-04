//! What Claude Code's plugin reports of a session, in its own table `claude_plugin_sessions`:
//! the proof each generation registers, the process hosting it, its permission prompt and
//! whether its latest prompt was typed. Each write runs inside the neutral write core makes of
//! the same report, so both commit or neither does.

use std::collections::BTreeMap;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::providers::agents::identity::LeadTarget;
use reviewq_core::providers::agents::provider::{HostExpiry, HostProof, RequestProof};
use reviewq_core::providers::agents::routes::HeaderMap;
use reviewq_core::providers::agents::services::{AgentStore, Presence};
use reviewq_core::sessions::interrupt::StopReport;
use reviewq_core::sessions::readiness::ReadyWorkflow;
use reviewq_core::sessions::{
    AgentPresence, AgentWrite, PermissionChange, PermissionPresence, PresenceCheck,
    PresenceGeneration, PresenceReport, PresenceRow, PresenceSteps, SessionActivity,
    StoredPresence, StoredReport, TurnResult, ensure_lead, fresh, proof_facts, stored_presence,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::transcripts::session;
use reviewq_protocol::ids::{InputId, ReportHash, SessionKey, TurnId};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::routes::session_proof;

pub(crate) use host::ClaudeHost;

mod host;
#[cfg(test)]
mod tests;

/// What the plugin answers a question with: each prompt and its answer.
pub(crate) type ClaudeQuestionAnswers = BTreeMap<String, String>;

/// One heartbeat of the plugin: the presence core stores, and what Claude stores of it.
pub(crate) struct ClaudeReport {
    pub(crate) generation: String,
    pub(crate) sequence: u64,
    pub(crate) activity: Option<SessionActivity>,
    pub(crate) turn: Option<TurnId>,
    pub(crate) step: Option<u64>,
    pub(crate) question_id: Option<InputId>,
    pub(crate) latest_prompt: Option<InputId>,
    pub(crate) latest_prompt_turn: Option<TurnId>,
    pub(crate) latest_prompt_manual: bool,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    /// The process hosting the session, as the heartbeat helper named its parent.
    pub(crate) host: Option<ClaudeHost>,
    /// The SHA-256 of the companion proof the report carried, which its generation's first
    /// report registers and every later report and plugin request must match.
    pub(crate) proof: [u8; 32],
    /// The plugin's report on a stop it was named.
    pub(crate) stop: Option<StopReport>,
}

impl ClaudeReport {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.generation.len() != 32
            || !self
                .generation
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || self.sequence == 0
            || self.sequence > 9_007_199_254_740_991
            || (self.latest_prompt_manual && self.latest_prompt_turn.is_none())
            || self
                .model
                .as_ref()
                .is_some_and(|value| !setting(value, 128))
            || self
                .effort
                .as_ref()
                .is_some_and(|value| !setting(value, 64))
            || self.host.as_ref().is_some_and(|host| !host.is_valid())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(())
    }

    /// The presence core stores of the report of `session`, and Claude's own steps of it.
    pub(crate) fn into_steps(self, session: &SessionKey) -> (PresenceReport, PresenceSteps) {
        let key = session.as_str().to_owned();
        let turn = self.turn.as_ref().map(|value| value.as_str().to_owned());
        let step = self.step.map(|value| value as i64);
        let (check, proof, names_turn) = (key.clone(), self.proof, turn.is_some());
        let generation = self.generation.clone();
        let (host, manual) = (self.host, self.latest_prompt_manual);
        let steps = PresenceSteps {
            check: Box::new(move |tx, stored| checked(tx, &check, stored, names_turn, &proof)),
            write: Box::new(move |tx, stored| {
                let write = PluginWrite {
                    key: &key,
                    proof: &proof,
                    host: host.as_ref(),
                    manual,
                    turn: turn.as_deref(),
                    step,
                    generation: &generation,
                };
                write.run(tx, stored)
            }),
        };
        let report = PresenceReport {
            generation: self.generation,
            sequence: self.sequence,
            activity: self.activity,
            turn: self.turn,
            step: self.step,
            question_id: self.question_id,
            latest_prompt: self.latest_prompt,
            latest_prompt_turn: self.latest_prompt_turn,
            model: self.model,
            effort: self.effort,
            stop: self.stop,
        };
        (report, steps)
    }
}

/// What a Claude lead's readiness reads: its session, the turn it runs, whether it is idle,
/// the request its running turn answers and the settings of its last turn.
pub(crate) struct ClaudeWorkflowContext {
    pub(crate) session: TranscriptSession,
    pub(crate) active_turn: Option<TurnId>,
    pub(crate) idle: bool,
    pub(crate) request: Option<InputId>,
    pub(crate) ready: Option<ReadyWorkflow>,
    pub(crate) terminal: Option<TurnResult>,
}

/// The end of the presences Claude's plugin reported. It holds nothing.
pub(crate) struct ClaudeExpiry;

impl HostExpiry for ClaudeExpiry {
    /// Reads the trusted host of each of `not_gone` from Claude Code's own rows, in one read,
    /// and ends the presence of each host proven dead.
    fn end_dead_hosts<'a>(
        &'a self,
        not_gone: Vec<PresenceGeneration>,
        store: &'a AgentStore,
        presence: &'a dyn Presence,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let keys: Vec<&str> = not_gone.iter().map(|open| open.session.as_str()).collect();
            let keys = serde_json::to_string(&keys).map_err(|_| Error::Internal)?;
            let dead = store
                .read(move |db| {
                    let mut statement = db.prepare_cached(&format!(
                        "SELECT c.session_key, {} FROM claude_plugin_sessions c
                         WHERE c.trust_state='trusted'
                           AND c.session_key IN (SELECT value FROM json_each(?1))",
                        host::COLUMNS
                    ))?;
                    let rows = statement.query_map([keys], |row| {
                        Ok((row.get::<_, String>(0)?, host::trusted(row, 1)?))
                    })?;
                    let mut dead = Vec::new();
                    for row in rows {
                        let (session, host) = row?;
                        if host.is_some_and(|host| host.is_dead()) {
                            dead.push(session);
                        }
                    }
                    Ok(dead)
                })
                .await?;
            for open in not_gone {
                if dead.iter().any(|session| session == open.session.as_str()) {
                    presence.end(open).await?;
                }
            }
            Ok(())
        })
    }

    /// Reads the trusted host of each of `sessions` in one read; a session with none proves
    /// nothing.
    fn hosts<'a>(
        &'a self,
        sessions: Vec<SessionKey>,
        store: &'a AgentStore,
    ) -> BoxFuture<'a, Result<Vec<HostProof>, Error>> {
        Box::pin(async move {
            let keys: Vec<&str> = sessions.iter().map(SessionKey::as_str).collect();
            let keys = serde_json::to_string(&keys).map_err(|_| Error::Internal)?;
            let hosts = store
                .read(move |db| {
                    let mut statement = db.prepare_cached(&format!(
                        "SELECT c.session_key, {} FROM claude_plugin_sessions c
                         WHERE c.session_key IN (SELECT value FROM json_each(?1))",
                        host::COLUMNS
                    ))?;
                    let rows = statement.query_map([keys], |row| {
                        Ok((row.get::<_, String>(0)?, host::trusted(row, 1)?))
                    })?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await?;
            Ok(sessions
                .iter()
                .map(|session| {
                    hosts
                        .iter()
                        .find(|(key, _)| key == session.as_str())
                        .and_then(|(_, host)| host.as_ref())
                        .map_or(HostProof::Unknown, ClaudeHost::proof)
                })
                .collect())
        })
    }
}

/// The report's own columns, written after core stored the presence.
struct PluginWrite<'a> {
    key: &'a str,
    proof: &'a [u8; 32],
    host: Option<&'a ClaudeHost>,
    manual: bool,
    turn: Option<&'a str>,
    step: Option<i64>,
    generation: &'a str,
}

impl PluginWrite<'_> {
    /// The plugin's own columns. The permission prompt stays bound only to the same generation
    /// and turn at a step not past it, unless this report binds the one stored unbound.
    fn run(self, db: &Connection, stored: StoredReport) -> Result<AgentPresence, Error> {
        let StoredReport { check, seen_at_ms } = stored;
        let (generation, stored_turn) = check
            .stored
            .map_or((None, None), |row| (Some(row.generation), row.turn_id));
        let (host_pid, host_start, host_boot, host_namespace) = host::params(self.host);
        let (pending, blocked): (bool, bool) = db
            .prepare_cached(&format!(
        "INSERT INTO claude_plugin_sessions(session_key,proof_sha256,host_pid,host_start,host_boot,
           host_namespace,host_since_ms,latest_prompt_manual)
         VALUES(?1,?2,?3,?4,?5,?6,CASE WHEN ?3 IS NULL THEN NULL ELSE ?7 END,?8)
         ON CONFLICT(session_key) DO UPDATE SET
            {},
            proof_sha256=excluded.proof_sha256,
            permission_turn_id=CASE
              WHEN ?9 THEN ?10
              WHEN ?12=?14 AND ?13 IS ?10 AND coalesce(?11,-1)<=coalesce(permission_step,-1)
              THEN permission_turn_id ELSE NULL END,
            permission_step=CASE WHEN ?9 THEN ?11 ELSE permission_step END,
            permission_unbound=0,
            latest_prompt_manual=excluded.latest_prompt_manual
         RETURNING permission_turn_id IS NOT NULL OR permission_unbound=1,
           coalesce(permission_turn_id=?10,0)", host::upsert()))?
            .query_row(
                params![
                    self.key,
                    self.proof.as_slice(),
                    host_pid,
                    host_start,
                    host_boot,
                    host_namespace,
                    seen_at_ms,
                    self.manual,
                    check.binds_permission,
                    self.turn,
                    self.step,
                    generation,
                    stored_turn,
                    self.generation
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
        Ok(AgentPresence {
            permission_pending: pending,
            blocked,
        })
    }
}

/// The check of the proof the plugin's module made with its generation and keeps only in
/// memory. Every request of the module carries it but the registration, the link and the
/// heartbeat, which registers and matches the proof itself. The plugin's command hooks run
/// outside the module and carry none.
pub(crate) struct PluginProof(AgentStore);

impl PluginProof {
    pub(crate) fn new(store: AgentStore) -> Self {
        Self(store)
    }

    /// Admits a request that only the module can make for `session`: one carrying the proof
    /// its generation registered with its first heartbeat.
    pub(crate) async fn require(
        &self,
        headers: &HeaderMap,
        session: &SessionKey,
    ) -> Result<(), Error> {
        let proof = session_proof(headers)?;
        prove(&self.0, session.clone(), proof, false).await
    }

    /// Admits a link of the session `binding` names: while its module is live or unknown,
    /// only a link carrying that module's proof, so another process cannot move the session to
    /// another review. A session whose module is gone, or that has none yet, links as it is.
    pub(crate) async fn require_to_link(
        &self,
        headers: &HeaderMap,
        binding: &AgentBinding,
    ) -> Result<(), Error> {
        let identity = binding.identity();
        let session = DESCRIPTOR
            .session_key(identity.agent_session_id())
            .map_err(|_| Error::InvalidRequest)?;
        let proof = session_proof(headers)?;
        prove(&self.0, session, proof, true).await
    }
}

impl RequestProof for PluginProof {
    fn check<'a>(
        &'a self,
        session: &'a SessionKey,
        headers: &'a HeaderMap,
    ) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(self.require(headers, session))
    }
}

/// Whether `proof` is the one `session`'s stored generation registered, or the session may go
/// without one: before its first report, or once its presence is gone when `admit_gone`.
/// `Unauthorized` otherwise. A matching proof is admitted on Claude Code's own row alone;
/// otherwise what sessions holds of the session decides, in the same read.
pub(crate) async fn prove(
    store: &AgentStore,
    session: SessionKey,
    proof: Option<[u8; 32]>,
    admit_gone: bool,
) -> Result<(), Error> {
    store
        .read(move |db| {
            let stored: Option<Vec<u8>> = db
                .prepare_cached(
                    "SELECT proof_sha256 FROM claude_plugin_sessions WHERE session_key=?1",
                )?
                .query_row([session.as_str()], |row| row.get(0))
                .optional()?;
            if stored
                .as_ref()
                .is_some_and(|stored| proof.is_some_and(|proof| *stored == proof))
            {
                return Ok(());
            }
            let facts = proof_facts(db, &session)?;
            match stored {
                Some(_) if admit_gone && facts.gone == Some(true) => Ok(()),
                None if admit_gone || !facts.known => Ok(()),
                _ => Err(Error::Unauthorized),
            }
        })
        .await
}

/// Stores a permission prompt the plugin reports in `session`: unbound while its presence is
/// unknown, else bound to the running turn at its step, unless that turn ended.
pub(crate) fn permission(session: &SessionKey) -> AgentWrite<PermissionChange, PermissionPresence> {
    let key = session.as_str().to_owned();
    Box::new(move |tx, presence| {
        let db: &Connection = tx;
        if !presence.live {
            let changed = db.execute(
            "UPDATE claude_plugin_sessions SET permission_unbound=1 WHERE session_key=?1 AND permission_unbound=0",
            [&key],
        )?;
            return Ok(if changed != 0 {
                PermissionChange::Unbound
            } else {
                PermissionChange::None
            });
        }
        let active = presence.running_turn.ok_or(Error::Unavailable)?;
        if presence.running_turn_ended {
            return Ok(PermissionChange::None);
        }
        let changed = db.execute(
            "UPDATE claude_plugin_sessions SET permission_turn_id=?2, permission_step=?3,
                   permission_unbound=0
                 WHERE session_key=?1 AND permission_turn_id IS NOT ?2",
            params![key, active, presence.turn_step],
        )?;
        Ok(if changed != 0 {
            PermissionChange::Bound
        } else {
            PermissionChange::None
        })
    })
}

/// Clears `session`'s permission prompt, bound or not, as its turn ends.
pub(crate) fn turn_ended(session: &SessionKey) -> AgentWrite<()> {
    let key = session.as_str().to_owned();
    Box::new(move |tx, ()| {
        let db: &Connection = tx;
        db.execute(
            "UPDATE claude_plugin_sessions SET permission_turn_id=NULL, permission_unbound=0
         WHERE session_key=?1 AND (permission_turn_id IS NOT NULL OR permission_unbound=1)",
            [&key],
        )?;
        Ok(())
    })
}

/// The digest of Claude Code's own answers, independent of JSON field order.
pub(crate) fn claude_answer_digest(answers: &ClaudeQuestionAnswers) -> Option<ReportHash> {
    if !(1..=4).contains(&answers.len()) {
        return None;
    }
    let mut digest = Sha256::new();
    for (prompt, answer) in answers {
        if prompt.is_empty() || prompt.len() > 8192 || answer.is_empty() || answer.len() > 8192 {
            return None;
        }
        for field in [prompt, answer] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
    }
    Some(ReportHash::from_sha256(digest.finalize().into()))
}

/// What `lead`'s readiness reads, with how `turn` ended when one is named.
pub(super) fn workflow_context(
    db: &Connection,
    lead: LeadTarget,
    turn: Option<TurnId>,
) -> Result<ClaudeWorkflowContext, Error> {
    ensure_lead(db, &lead)?;
    let session = session::load(
        db,
        &Actor::agent_session(lead.binding().identity().clone()),
        lead.run_id().clone(),
        lead.session_key().clone(),
    )?;
    // Whether the latest prompt was typed, and whether no permission prompt is bound.
    let own: Option<(bool, bool)> = db
        .prepare_cached(
            "SELECT latest_prompt_manual=1, permission_turn_id IS NULL
             FROM claude_plugin_sessions WHERE session_key=?1",
        )?
        .query_row([lead.session_key().as_str()], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let stored = stored_presence(
        db,
        lead.session_key(),
        turn.as_ref(),
        own.map(|(typed, _)| typed),
    )?;
    let (mut active_turn, mut request, mut ready, mut idle) = (None, None, None, false);
    let mut terminal = None;
    if let Some(stored) = stored {
        if let Some((_, no_permission)) = own
            && stored.live
        {
            active_turn = stored
                .turn_id
                .filter(|_| stored.working)
                .as_deref()
                .map(parse)
                .transpose()?;
            request = stored.request.as_deref().map(parse).transpose()?;
            ready = fresh(db, &lead, &stored.generation)?.1;
            idle = stored.idle && no_permission;
        }
        if let (Some(turn), Some((generation, normal))) = (turn, stored.turn_end) {
            terminal = Some(TurnResult {
                turn,
                generation,
                normal,
            });
        }
    }
    Ok(ClaudeWorkflowContext {
        session,
        active_turn,
        idle,
        request,
        ready,
        terminal,
    })
}

/// The stored presence, as core read it, and Claude's row of `session` as a report reads
/// them, before the presence is written: whether the stored presence's trusted host is proven
/// dead, as every report checks first, since a generation lives in one process; whether the
/// queue showed it; and whether this report binds a permission prompt that arrived while the
/// presence was unknown: to the turn it names when that turn is still running, whatever its
/// generation, since a newer generation that takes over mid-turn was refused while the stored
/// one was unknown and its prompt landed there. A report with no turn or an ended one drops the
/// prompt: a newer generation's first report names none, so a prompt of the process it
/// replaced is dropped. The stored generation, turn and proof are read here because the
/// plugin's own columns are kept or reset by comparing the report with them.
fn checked(
    db: &Connection,
    key: &str,
    stored: Option<StoredPresence>,
    names_turn: bool,
    proof: &[u8; 32],
) -> Result<PresenceCheck, Error> {
    let own = db
        .prepare_cached(&format!(
            "SELECT {}, c.permission_unbound=1, c.proof_sha256=?2
             FROM claude_plugin_sessions c WHERE c.session_key=?1",
            host::COLUMNS
        ))?
        .query_row(params![key, proof.as_slice()], |row| {
            Ok((
                host::trusted(row, 0)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
            ))
        })
        .optional()?;
    Ok(match (stored, own) {
        (Some(stored), Some((host, unbound, proof_matches))) => PresenceCheck {
            dead: host.is_some_and(|host| host.is_dead()),
            connected: !stored.gone,
            proof_matches,
            binds_permission: unbound && names_turn && stored.turn_end.is_none(),
            stored: Some(PresenceRow {
                generation: stored.generation,
                turn_id: stored.turn_id,
            }),
        },
        _ => PresenceCheck {
            dead: false,
            connected: false,
            proof_matches: false,
            binds_permission: false,
            stored: None,
        },
    })
}

fn parse<T: std::str::FromStr>(text: &str) -> Result<T, Error> {
    text.parse().map_err(|_| Error::Internal)
}

fn setting(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}
