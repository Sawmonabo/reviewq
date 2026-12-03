//! What Claude Code's plugin reports of a session, in its own table `claude_plugin_sessions`:
//! the proof each generation registers, the process hosting it, its permission prompt and
//! whether its latest prompt was typed. Each write runs inside the neutral write core makes of
//! the same report, so both commit or neither does.

use std::collections::BTreeMap;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::providers::agents::provider::{HostExpiry, RequestProof};
use reviewq_core::providers::agents::routes::HeaderMap;
use reviewq_core::providers::agents::services::AgentStore;
use reviewq_core::sessions::identity::LeadTarget;
use reviewq_core::sessions::readiness::ReadyWorkflow;
use reviewq_core::sessions::{
    AgentPresence, AgentWrite, EndingPresence, HostActivity, PermissionChange, PermissionPresence,
    PresenceCheck, PresenceReport, PresenceRow, PresenceSteps, StoredReport, TurnResult,
    ensure_lead, fresh,
};
use reviewq_core::transcripts::TranscriptSession;
use reviewq_core::transcripts::session;
use reviewq_protocol::ids::{InputId, ReportHash, SessionKey, TurnId};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::providers::claude::routes::session_proof;

pub use host::ClaudeHost;

mod host;
#[cfg(test)]
mod tests;

/// What the plugin answers a question with: each prompt and its answer.
pub type ClaudeQuestionAnswers = BTreeMap<String, String>;

/// One heartbeat of the plugin: the presence core stores, and what Claude stores of it.
pub struct ClaudeReport {
    pub generation: String,
    pub sequence: u64,
    pub activity: Option<HostActivity>,
    pub turn: Option<TurnId>,
    pub step: Option<u64>,
    pub question_id: Option<InputId>,
    pub latest_prompt: Option<InputId>,
    pub latest_prompt_turn: Option<TurnId>,
    pub latest_prompt_manual: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// The process hosting the session, as the heartbeat helper named its parent.
    pub host: Option<ClaudeHost>,
    /// The SHA-256 of the companion proof the report carried, which its generation's first
    /// report registers and every later report and plugin request must match.
    pub proof: [u8; 32],
}

impl ClaudeReport {
    pub fn validate(&self) -> Result<(), Error> {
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
    pub fn into_steps(self, session: &SessionKey) -> (PresenceReport, PresenceSteps) {
        let key = session.as_str().to_owned();
        let turn = self.turn.as_ref().map(|value| value.as_str().to_owned());
        let step = self.step.map(|value| value as i64);
        let (dead, check, proof) = (key.clone(), key.clone(), self.proof);
        let checked_turn = turn.clone();
        let generation = self.generation.clone();
        let (host, manual) = (self.host, self.latest_prompt_manual);
        let steps = PresenceSteps {
            dead_generation: Box::new(move |tx, ()| host::dead_generation(tx, &dead)),
            check: Box::new(move |tx, ()| stored(tx, &check, checked_turn.as_deref(), &proof)),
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
        };
        (report, steps)
    }
}

/// What a Claude lead's readiness reads: its session, the turn it runs, whether it is idle,
/// the request its running turn answers and the settings of its last turn.
pub struct ClaudeWorkflowContext {
    pub session: TranscriptSession,
    pub active_turn: Option<TurnId>,
    pub active_prompt: Option<InputId>,
    pub idle: bool,
    pub request: Option<InputId>,
    pub ready: Option<ReadyWorkflow>,
    pub terminal: Option<TurnResult>,
}

/// The end of the presences Claude's plugin reported. It holds nothing.
pub struct ClaudeExpiry;

impl HostExpiry for ClaudeExpiry {
    fn ending(&self, db: &Connection) -> Result<Vec<EndingPresence>, Error> {
        let mut statement = db.prepare_cached(&format!(
            "SELECT s.run_id, p.session_key, p.generation,
                       reviewq_presence_gone(p.seen_at_ms), {}
                     FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
                     JOIN sessions s USING(session_key)
                     WHERE p.seen_at_ms<>0
                       AND (c.trust_state='trusted' OR reviewq_presence_gone(p.seen_at_ms))",
            host::COLUMNS
        ))?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                host::trusted(row, 4)?,
            ))
        })?;
        let mut ending = Vec::new();
        for row in rows {
            let (run, session, generation, silent, host) = row?;
            if silent || host.is_some_and(|host| host.is_dead()) {
                ending.push(EndingPresence {
                    run: parse(&run)?,
                    session: parse(&session)?,
                    generation,
                    silent,
                });
            }
        }
        Ok(ending)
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
pub struct PluginProof(AgentStore);

impl PluginProof {
    pub fn new(store: AgentStore) -> Self {
        Self(store)
    }

    /// Admits a request that only the module can make for `session`: one carrying the proof
    /// its generation registered with its first heartbeat.
    pub async fn require(&self, headers: &HeaderMap, session: &SessionKey) -> Result<(), Error> {
        let proof = session_proof(headers)?;
        prove(&self.0, session.clone(), proof, false).await
    }

