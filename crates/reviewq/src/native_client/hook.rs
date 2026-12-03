//! Claude Code's hook: one bounded request to ReviewQ, and Claude Code's form of a held `Stop`.

use std::io::Write;
use std::path::Path;

use reviewq_agents::commands::{Answer, forward as forward_hook};

use super::{DataDir, Failure};

/// Posts `body` to the route `path` once, through the hook request every agent shares, and,
/// when `answer` is set, prints what the reply asks Claude Code to do. Fails when the hook
/// request fails or ReviewQ answers in an unexpected shape; the caller ignores the failure, so
/// the hook then prints nothing.
pub(super) async fn forward(
    profile: &Path,
    path: &str,
    body: Vec<u8>,
    answer: Option<Answer>,
) -> Result<(), Failure> {
    let bytes = forward_hook(&DataDir(profile.to_owned()), path, body).await?;
    let Some(answer) = answer else {
        return Ok(());
    };
    if let Some(text) = answer.read(&bytes)? {
        let output = match answer {
            Answer::Gate => hold(text),
            Answer::Readback => text,
        };
        // A host that closed stdout gets nothing; the hook still exits 0.
        let _ = writeln!(std::io::stdout().lock(), "{output}");
    }
    Ok(())
}

/// Claude Code's form of a block that keeps the turn open for `reason`, as one line:
/// `{"hookSpecificOutput":{"hookEventName":"Stop","additionalContext":"…"}}`, which Claude
/// Code 2.1.163 and later shows as hook feedback. `{"decision":"block"}` works there too, but
/// is shown to the user as a hook error on every block.
fn hold(reason: String) -> String {
    serde_json::json!({"hookSpecificOutput": {
        "hookEventName": "Stop", "additionalContext": reason,
    }})
    .to_string()
}
