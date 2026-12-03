//! Agent attention: polling the tracked sessions of an agent for questions, permission prompts,
//! failures and subagents, recording what a poll found in one write, and the agent notification
//! texts.

use reviewq_protocol::api::notifications::{NotificationKind, NotificationSource};
use reviewq_protocol::api::sessions::QuestionState;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, ProviderId, ReportHash, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::hash::update_framed;
use reviewq_utils::text::bounded_line;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use super::{Notifications, Observation, publish, record_notification};
use crate::actor::Actor;
use crate::providers::agents::capabilities::Metadata;
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::Attention;
use crate::sessions::SessionMetadata;
use crate::sessions::questions::remember_async;
use crate::sessions::recovery::observe_failure;
use crate::sessions::session_state::{activity_columns, record_metadata, record_session_state};
use crate::sessions::subagents::record_discovered_subagents;
use crate::sqlite::notifications::native::tracked;
use crate::transcripts::{TranscriptSession, session};
use crate::{Error, events, queue};

/// Longest reference an agent gives for what a notification is about, in bytes.
const MAX_REFERENCE_BYTES: usize = 512;

/// One thing in an agent's session that asks for the reviewer's attention.
pub struct NativeOccurrence {
    pub kind: NotificationKind,
    pub native_ref: String,
    pub at_ms: Option<i64>,
    pub desktop_episode: Option<String>,
    /// The agent's own text for a kind whose text only that agent writes: the usage limit.
    pub label: Option<&'static str>,
}

impl Notifications<'_> {
    /// Polls one page of tracked sessions after `after`, each through its agent's attention
    /// part, records what each poll found, and returns where the next page starts. A session
    /// whose agent has no such part, or that changed or left the queue meanwhile, is skipped.
    pub async fn poll_attention(
        &self,
        after: Option<SessionKey>,
    ) -> Result<Option<SessionKey>, Error> {
        let agents = self.core.providers()?.agents();
        let watched: Vec<&str> = agents
            .iter()
            .filter(|agent| agent.provider.attention().is_some())
            .map(|agent| agent.id.as_str())
            .collect();
        let watched = serde_json::to_string(&watched).map_err(|_| Error::Internal)?;
        let rows = self
            .core
            .store()
            .read(move |db| tracked(db, &watched, after))
            .await?;
        let next = rows
            .last()
            .map(|row| row.session.target.session_key().clone());
        for row in rows {
            let session = row.session.clone();
            let Some(agent) = agents
                .get(session.binding.identity().provider())
                .ok()
                .and_then(|agent| agent.provider.attention())
            else {
                continue;
            };
            if let Ok(Some(observed)) = agent.observe_attention(row).await
                && let Err(error) = self
                    .core
                    .store()
                    .write(move |tx| record(tx, session, observed))
                    .await
                && !matches!(error, Error::NotFound | Error::StaleRevision)
            {
                return Err(error);
            }
        }
        Ok(next)
    }
}

/// Records `event` of the session `target` of `provider` as a notification, once per
/// occurrence. `None` when it was already recorded.
pub(crate) fn record_agent_attention(
    db: &Connection,
    provider: &ProviderId,
    target: &SessionTarget,
    event: NativeOccurrence,
) -> Result<Option<NotificationId>, Error> {
    if !bounded_line(&event.native_ref, MAX_REFERENCE_BYTES) {
        return Err(Error::InvalidRequest);
    }
    let label = match (event.kind, event.label) {
        (NotificationKind::AgentQuestion, _) => "An agent has a question",
        (NotificationKind::AgentPermission, _) => "An agent is waiting on permission",
        (NotificationKind::AgentFailure, _) => "An agent turn failed",
        (NotificationKind::Quota, Some(label)) => label,
        _ => return Err(Error::InvalidRequest),
    };
    let source: NotificationSource = provider.as_str().parse().map_err(|_| Error::Internal)?;
    let mut identity = Sha256::new();
    let kind = event.kind.to_string();
    let (scope, occurrence) = match (event.kind, event.desktop_episode.as_deref()) {
        (NotificationKind::Quota, Some(episode)) => (target.review_id().as_str(), episode),
        _ => (target.session_key().as_str(), event.native_ref.as_str()),
    };
    for part in [scope, kind.as_str(), occurrence] {
        update_framed(&mut identity, part.as_bytes());
    }
    record_notification(
        db,
        Observation {
            source,
            occurrence_id: ReportHash::from_sha256(identity.finalize().into()).to_string(),
            kind: event.kind,
            review: target.review_id().clone(),
            run: Some(target.run_id().clone()),
            session: Some(target.session_key().clone()),
            event_ref: Some(event.native_ref),
            label: label.to_owned(),
            occurred_at_ms: event.at_ms.unwrap_or(unix_millis().ok_or(Error::Internal)?),
            desktop_episode: event.desktop_episode,
        },
    )
}

