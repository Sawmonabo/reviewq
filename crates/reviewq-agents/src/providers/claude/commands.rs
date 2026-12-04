//! Claude Code's hidden commands: `claude-companion`, which links or registers the session it
//! runs for; `claude-hook`, which carries Claude Code's own hooks to ReviewQ; and
//! `claude-bridge`, which carries the plugin's requests and tool calls. With what they read
//! from the machine.

use std::io::Write;
use std::path::PathBuf;

use reviewq_core::providers::agents::commands::{
    AgentCommand, ArgKind, CommandArg, DaemonClient, DaemonRequest, RequestLimit, RequestProof,
};
use reviewq_protocol::ids::{AgentSessionId, PageCursor};
use serde::Deserialize;

use crate::commands::{Answer, Failure, INPUT_LIMIT, forward, read_input, text};
use crate::link::{LinkReply, Linked, link_result, link_text};
use crate::providers::chosen_home;
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::routes::{self, LINK, REGISTRATION, proof_headers};

pub(crate) mod bridge;
mod tool_calls;

/// `reviewq internal claude-hook`, which Claude Code's hooks run.
pub(crate) const HOOK: AgentCommand = AgentCommand {
    name: "claude-hook",
    about: None,
    args: &[],
    always_succeeds: true,
    run: |input| Box::pin(async move { run_hook(&*input.daemon).await }),
};

/// `reviewq internal claude-companion <session-id>`, which the plugin runs to link or register
/// its session.
pub(crate) const REGISTER: AgentCommand = AgentCommand {
    name: "claude-companion",
    about: None,
    args: &[
        CommandArg {
            name: "session_id",
            long: None,
            kind: ArgKind::Positional,
            help: None,
            choices: &[],
            requires: None,
            allow_hyphen_values: false,
        },
        CommandArg {
            name: "target",
            long: Some("target"),
            kind: ArgKind::Value,
            help: None,
            choices: &[],
            requires: None,
            allow_hyphen_values: true,
        },
        CommandArg {
            name: "proof_stdin",
            long: Some("proof-stdin"),
            kind: ArgKind::Flag,
            help: Some(
                "Read the plugin's companion proof from standard input as `{\"proof\": ...}`",
            ),
            choices: &[],
            requires: None,
            allow_hyphen_values: false,
        },
        CommandArg {
            name: "transcript",
            long: Some("transcript"),
            kind: ArgKind::Path,
            help: Some(
                "The file Claude Code keeps the conversation in, which it may not have written yet",
            ),
            choices: &[],
            requires: Some("target"),
            allow_hyphen_values: false,
        },
    ],
    always_succeeds: false,
    // The command line requires the session ID.
    run: |input| {
        Box::pin(async move {
            register(
                &*input.daemon,
                text(&input.args, "session_id").unwrap_or_default(),
                text(&input.args, "target"),
                input.args.flag("proof_stdin"),
                input.args.one("transcript").map(PathBuf::from),
            )
            .await
        })
    },
};

/// The longest reply to a link or a registration read.
const LINK_REPLY_LIMIT: usize = 16 * 1024;
/// The longest proof input read.
const PROOF_INPUT_LIMIT: usize = 1024;

/// The fields ReviewQ reads from a Claude Code hook input; Claude Code sends more.
#[derive(Deserialize)]
struct HookInput {
    session_id: String,
    transcript_path: Option<PathBuf>,
    cwd: PathBuf,
    hook_event_name: String,
    agent_id: Option<String>,
    notification_type: Option<String>,
    tool_name: Option<String>,
    index: Option<u64>,
    #[serde(rename = "final")]
    final_chunk: Option<bool>,
    stop_hook_active: Option<bool>,
    source: Option<String>,
}

/// The plugin's proof on standard input, `{"proof": ...}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    proof: String,
}

/// The registration reply's data.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    registration: Option<Linked>,
    pending_launch: bool,
}

/// The reply envelope's data.
#[derive(Deserialize)]
struct Envelope<T> {
    data: T,
}

/// Claude Code's home folder: `CLAUDE_CONFIG_DIR`, else `.claude` under the user's home.
pub(crate) fn home() -> Result<PathBuf, &'static str> {
    chosen_home(&DESCRIPTOR.home).ok_or("cannot resolve the Claude configuration directory")
}

/// `path` under the home folder's real folder. Claude Code names its files under the home
/// folder as it is configured, which may be a symlink, and the service knows the home folder by
/// its real path.
pub(crate) fn in_home(path: PathBuf) -> Result<PathBuf, Failure> {
    let home = home()?;
    Ok(match path.strip_prefix(&home) {
        Ok(rest) => home.canonicalize()?.join(rest),
        Err(_) => path,
    })
}

