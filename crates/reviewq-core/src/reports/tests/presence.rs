//! The restarted presence of `publish_is_conditional`'s lead: unknown after a restart, still
//! unknown after a gap in which ReviewQ did not watch it, and settled once it ends.

use std::time::Duration;

use super::{activity, lead_idle};
use crate::Core;
use crate::Error;
use crate::providers::agents::services::Presence;
use crate::sessions::PresenceGeneration;

pub(super) async fn restarted_presence(store: &Core) {
    // After a restart a presence that has not reported yet is unknown: neither idle for
    // dispatch nor settled, whatever it last reported, until the watch lets it be gone.
    let presence = "INSERT INTO session_presence(session_key,generation,sequence,seen_at_ms,
        turn_id) VALUES('claude:lead',printf('%032d',0),1,1000,'turn-1')";
    sql(store, presence).await;
    let plugin = "INSERT INTO claude_plugin_sessions(session_key,latest_prompt_manual,proof_sha256)
        VALUES('claude:lead',0,zeroblob(32))";
    sql(store, plugin).await;
    activity(store, "working").await;
    assert_eq!(lead_idle(store).await, [false]);
    activity(store, "idle").await;
    assert_eq!(lead_idle(store).await, [false]);
    // A ReviewQ stopped for a minute has not watched it, so it is still unknown.
    store.0.sessions.presence.watched_long_enough();
    store
        .0
        .sessions
        .presence
        .stopped_for(Duration::from_secs(60));
    assert_eq!(lead_idle(store).await, [false]);
    // Once it ends, as a presence whose process is proven dead ends, the run settles.
    let ended = PresenceGeneration {
        run: "run".parse().unwrap(),
        session: "claude:lead".parse().unwrap(),
        generation: "0".repeat(32),
    };
    store.end(ended).await.unwrap();
    assert_eq!(lead_idle(store).await, [true]);
}

async fn sql(store: &Core, sql: &'static str) {
    store
        .store()
        .write(move |tx| Ok::<_, Error>(tx.execute(sql, [])?))
        .await
        .unwrap();
}
