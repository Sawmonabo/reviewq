//! One bounded hook request to ReviewQ, and each host's form of a held `Stop`.

use std::io::Write;
use std::path::Path;

use reviewq_agents::commands::{Answer, REPLY_LIMIT, REQUEST_TIMEOUT, TOTAL_TIMEOUT};

use super::{Failure, bounded, bridge, client_with_timeout};
use crate::runtime;

/// Posts `body` to `path` once, after the signed status check `bridge` makes, and, when
/// `answer` is set, prints what the reply asks `host` to do. Fails when the service is not
/// running, the listener is not this installation's ready service, either request takes
/// longer than `REQUEST_TIMEOUT` or both together longer than `TOTAL_TIMEOUT`, or ReviewQ
/// refuses the request or answers in an unexpected shape; the caller ignores the failure, so
/// the hook then prints nothing.
pub(super) async fn forward(
    profile: &Path,
    path: &str,
    body: Vec<u8>,
    answer: Option<Answer>,
    host: GateHost,
) -> Result<(), Failure> {
    let endpoint = runtime::read_native_endpoint(profile)?;
    let client = client_with_timeout(Some(REQUEST_TIMEOUT))?;
    let bytes = tokio::time::timeout(TOTAL_TIMEOUT, async {
        let response = bridge(&client, &endpoint, path, body).await?;
        if !response.status().is_success() {
            return Err("ReviewQ refused the hook.".into());
        }
        bounded(response, REPLY_LIMIT).await
    })
    .await
    .map_err(|_| "ReviewQ did not answer the hook in time.")??;
    let Some(answer) = answer else {
        return Ok(());
    };
    if let Some(text) = answer.read(&bytes)? {
        let output = match answer {
            Answer::Gate => host.hold(text),
            Answer::Readback => text,
        };
        // A host that closed stdout gets nothing; the hook still exits 0.
        let _ = writeln!(std::io::stdout().lock(), "{output}");
    }
    Ok(())
}

/// The host whose `Stop` hook the gate answers. Each keeps the turn open in its own form.
#[derive(Clone, Copy)]
pub(super) enum GateHost {
    /// `{"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":"…"}}`, which
    /// Claude Code 2.1.163 and later shows as hook feedback. `{"decision":"block"}` works
    /// there too, but is shown to the user as a hook error on every block.
    Claude,
    /// `{"decision":"block","reason":"…"}`.
    Codex,
}

impl GateHost {
    /// The host's form of a block that keeps the turn open for `reason`, as one line.
    fn hold(self, reason: String) -> String {
        match self {
            Self::Claude => serde_json::json!({"hookSpecificOutput": {
                "hookEventName": "Stop", "additionalContext": reason,
            }}),
            Self::Codex => serde_json::json!({"decision": "block", "reason": reason}),
        }
        .to_string()
    }
}