/// `claude-companion`: links the session `session_id` to `target`, carrying the plugin's
/// proof from standard input when `proof_stdin`, or without a target reads the session's
/// registration. Prints `{linked,pendingLaunch,message,rule}` on one line.
pub(crate) async fn register(
    daemon: &dyn DaemonClient,
    session_id: String,
    target: Option<String>,
    proof_stdin: bool,
    transcript: Option<PathBuf>,
) -> Result<(), Failure> {
    let session: AgentSessionId = session_id.parse()?;
    let proof = if proof_stdin {
        Some(serde_json::from_slice::<Proof>(&read_input(PROOF_INPUT_LIMIT)?)?.proof)
    } else {
        None
    };
    let cwd = std::env::current_dir()?.canonicalize()?;
    let home = home()?.canonicalize()?;
    let transcript = transcript.map(in_home).transpose()?;
    let body = |cursor: Option<&PageCursor>| {
        serde_json::to_vec(&serde_json::json!({
            "protocolVersion": 1,
            "sessionId": session.as_str(),
            "cwd": cwd,
            "agentHome": home,
            "transcript": transcript,
            "target": target,
            "cursor": cursor,
        }))
    };
    let (linked, pending_launch, message, rule) = if target.is_some() {
        let mut cursor = None;
        let linked = loop {
            // A link of a session whose module is live must carry that module's proof.
            let reply = daemon
                .post(DaemonRequest {
                    path: LINK.to_owned(),
                    body: body(cursor.as_ref())?,
                    proof: proof.clone().map(request_proof),
                    reply_limit: LINK_REPLY_LIMIT,
                    per_try: RequestLimit::Client,
                })
                .await?;
            match link_result(reply.status, &reply.body)? {
                LinkReply::Linked(linked) => break linked,
                // The lookup goes on from where the last request stopped.
                LinkReply::Unfinished(next) => cursor = Some(next),
            }
        };
        (
            true,
            false,
            link_text(&daemon.browser_address()?, &linked, DESCRIPTOR.name)?,
            linked.rule,
        )
    } else {
        let reply = daemon
            .post(DaemonRequest {
                path: REGISTRATION.to_owned(),
                body: body(None)?,
                proof: None,
                reply_limit: LINK_REPLY_LIMIT,
                per_try: RequestLimit::Client,
            })
            .await?;
        if !(200..300).contains(&reply.status) {
            return Err("ReviewQ could not verify this Claude Code session.".into());
        }
        let data = serde_json::from_slice::<Envelope<Registration>>(&reply.body)?.data;
        if let Some(linked) = data.registration {
            (
                true,
                false,
                format!("ReviewQ · linked to {}", linked.review_id.as_str()),
                None,
            )
        } else if data.pending_launch {
            (
                false,
                true,
                "ReviewQ is confirming this managed Claude launch.".to_owned(),
                None,
            )
        } else {
            (
                false,
                false,
                "ReviewQ · use /reviewq <merge request or ticket> to link this session.".to_owned(),
                None,
            )
        }
    };
    println!(
        "{}",
        serde_json::json!({
            "linked": linked, "pendingLaunch": pending_launch, "message": message, "rule": rule,
        })
    );
    Ok(())
}

/// `claude-hook`: forwards one Claude Code hook of the linked session's own agent to the hook
/// route. For `Stop` it prints the gate's hold as hook feedback, and for a `SessionStart`
/// after compaction the read-back text; other events print nothing. Hooks fired inside a
/// subagent, other `SessionStart` sources and unlisted events are not forwarded. Fails on
/// unreadable input or when ReviewQ does not answer; the caller ignores the failure so the
/// session is never broken by this hook.
pub(crate) async fn run_hook(daemon: &dyn DaemonClient) -> Result<(), Failure> {
    let Some(bound) = std::env::var_os("REVIEWQ_CLAUDE_LINKED") else {
        return Ok(());
    };
    let hook: HookInput = serde_json::from_slice(&read_input(INPUT_LIMIT)?)?;
    if bound != hook.session_id.as_str() || hook.agent_id.is_some() {
        return Ok(());
    }
    let session: AgentSessionId = hook.session_id.parse()?;
    let (event, answer) = match hook.hook_event_name.as_str() {
        "PermissionRequest" if hook.tool_name.as_deref() != Some("AskUserQuestion") => {
            (serde_json::json!({"kind": "permission_pending"}), None)
        }
        "Notification" if hook.notification_type.as_deref() == Some("permission_prompt") => {
            (serde_json::json!({"kind": "permission_pending"}), None)
        }
        "MessageDisplay" if hook.index == Some(0) || hook.final_chunk == Some(true) => {
            (serde_json::json!({"kind": "display"}), None)
        }
        "Stop" => (
            serde_json::json!({
                "kind": "stopping",
                "stopHookActive": hook.stop_hook_active.unwrap_or(false),
            }),
            Some(Answer::Gate),
        ),
        "SessionStart" if hook.source.as_deref() == Some("compact") => (
            serde_json::json!({"kind": "compacted"}),
            Some(Answer::Readback),
        ),
        _ => return Ok(()),
    };
    let transcript = hook.transcript_path.map(in_home).transpose()?;
    let body = serde_json::to_vec(&serde_json::json!({
        "context": {
            "protocolVersion": 1, "sessionId": session.as_str(), "cwd": hook.cwd.canonicalize()?,
            "agentHome": home()?.canonicalize()?, "transcript": transcript,
        },
        "classic": event,
    }))?;
    let reply = forward(daemon, routes::HOOK, body).await?;
    let Some(answer) = answer else {
        return Ok(());
    };
    if let Some(text) = answer.read(&reply)? {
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

/// The plugin's proof a request carried, which travels on as a header, never in a body or
/// argv. A request with none, from a session with no module yet, goes without it, and ReviewQ
/// refuses it for a session it stores.
fn plugin_proof(proof: Option<serde_json::Value>) -> Result<Option<RequestProof>, Failure> {
    match proof {
        None => Ok(None),
        Some(serde_json::Value::String(proof)) => Ok(Some(request_proof(proof))),
        Some(_) => Err("Invalid ReviewQ companion proof.".into()),
    }
}

/// The plugin's `proof`, which the request carries in its header.
fn request_proof(proof: String) -> RequestProof {
    RequestProof {
        value: proof,
        add: proof_headers,
    }
}

/// ReviewQ's key for a linked Claude session.
fn session_key(session: &AgentSessionId) -> Result<String, Failure> {
    Ok(DESCRIPTOR.session_key(session)?.to_string())
}