/// Records what one poll of `session` found: the session's state and metadata, its subagents,
/// the agent's own record of the poll, the agent's questions and events as notifications, and the failure that
/// recovery should see, then publishes the new notifications.
fn record(
    tx: &mut WriteTransaction<'_>,
    session: TranscriptSession,
    observed: Attention,
) -> Result<(), Error> {
    let target = &session.target;
    let db = &**tx;
    let current = session::load(
        db,
        &Actor::local_operator(),
        target.run_id().clone(),
        target.session_key().clone(),
    )?;
    if session != current {
        return Err(Error::StaleRevision);
    }
    let configured: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM reviews r JOIN settings_projects p USING(origin,project_id)
         WHERE r.review_id=?1 AND r.state='open')",
        [target.review_id().as_str()],
        |row| row.get(0),
    )?;
    if !configured {
        return Err(Error::StaleRevision);
    }
    let (mut phase, questions) = activity_columns(observed.activity);
    // Only an observation that read no thread carries no metadata: a thread read always
    // reports its status. Such an observation finds the session idle because no process can
    // be running it, which says nothing of how its last turn ended, so a stored failure stays.
    // An idle read from the thread itself, as after a later turn completed, replaces it.
    if phase == Some("idle") && observed.metadata == SessionMetadata::default() {
        let stored: Option<String> = db.query_row(
            "SELECT state FROM sessions WHERE session_key=?1",
            [target.session_key().as_str()],
            |row| row.get(0),
        )?;
        if stored.as_deref() == Some("failed") {
            phase = Some("failed");
        }
    }
    let changed = record_session_state(db, target.session_key().as_str(), phase, questions)?;
    let metadata = record_metadata(
        db,
        target.session_key().as_str(),
        &observed.metadata,
        Metadata::Full,
    )?;
    let children = match observed.children {
        Some(page) => record_discovered_subagents(db, &session, page)?,
        None => Vec::new(),
    };
    (observed.record)(db)?;
    let started: i64 = db.query_row(
        "SELECT started_at_ms FROM runs WHERE run_id=?1",
        [target.run_id().as_str()],
        |row| row.get(0),
    )?;
    let mut ids = Vec::new();
    let mut questions_changed = false;
    for evidence in observed.async_questions {
        let inserted = remember_async(db, &session, &evidence)?;
        questions_changed |= inserted;
        if inserted
            && evidence.state == QuestionState::Pending
            && let Some(id) = record_agent_attention(
                db,
                session.binding.identity().provider(),
                target,
                NativeOccurrence {
                    kind: NotificationKind::AgentQuestion,
                    native_ref: evidence.key.request,
                    at_ms: Some(evidence.occurred_at_ms),
                    desktop_episode: None,
                    label: None,
                },
            )?
        {
            ids.push(id);
        }
    }
    for event in observed.events {
        if matches!(
            event.kind,
            NotificationKind::AgentFailure | NotificationKind::Quota
        ) && event.at_ms.is_none_or(|time| time < started)
        {
            continue;
        }
        if let Some(id) =
            record_agent_attention(db, session.binding.identity().provider(), target, event)?
        {
            ids.push(id);
        }
    }
    if (changed || metadata || questions_changed || !children.is_empty()) && ids.is_empty() {
        queue::advance(tx)?;
    }
    if changed || metadata || questions_changed || !children.is_empty() {
        let mut keys = vec![
            ResourceKey::Queue,
            ResourceKey::Review(Some(target.review_id().clone())),
            ResourceKey::Run(Some(target.run_id().clone())),
            ResourceKey::Session(Some(target.session_key().clone())),
        ];
        keys.extend(
            children
                .into_iter()
                .map(|child| ResourceKey::Session(Some(child))),
        );
        events::record(tx, &keys)?;
    }
    if let Some(failure) = observed.recoverable {
        observe_failure(tx, &session, failure)?;
    }
    publish(tx, &ids)
}
