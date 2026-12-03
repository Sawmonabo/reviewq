//! Discover direct descendants through the exact registered Codex parent, each under the key of
//! a discovered Codex subagent.
use std::os::unix::ffi::OsStrExt;

use reviewq_core::Error;
use reviewq_core::providers::agents::provider::{DiscoveredChild, NativeChildCursor};
use reviewq_core::transcripts::{TranscriptParent, TranscriptSession};
use reviewq_protocol::ids::ReportHash;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::Codex;
use super::session::Thread;

const PAGE_LIMIT: usize = 8;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadPage {
    data: Vec<Thread>,
    next_cursor: Option<String>,
}

impl Codex {
    /// The subagents of `owner` from `position` on, each proven, and where the next read
    /// starts; `None` once every page was read.
    pub(super) async fn children(
        &self,
        owner: &TranscriptSession,
        position: Option<&NativeChildCursor>,
    ) -> Result<(Vec<DiscoveredChild>, Option<NativeChildCursor>), Error> {
        let parent = owner.binding.identity().agent_session_id();
        let home = owner.binding.identity().agent_home().as_path().as_os_str();
        let mut archived = position.is_some_and(|value| value.archived);
        let mut cursor = position.map(|value| value.cursor.as_str());
        let mut children = Vec::new();
        let mut next = None;
        let relation = TranscriptParent {
            session_key: owner.target.session_key().clone(),
            session_id: parent.clone(),
            root_session_id: None,
            source: owner.source.clone(),
        };
        loop {
            let page: ThreadPage = self
                .connection
                .read(
                    "thread/list",
                    json!({
                        "parentThreadId":parent.as_str(),
                        "sourceKinds":["subAgentThreadSpawn"],
                        "useStateDbOnly":true,
                        "archived":archived,
                        "limit":PAGE_LIMIT,
                        "cursor":cursor,
                    }),
                    None,
                )
                .await?;
            if page.data.len() > PAGE_LIMIT {
                return Err(Error::PayloadTooLarge);
            }
            for thread in page.data {
                if thread.parent_thread_id.as_deref() != Some(parent.as_str()) {
                    return Err(Error::Conflict);
                }
                if let Ok(id) = thread.id.parse()
                    && &id != parent
                    && let Ok(proof) = self.prove_thread(thread, id, Some(relation.clone())).await
                {
                    let session_key = child_session_key(
                        home.as_bytes(),
                        proof.binding.identity().agent_session_id().as_str(),
                    );
                    children.push(DiscoveredChild { session_key, proof });
                }
            }
            if let Some(value) = page.next_cursor {
                if value.is_empty() || value.len() > 4096 || Some(value.as_str()) == cursor {
                    return Err(Error::Unavailable);
                }
                next = Some(NativeChildCursor {
                    cursor: value,
                    archived,
                });
                break;
            }
            if archived {
                break;
            }
            archived = true;
            cursor = None;
        }
        Ok((children, next))
    }
}

/// ReviewQ's key for the session of a subagent a poll of a Codex lead discovers.
fn child_session_key(agent_home: &[u8], agent_id: &str) -> String {
    let mut identity = Sha256::new();
    identity.update((agent_home.len() as u64).to_be_bytes());
    identity.update(agent_home);
    identity.update(agent_id);
    let digest = ReportHash::from_sha256(identity.finalize().into());
    format!("codex-child:{digest}")
}
