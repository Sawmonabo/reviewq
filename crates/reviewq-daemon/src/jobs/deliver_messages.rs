//! Delivering queued messages to the agents ReviewQ sends to itself.

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reviewq_core::Core;
use reviewq_core::sessions::deliver_one;
use reviewq_protocol::ids::ProviderId;
use reviewq_store::events::Subscription;

/// Sends the messages waiting for sessions of `agent`, at most `CONCURRENCY` at a time. A slot
/// is held only until the request is written: its reply is awaited in a set of its own.
pub(super) async fn dispatch_deliveries(core: Core, agent: ProviderId, mut commits: Subscription) {
    const CONCURRENCY: usize = 4;
    let mut running = tokio::task::JoinSet::new();
    let mut replies = tokio::task::JoinSet::new();
    let mut active = HashMap::new();
    loop {
        commits.mark_seen();
        let mut retry = false;
        if running.len() < CONCURRENCY {
            match core
                .sessions()
                .recoverable_deliveries(&agent, None, CONCURRENCY as u16)
                .await
            {
                Ok(batch) => {
                    for candidate in batch {
                        if running.len() == CONCURRENCY {
                            break;
                        }
                        let id = candidate.cursor.delivery_id.clone();
                        if active.values().any(|running| running == &id) {
                            continue;
                        }
                        let (core, agent) = (core.clone(), agent.clone());
                        let task = running.spawn(async move {
                            let limit = reviewq_core::sessions::DELIVERY_LIMIT;
                            match tokio::time::timeout(limit, deliver_one(core, agent, candidate))
                                .await
                            {
                                Ok(Ok(written)) => written,
                                Ok(Err(_)) | Err(_) => {
                                    tokio::time::sleep(Duration::from_secs(1)).await;
                                    None
                                }
                            }
                        });
                        active.insert(task.id(), id);
                    }
                }
                Err(_) => retry = true,
            }
        }
        let due = if running.len() < CONCURRENCY && !retry {
            match core.sessions().next_delivery_due(&agent).await {
                Ok(due) => due,
                Err(_) => {
                    retry = true;
                    None
                }
            }
        } else {
            None
        };
        let deadline = async {
            if retry {
                tokio::time::sleep(Duration::from_secs(1)).await;
            } else {
                wait_until_due(due).await;
            }
        };
        tokio::select! {
            result = commits.changed() => if result.is_err() { break; },
            result = running.join_next_with_id(), if !running.is_empty() => {
                if let Some(result) = result {
                    let (id, written) = result.unwrap_or_else(|error| (error.id(), None));
                    active.remove(&id);
                    if let Some(written) = written {
                        replies.spawn(written.settle());
                    }
                }
            },
            Some(_) = replies.join_next(), if !replies.is_empty() => {},
            () = deadline => {}
        }
    }
}

pub(super) async fn wait_until_due(due: Option<i64>) {
    let Some(due) = due else {
        return std::future::pending::<()>().await;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|value| i64::try_from(value.as_millis()).ok())
        .unwrap_or(due);
    let delay = due.saturating_sub(now).max(20) as u64;
    tokio::time::sleep(Duration::from_millis(delay)).await;
}
