//! Codex's commands: `reviewq link`, which links the conversation it runs in to a review, and
//! the hidden `codex-hook`, which carries Codex's `Stop` and post-compaction `SessionStart`
//! hooks to ReviewQ; with the session a command runs in and the two notices about ReviewQ's
//! hooks.

use std::io::Write;

use reviewq_core::providers::agents::commands::{
    AgentCommand, ArgKind, CommandArg, DaemonClient, DaemonRequest, RequestLimit, TerminalClaim,
};
use reviewq_protocol::ids::{AgentSessionId, PageCursor, ResourceId, TurnId};
use reviewq_protocol::tools::calls::{CompactionRequest, StopCheckRequest};
use serde::Deserialize;

use crate::commands::{Answer, Failure, INPUT_LIMIT, forward, read_input, text};
use crate::link::{HooksNotice, LinkReply, link_result, link_text};
use crate::providers::codex::descriptor::DESCRIPTOR;
use crate::providers::codex::routes::{self, REGISTRATION, REMINDER, STOP_CHECK};

/// `reviewq link <target>`, which a person runs in a Codex conversation. Its help line, as
/// printed, ends without a full stop.
pub(crate) const LINK: AgentCommand = AgentCommand {
    name: "link",
    about: Some("Link the current Codex terminal to an exact review without opening a browser"),
    args: &[CommandArg {
        name: "target",
        long: None,
        kind: ArgKind::Positional,
        help: None,
        choices: &[],
        requires: None,
        allow_hyphen_values: false,
    }],
    always_succeeds: false,
    // The command line requires the target.
    run: |input| {
        Box::pin(async move {
            let target = text(&input.args, "target").unwrap_or_default();
            link(&*input.daemon, target).await
        })
    },
};

/// `reviewq internal codex-hook`, which Codex's installed hooks run.
pub(crate) const HOOK: AgentCommand = AgentCommand {
    name: "codex-hook",
    about: None,
    args: &[],
    always_succeeds: true,
    run: |input| Box::pin(async move { codex_hook(&*input.daemon).await }),
};

/// Shown by `reviewq link` when Codex does not trust ReviewQ's hooks and could not be made
/// to, and by the installer when it could not make Codex trust them while no Codex `Stop`
/// hook has reported on this installation.
pub(crate) const HOOKS_PENDING: &str = "The ReviewQ hooks have not run in Codex yet: open /hooks in Codex to review and trust them. Until then ReviewQ still saves a review's findings and sections, the lead can still submit it, and a review that is not submitted still shows as unfinished; only the end-of-turn reminder and the reminder after compaction are missing.";

/// Shown by `reviewq link` when Codex trusts ReviewQ's hooks but ReviewQ has a reason to
/// believe the linked conversation does not run them and no hook has reported from it:
/// Codex's daemon holds it without them even after a reload, or it was created before ReviewQ
/// last wrote that trust and the daemon cannot show it. A Codex conversation loads its hooks when
/// Codex opens it, and ReviewQ reloads them only in the conversations the daemon holds.
pub(crate) const HOOKS_RESTART: &str = "ReviewQ's hooks may not run in this Codex conversation yet. Codex loads a conversation's hooks when it opens the conversation, and this one may have been opened before they were approved; it runs them once Codex opens it again, for example after Codex restarts. Until then it misses the end-of-turn reminder and the reminder after compaction.";

/// The longest reply to a link read.
const LINK_REPLY_LIMIT: usize = 16 * 1024;

/// The fields ReviewQ reads from a Codex hook input; Codex sends more.
#[derive(Deserialize)]
struct HookInput {
    session_id: String,
    hook_event_name: String,
    turn_id: Option<String>,
    #[serde(default)]
    stop_hook_active: bool,
    source: Option<String>,
}

