//! `claude-bridge`: one request of the plugin to its route, with the session's context and
//! the plugin's proof added, and the reply printed for the plugin.

use reviewq_core::actions::{DECLARE, RECONCILE};
use reviewq_core::providers::agents::commands::{
    AgentCommand, ArgKind, CommandArg, DaemonClient, DaemonRequest, RequestLimit,
};
use reviewq_protocol::ids::AgentSessionId;
use reviewq_protocol::reply::ErrorCode;
use reviewq_protocol::tools::Tool;
use reviewq_utils::text::with_full_stop;
use serde::Deserialize;

use super::tool_calls::{managing_call, reviewing_call};
use super::{home, plugin_proof, session_key};
use crate::commands::{Failure, read_input, text};
use crate::providers::claude::descriptor::DESCRIPTOR;
use crate::providers::claude::plugin_sessions::{
    ClaudeHost, ClaudeQuestionAnswers, claude_answer_digest,
};
use crate::providers::claude::routes::{
    DELIVERY_CHECK, HEARTBEAT, HOOK, INTERRUPT, QUESTION, QUESTION_FINISHED,
};

/// Largest input of the heartbeat, the delivery check, the hook and an action's read-back.
const SESSION_INPUT_LIMIT: usize = 16_384;
/// Largest input of a held question.
const QUESTION_INPUT_LIMIT: usize = 64 * 1024;
/// Largest input of a question's end, which carries the answers.
const QUESTION_FINISHED_INPUT_LIMIT: usize = 128 * 1024;
/// Largest input of an action's declaration.
const ACTION_INPUT_LIMIT: usize = 80 * 1024;
/// Largest reply printed for the plugin.
const REPLY_LIMIT: usize = 256 * 1024;

/// `reviewq internal claude-bridge <operation> <session-id>`, which the plugin runs for each
/// of its requests.
pub(crate) const BRIDGE: AgentCommand = AgentCommand {
    name: "claude-bridge",
    about: None,
    args: &[
        CommandArg {
            name: "operation",
            long: None,
            kind: ArgKind::Positional,
            help: None,
            choices: &BridgeOperation::NAMES,
            requires: None,
            allow_hyphen_values: false,
        },
        CommandArg {
            name: "session_id",
            long: None,
            kind: ArgKind::Positional,
            help: None,
            choices: &[],
            requires: None,
            allow_hyphen_values: false,
        },
    ],
    always_succeeds: false,
    // The command line requires both and takes only the operations' names.
    run: |input| {
        Box::pin(async move {
            let name = text(&input.args, "operation").unwrap_or_default();
            let operation = BridgeOperation::ALL
                .into_iter()
                .find_map(|(operation, known)| (known == name).then_some(operation))
                .ok_or("unknown operation")?;
            let session_id = text(&input.args, "session_id").unwrap_or_default();
            run_bridge(&*input.daemon, operation, session_id).await
        })
    },
};

/// The plugin's requests, each the value of `claude-bridge`'s first argument.
#[derive(Clone, Copy)]
pub(crate) enum BridgeOperation {
    Heartbeat,
    DeliveryCheck,
    Hook,
    Question,
    QuestionFinished,
    Interrupt,
    Action,
    ActionStatus,
    Ledger,
    Manage,
}

