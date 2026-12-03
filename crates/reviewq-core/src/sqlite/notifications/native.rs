use futures_util::future::BoxFuture;
use reviewq_protocol::api::notifications::{NotificationKind, NotificationSource};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{NotificationId, ReportHash, SessionKey};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::Core;
use crate::Error;
use crate::actor::Actor;
use crate::notifications::{
    NativeAttentionStore, NativeOccurrence, Observation, publish, record_notification,
};
use crate::providers::agents::identity::SessionTarget;
use crate::providers::agents::provider::{Attention, NativeChildCursor, TrackedSession};
use crate::queue;
use crate::rows::parse;
use crate::sessions::SessionMetadata;
use crate::sessions::identity::HostProvider;
use crate::transcripts::TranscriptSession;
use crate::transcripts::session;

impl NativeAttentionStore for Core {
    fn tracked_native(
        &self,
        after: Option<SessionKey>,
    ) -> BoxFuture<'_, Result<Vec<TrackedSession>, Error>> {
        Box::pin(async move { self.store().read(move |db| tracked(db, after)).await })
    }

    fn record_native_attention(
        &self,
        target: TranscriptSession,
        observed: Attention,
    ) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| record(tx, target, observed))
                .await
        })
    }
}

/// One page of tracked Codex sessions: the ones after `after` in key order, continuing from
/// the first once the end is reached, so a poll observes a page whenever any session is
/// tracked and no session twice in one page.
fn tracked(db: &Connection, after: Option<SessionKey>) -> Result<Vec<TrackedSession>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT s.run_id,s.session_key,f.native_turn_id,s.child_scan_cursor,s.child_scan_archived,x.started_at_ms,
           s.parent_session_key IS NULL
             AND EXISTS(SELECT 1 FROM report_settle_waiting w WHERE w.run_id=s.run_id)
         FROM sessions s JOIN runs x USING(run_id)
         JOIN reviews r USING(review_id) LEFT JOIN notification_native_failures f USING(session_key)
         WHERE s.provider='codex' AND r.state='open'
           AND EXISTS(SELECT 1 FROM settings_projects c WHERE c.origin=r.origin AND c.project_id=r.project_id)
         ORDER BY s.session_key>?1 DESC, s.session_key LIMIT 8",
    )?;
    let rows = statement.query_map([after.as_ref().map_or("", |id| id.as_str())], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<bool>>(4)?,
            row.get::<_, i64>(5)?,
            row.get::<_, bool>(6)?,
        ))
    })?;
    let mut output = Vec::new();
    for row in rows {
        let (run, key, failure, cursor, archived, started_at_ms, idle_decides) = row?;
        let session = session::load(db, &Actor::local_operator(), parse(&run)?, parse(&key)?)?;
        let questions = crate::sessions::questions::active_async(db, &session)?;
        output.push(TrackedSession {
            session,
            questions,
            started_at_ms,
            idle_decides,
            known_failure: failure.as_deref().map(parse).transpose()?,
            child_cursor: cursor.map(|cursor| NativeChildCursor {
                cursor,
                archived: archived.unwrap_or(false),
            }),
        });
    }
    Ok(output)
}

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
    if session != current || session.binding.identity().provider() != HostProvider::Codex {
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
    let (mut phase, questions) =
        crate::sessions::session_state::activity_columns(observed.activity);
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
    let changed = crate::sessions::session_state::record_session_state(
        db,
        target.session_key().as_str(),
        phase,
        questions,
    )?;
    let metadata = crate::sessions::session_state::record_metadata(
        db,
        target.session_key().as_str(),
        &observed.metadata,
        crate::sessions::session_state::MetadataUpdate::Full,
    )?;
    let children = match observed.children {
        Some(page) => crate::sessions::subagents::record_discovered_subagents(db, &session, page)?,
        None => Vec::new(),
    };
    if let Some(failure) = observed.terminal_failure {
        db.execute(
            "INSERT INTO notification_native_failures VALUES(?1,?2)
             ON CONFLICT(session_key) DO UPDATE SET native_turn_id=excluded.native_turn_id
             WHERE native_turn_id<>excluded.native_turn_id",
            params![target.session_key().as_str(), failure.as_str()],
        )?;
    }
    let started: i64 = db.query_row(
        "SELECT started_at_ms FROM runs WHERE run_id=?1",
        [target.run_id().as_str()],
        |row| row.get(0),
    )?;
    let mut ids = Vec::new();
    let mut questions_changed = false;
    for evidence in observed.async_questions {
        let inserted = crate::sessions::questions::remember_async(db, &session, &evidence)?;
        questions_changed |= inserted;
        if inserted
            && evidence.state == reviewq_protocol::api::sessions::QuestionState::Pending
            && let Some(id) = insert(
                db,
                HostProvider::Codex,
                target,
                NativeOccurrence {
                    kind: NotificationKind::AgentQuestion,
                    native_ref: evidence.key.request,
                    at_ms: Some(evidence.occurred_at_ms),
                    desktop_episode: None,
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
        if let Some(id) = insert(db, HostProvider::Codex, target, event)? {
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
        crate::events::record(tx, &keys)?;
    }
    if let Some(failure) = observed.recoverable {
        crate::sessions::recovery::observe_failure(tx, &session, failure)?;
    }
    publish(tx, &ids)
}

pub(crate) fn insert(
    db: &Connection,
    provider: HostProvider,
    target: &SessionTarget,
    event: NativeOccurrence,
) -> Result<Option<NotificationId>, Error> {
    if event.native_ref.is_empty()
        || event.native_ref.len() > 512
        || event.native_ref.chars().any(char::is_control)
    {
        return Err(Error::InvalidRequest);
    }
    let label = match event.kind {
        NotificationKind::AgentQuestion => "An agent has a question",
        NotificationKind::AgentPermission => "An agent is waiting on permission",
        NotificationKind::AgentFailure => "An agent turn failed",
        NotificationKind::Quota => "Codex usage is limited",
        _ => return Err(Error::InvalidRequest),
    };
    let source = match provider {
        HostProvider::Claude => NotificationSource::Claude,
        HostProvider::Codex => NotificationSource::Codex,
    };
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