/// `reviewq link <target>`: links the Codex conversation named by `CODEX_THREAD_ID` to the
/// review `target` names, then prints where to continue, the rule and what the person needs to
/// know about ReviewQ's hooks.
pub(crate) async fn link(daemon: &dyn DaemonClient, target: String) -> Result<(), Failure> {
    let thread: AgentSessionId = std::env::var("CODEX_THREAD_ID")
        .ok()
        .and_then(|id| id.parse().ok())
        .ok_or("Run reviewq link from inside the Codex conversation you want to link.")?;
    let mut cursor = None::<PageCursor>;
    let linked = loop {
        let body = serde_json::to_vec(&serde_json::json!({
            "protocolVersion": 1, "threadId": thread.as_str(), "target": target, "cursor": cursor
        }))?;
        let reply = daemon
            .post(DaemonRequest {
                path: routes::LINK.to_owned(),
                body,
                proof: None,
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
    println!(
        "{}",
        link_text(&daemon.browser_address()?, &linked, DESCRIPTOR.name)?
    );
    if let Some(rule) = &linked.rule {
        println!("\n{rule}");
    }
    match linked.hooks_notice {
        Some(HooksNotice::Pending) => println!("\n{HOOKS_PENDING}"),
        Some(HooksNotice::Restart) => println!("\n{HOOKS_RESTART}"),
        None => {}
    }
    Ok(())
}

/// `codex-hook`: sends `Stop` to the stop check and a `SessionStart` whose source is `compact`
/// to the reminder, one request each, and prints the answer: a held stop as
/// `{"decision":"block","reason":…}` on one line, a reminder as its text. Any other event is not
/// forwarded. Fails on unreadable input or when ReviewQ does not answer; the caller ignores the
/// failure so the Codex session is never broken by this hook.
pub(crate) async fn codex_hook(daemon: &dyn DaemonClient) -> Result<(), Failure> {
    let input: HookInput = serde_json::from_slice(&read_input(INPUT_LIMIT)?)?;
    let thread_id = ResourceId::new(&input.session_id).map_err(|_| "Invalid Codex thread.")?;
    let (path, body, answer) = match (input.hook_event_name.as_str(), input.source.as_deref()) {
        ("Stop", _) => (
            STOP_CHECK,
            serde_json::to_vec(&StopCheckRequest {
                thread_id,
                turn_id: input.turn_id.and_then(|id| TurnId::new(&id).ok()),
                stop_hook_active: input.stop_hook_active,
            })?,
            Answer::Gate,
        ),
        ("SessionStart", Some("compact")) => (
            REMINDER,
            serde_json::to_vec(&CompactionRequest { thread_id })?,
            Answer::Readback,
        ),
        _ => return Ok(()),
    };
    let reply = forward(daemon, path, body).await?;
    if let Some(text) = answer.read(&reply)? {
        let output = match answer {
            Answer::Gate => serde_json::json!({"decision": "block", "reason": text}).to_string(),
            Answer::Readback => text,
        };
        // Codex closed stdout: it gets nothing, and the hook still exits 0.
        let _ = writeln!(std::io::stdout().lock(), "{output}");
    }
    Ok(())
}

/// The Codex conversation and tool call this process runs inside, from `CODEX_THREAD_ID` and
/// `CODEX_TOOL_CALL_ID`, read in that order.
pub(crate) fn current_session() -> Result<TerminalClaim, &'static str> {
    let thread: AgentSessionId = std::env::var("CODEX_THREAD_ID")
        .ok()
        .and_then(|id| id.parse().ok())
        .ok_or("Run this command from the registered Codex conversation.")?;
    let call = std::env::var("CODEX_TOOL_CALL_ID")
        .ok()
        .and_then(|id| ResourceId::new(&id).ok())
        .ok_or("Run this command inside the original Codex tool call.")?;
    Ok(TerminalClaim {
        registration_route: REGISTRATION,
        body: serde_json::json!({"protocolVersion":1,"threadId":thread.as_str()}),
        call,
        unregistered: "This Codex conversation has no verified ReviewQ lead. Use reviewq link with the review target.",
    })
}