impl BridgeOperation {
    /// Each operation with its name as `claude-bridge` takes it, in the order the help lists
    /// them.
    pub(crate) const ALL: [(Self, &'static str); 10] = [
        (Self::Heartbeat, "heartbeat"),
        (Self::DeliveryCheck, "delivery-check"),
        (Self::Hook, "hook"),
        (Self::Question, "question"),
        (Self::QuestionFinished, "question-finished"),
        (Self::Interrupt, "interrupt"),
        (Self::Action, "action"),
        (Self::ActionStatus, "action-status"),
        (Self::Ledger, "ledger"),
        (Self::Manage, "manage"),
    ];

    /// The operations' names, in the same order.
    pub(crate) const NAMES: [&'static str; 10] = {
        let mut names = [""; 10];
        let mut index = 0;
        while index < names.len() {
            names[index] = Self::ALL[index].1;
            index += 1;
        }
        names
    };
}

/// The reason in a refusal's reply.
#[derive(Deserialize)]
struct Refusal {
    error: Reason,
}

#[derive(Deserialize)]
struct Reason {
    message: String,
}

/// The error code in a refusal's reply.
#[derive(Deserialize)]
struct CodedRefusal {
    error: Code,
}

#[derive(Deserialize)]
struct Code {
    code: ErrorCode,
}

/// `claude-bridge <operation> <session>`: reads the plugin's request for the Claude session
/// `session_id` from standard input, adds the session's context, or its key for an action, and
/// sends the plugin's proof as its header; then prints the reply's body, or fails with the
/// sentence for a refusal. A tool call goes to its tool's route instead.
pub(crate) async fn run_bridge(
    daemon: &dyn DaemonClient,
    operation: BridgeOperation,
    session_id: String,
) -> Result<(), Failure> {
    let session: AgentSessionId = session_id.parse()?;
    let (path, limit) = match operation {
        BridgeOperation::Ledger => return reviewing_call(daemon, &session).await,
        BridgeOperation::Manage => return managing_call(daemon).await,
        BridgeOperation::Heartbeat => (HEARTBEAT, SESSION_INPUT_LIMIT),
        BridgeOperation::DeliveryCheck => (DELIVERY_CHECK, SESSION_INPUT_LIMIT),
        BridgeOperation::Hook => (HOOK, SESSION_INPUT_LIMIT),
        BridgeOperation::Question => (QUESTION, QUESTION_INPUT_LIMIT),
        BridgeOperation::QuestionFinished => (QUESTION_FINISHED, QUESTION_FINISHED_INPUT_LIMIT),
        BridgeOperation::Interrupt => (INTERRUPT, SESSION_INPUT_LIMIT),
        BridgeOperation::Action => (DECLARE, ACTION_INPUT_LIMIT),
        BridgeOperation::ActionStatus => (RECONCILE, SESSION_INPUT_LIMIT),
    };
    let mut payload: serde_json::Value = serde_json::from_slice(&read_input(limit)?)?;
    let fields = payload
        .as_object_mut()
        .ok_or("Invalid ReviewQ companion payload.")?;
    if fields.contains_key("context") {
        return Err("ReviewQ companion context is supplied by the client.".into());
    }
    let proof = fields.remove("proof");
    if matches!(operation, BridgeOperation::QuestionFinished) {
        fields.remove("answerDigest");
        if let Some(answers) = fields.remove("answers")
            && let Ok(answers) = serde_json::from_value::<ClaudeQuestionAnswers>(answers)
            && let Some(digest) = claude_answer_digest(&answers)
        {
            fields.insert(
                "answerDigest".into(),
                serde_json::Value::String(digest.to_string()),
            );
        }
    }
    match operation {
        BridgeOperation::Action | BridgeOperation::ActionStatus => {
            fields.insert("sessionKey".into(), session_key(&session)?.into());
        }
        _ => {
            fields.insert(
                "context".into(),
                serde_json::json!({
                    "protocolVersion": 1,
                    "sessionId": session.as_str(),
                    "cwd": std::env::current_dir()?.canonicalize()?,
                    "agentHome": home()?.canonicalize()?,
                }),
            );
        }
    }
    if matches!(operation, BridgeOperation::Heartbeat) {
        fields.insert("host".into(), host());
    }
    let proof = plugin_proof(proof)?;
    let body = serde_json::to_vec(&payload)?;
    // A held question, a request held for a stop and an action wait as long as the service
    // takes; every other request keeps the client's own limit.
    let per_try = match operation {
        BridgeOperation::Question
        | BridgeOperation::Interrupt
        | BridgeOperation::Action
        | BridgeOperation::ActionStatus => RequestLimit::Unbounded,
        _ => RequestLimit::Client,
    };
    let request = DaemonRequest {
        path: path.to_owned(),
        body,
        proof,
        reply_limit: REPLY_LIMIT,
        per_try,
    };
    let reply = match operation {
        // `track_action` answers within its tool's deadline, the one limit on the call, so a
        // slow GitLab read ends with its message.
        BridgeOperation::Action | BridgeOperation::ActionStatus => {
            let deadline = Tool::TrackAction.deadline();
            tokio::time::timeout(deadline.limit, daemon.post(request))
                .await
                .map_err(|_| deadline.timed_out)??
        }
        _ => daemon.post(request).await?,
    };
    if !(200..300).contains(&reply.status) {
        let detail = match operation {
            BridgeOperation::Action => action_refusal(true, &reply.body),
            BridgeOperation::ActionStatus => action_refusal(false, &reply.body),
            BridgeOperation::DeliveryCheck => {
                return Err(refused("ReviewQ did not authorize this delivery", &reply.body).into());
            }
            _ => match reply.status {
                404 => "This Claude session has no verified ReviewQ binding.".to_owned(),
                409 => "Another ReviewQ companion owns this Claude session.".to_owned(),
                412 => "Reload the ReviewQ plugin in this Claude session.".to_owned(),
                _ => {
                    let what = "ReviewQ could not record this Claude session observation";
                    return Err(refused(what, &reply.body).into());
                }
            },
        };
        return Err(detail.into());
    }
    println!("{}", String::from_utf8(reply.body)?);
    Ok(())
}

/// The process hosting the Claude session, which is the helper's parent, for a heartbeat:
/// `{pid,startTime,bootId,pidNamespace}`, or null when it cannot be read. It replaces any
/// `host` the plugin sent.
fn host() -> serde_json::Value {
    ClaudeHost::parent().map_or(serde_json::Value::Null, |host| {
        serde_json::json!({
            "pid": host.pid,
            "startTime": host.start_time,
            "bootId": host.boot_id,
            "pidNamespace": host.pid_namespace,
        })
    })
}

/// `what` the service refused, with the error class it answered, for a debug log.
fn refused(what: &str, reply: &[u8]) -> String {
    let reason = serde_json::from_slice::<Refusal>(reply).map(|refusal| refusal.error.message);
    match reason {
        Ok(reason) => format!("{what}. {}", with_full_stop(&reason)),
        Err(_) => format!("{what}."),
    }
}

/// What the model reads when ReviewQ refuses `track_action`, from the refusal's error code:
/// a declaration when `declare`, else a reconcile. A refused declaration stores nothing. A call
/// the transcript records under another ReviewQ tool's name, from a plugin loaded before the
/// current tools, reads Claude Code's `outdated_tool_reply`, as an unknown ledger tool does.
fn action_refusal(declare: bool, reply: &[u8]) -> String {
    let code = serde_json::from_slice::<CodedRefusal>(reply).map(|refusal| refusal.error.code);
    let text = match (code, declare) {
        (Ok(ErrorCode::InvalidRequest), true) => {
            "ReviewQ refused this declaration, so nothing was recorded. It needs intent and reviewedSha, the merge request's full head SHA; comments and both take 1 to 50 distinct comments, and approval and cancel take none. Correct it and declare the action again."
        }
        (Ok(ErrorCode::InvalidRequest), false) => {
            "ReviewQ could not read this reconcile call. Reload the ReviewQ plugin in this Claude session."
        }
        (Ok(ErrorCode::Unauthorized), _) => {
            "ReviewQ did not accept the plugin's credential. Check the installed service and plugin."
        }
        // The call came from a ReviewQ tool by a name other than the current one: this session
        // still holds the tools of an earlier plugin.
        (Ok(ErrorCode::OutdatedTool), _) => DESCRIPTOR.texts.outdated_tool_reply,
        (Ok(ErrorCode::Forbidden), _) => {
            "ReviewQ takes a publication action only in a turn that the user's latest instruction started, typed in this conversation or sent from ReviewQ. This turn did not start that way, so nothing was recorded. Ask the user for the instruction."
        }
        (Ok(ErrorCode::NotFound), true) => {
            "ReviewQ found no open {TRACK_ACTION} call in the current turn of this conversation's linked review, or a comment names a discussion that is not on the merge request, so nothing was recorded."
        }
        (Ok(ErrorCode::NotFound), false) => {
            "ReviewQ found no open {TRACK_ACTION} call in the current turn of this conversation's linked review."
        }
        (Ok(ErrorCode::StaleRevision), true) => {
            "The merge request no longer matches this declaration: it is not open at reviewedSha, or ReviewQ's settings changed. Nothing was recorded. Read the merge request again before declaring the action."
        }
        (Ok(ErrorCode::StaleRevision), false) => {
            "The action changed while ReviewQ checked it. Call {TRACK_ACTION} with operation reconcile again to read it."
        }
        (Ok(ErrorCode::Conflict), true) => {
            "Something newer stands in this declaration's way: the merge request is not open, the user has a newer instruction waiting, a later action is declared, or this turn changed while ReviewQ checked it. Nothing was recorded. Call {TRACK_ACTION} with operation reconcile to read the current action."
        }
        (Ok(ErrorCode::Conflict), false) => {
            "The merge request or the GitLab user changed since the action was declared, the user has a newer instruction waiting, or this turn changed while ReviewQ checked it."
        }
        (Ok(ErrorCode::IdempotencyConflict), _) => {
            "This {TRACK_ACTION} call already declared a different action, so nothing new was recorded. Call {TRACK_ACTION} with operation reconcile to read it."
        }
        (Ok(ErrorCode::PayloadTooLarge), _) => {
            "This action, or the transcript entry ReviewQ read to check it, is larger than ReviewQ accepts."
        }
        (Ok(ErrorCode::Busy), _) => {
            "ReviewQ cannot settle this action yet, so nothing was recorded. Call {TRACK_ACTION} again in a moment."
        }
        (Ok(ErrorCode::Unavailable), _) => {
            "ReviewQ could not read GitLab or this conversation's transcript, or the merge request's project is no longer configured, so it could not check the action. Check the GitLab connection and project settings, then call {TRACK_ACTION} again."
        }
        _ => {
            "ReviewQ failed while checking this action. Call {TRACK_ACTION} with operation reconcile before declaring the action again."
        }
    };
    // Each sentence names the tool by its one constant.
    text.replace("{TRACK_ACTION}", Tool::TrackAction.name())
}