    /// Admits a link of the session `binding` names: while its module is live or unknown,
    /// only a link carrying that module's proof, so another process cannot move the session to
    /// another review. A session whose module is gone, or that has none yet, links as it is.
    pub async fn require_to_link(
        &self,
        headers: &HeaderMap,
        binding: &AgentBinding,
    ) -> Result<(), Error> {
        let identity = binding.identity();
        let session = identity
            .provider()
            .session_key(identity.native_id())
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
/// `Unauthorized` otherwise.
pub async fn prove(
    store: &AgentStore,
    session: SessionKey,
    proof: Option<[u8; 32]>,
    admit_gone: bool,
) -> Result<(), Error> {
    store.read(move |db| {
        let (stored, gone, known): (Option<Vec<u8>>, Option<bool>, bool) = db
            .prepare_cached(
                "SELECT (SELECT proof_sha256 FROM claude_plugin_sessions WHERE session_key=?1),
                           (SELECT reviewq_presence_gone(seen_at_ms) FROM session_presence WHERE session_key=?1),
                           EXISTS(SELECT 1 FROM sessions WHERE session_key=?1)",
            )?
            .query_row([session.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        match stored {
            Some(stored) if proof.is_some_and(|proof| stored == proof) => Ok(()),
            Some(_) if admit_gone && gone == Some(true) => Ok(()),
            None if admit_gone || !known => Ok(()),
            _ => Err(Error::Unauthorized),
        }
    })
    .await
}

/// Stores a permission prompt the plugin reports in `session`: unbound while its presence is
/// unknown, else bound to the running turn at its step, unless that turn ended.
pub fn permission(session: &SessionKey) -> AgentWrite<PermissionChange, PermissionPresence> {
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
        let changed = db.execute(
            "UPDATE claude_plugin_sessions SET permission_turn_id=?2,
                   permission_step=(SELECT turn_step FROM session_presence WHERE session_key=?1),
                   permission_unbound=0
                 WHERE session_key=?1 AND permission_turn_id IS NOT ?2
                   AND NOT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2)",
            params![key, active],
        )?;
        Ok(if changed != 0 {
            PermissionChange::Bound
        } else {
            PermissionChange::None
        })
    })
}

/// Clears `session`'s permission prompt, bound or not, as its turn ends.
pub fn turn_ended(session: &SessionKey) -> AgentWrite<()> {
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

/// Exact canonical native result, independent of JSON field order.
pub fn claude_answer_digest(answers: &ClaudeQuestionAnswers) -> Option<ReportHash> {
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
    let key = lead.session_key().as_str();
    let live = db
        .query_row(
            "SELECT p.generation, p.turn_id,
           CASE WHEN s.state='working' AND p.turn_id=p.latest_user_turn_id
                     AND (c.latest_prompt_manual=1 OR EXISTS (
                           SELECT 1 FROM messages m WHERE m.session_key=p.session_key AND m.run_id=s.run_id
                             AND m.agent_turn_id=p.latest_user_turn_id AND m.agent_input_id=p.latest_user_item_id
                             AND m.state='started' AND m.actor_key IS NOT NULL AND m.purpose IN ('user','report_feedback')
                     )) THEN p.latest_user_item_id END,
           coalesce(s.state='working',0),
           coalesce(s.state='idle' AND s.questions_pending=0 AND c.permission_turn_id IS NULL,0),
           CASE WHEN s.state='working' AND p.turn_id=p.latest_user_turn_id THEN p.latest_user_item_id END
         FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
         JOIN sessions s USING(session_key)
         WHERE p.session_key=?1 AND reviewq_presence_live(p.seen_at_ms)",
            [key],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let (active_turn, request, ready, idle, active_prompt) =
        if let Some((generation, seen, request, working, idle, prompt)) = live {
            (
                seen.filter(|_| working).as_deref().map(parse).transpose()?,
                request.as_deref().map(parse).transpose()?,
                fresh(db, &lead, &generation)?.1,
                idle,
                prompt.as_deref().map(parse).transpose()?,
            )
        } else {
            (None, None, None, false, None)
        };
    let terminal = if let Some(turn) = turn {
        db.query_row(
            "SELECT generation,normal FROM session_turns WHERE session_key=?1 AND turn_id=?2",
            params![key, turn.as_str()],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?
        .map(|(generation, normal)| TurnResult {
            turn,
            generation,
            normal,
        })
    } else {
        None
    };
    Ok(ClaudeWorkflowContext {
        session,
        active_turn,
        active_prompt,
        idle,
        request,
        ready,
        terminal,
    })
}

/// The stored presence and Claude's row of `session` as a report reads them, before the
/// presence is written: whether the queue showed it, and whether this report binds a
/// permission prompt that arrived while the presence was unknown: to the turn it names when
/// that turn is still running, whatever its generation, since a newer generation that takes
/// over mid-turn was refused while the stored one was unknown and its prompt landed there. A
/// report with no turn or an ended one drops the prompt: a newer generation's first report
/// names none, so a prompt of the process it replaced is dropped. The stored generation, turn
/// and proof are read here because the plugin's own columns are kept or reset by comparing the
/// report with them.
fn stored(
    db: &Connection,
    key: &str,
    turn: Option<&str>,
    proof: &[u8; 32],
) -> Result<PresenceCheck, Error> {
    let stored = db
        .prepare_cached(
            "SELECT NOT reviewq_presence_gone(p.seen_at_ms), c.permission_unbound=1 AND ?2 IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM session_turns WHERE session_key=?1 AND turn_id=?2),
               p.generation, p.turn_id, c.proof_sha256=?3
             FROM session_presence p JOIN claude_plugin_sessions c USING(session_key)
             WHERE p.session_key=?1",
        )?
        .query_row(params![key, turn, proof.as_slice()], |row| {
            Ok((
                row.get::<_, bool>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, bool>(4)?,
            ))
        })
        .optional()?;
    Ok(match stored {
        Some((connected, binds_permission, generation, turn_id, proof_matches)) => PresenceCheck {
            connected,
            proof_matches,
            binds_permission,
            stored: Some(PresenceRow {
                generation,
                turn_id,
            }),
        },
        None => PresenceCheck {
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
