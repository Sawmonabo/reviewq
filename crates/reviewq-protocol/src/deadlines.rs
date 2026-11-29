//! How long ReviewQ takes at most to answer one call of a tool a model calls, on either host,
//! and what the model reads when it does not answer in time.

use std::sync::LazyLock;
use std::time::Duration;

use crate::actions::TRACK_POSTING;
use crate::ledger::LedgerTool;
use crate::mcp::ManagementTool;

/// The least time ReviewQ counts on a host giving one call of a tool on its MCP server before
/// the host ends the call with its own timeout, which tells the model nothing about what
/// ReviewQ did. Codex 0.172.0 waits for the server's `tool_timeout_sec`, 300 seconds when it is
/// unset, and ReviewQ's Codex plugin sets none; ReviewQ still answers within 60 seconds, the
/// limit HTTP MCP clients such as Claude Code apply by default.
const HOST_TOOL_TIMEOUT: Duration = Duration::from_secs(60);

/// How much longer than a tool's deadline the Claude plugin waits for the bridge process, which
/// gives the service the deadline (a management call a few seconds more, so the service's own
/// late answer reaches it) and then prints ReviewQ's own sentence. No host limit
/// binds a call of the plugin's own tools: Claude Code's hook budget does not count "a
/// `tool.call` or `tool.run` hook on a tool its own plugin registered", so the plugin's wait on
/// `$.process.run` is the only limit. The margin covers the process's start, its endpoint read
/// and its reply on a loaded machine, where a stalled disk can hold any of them for seconds.
const PLUGIN_MARGIN: Duration = Duration::from_secs(30);

/// A call that reads, or files one record.
const SHORT: Duration = Duration::from_secs(30);
/// A call that publishes a report version, reads GitLab or starts native work. It is the
/// longest tool deadline, so it is also how long any ReviewQ call waits for its turn
/// (`reviewq_app::wait::LONGEST`, which the MCP server checks is this value).
pub const LONG: Duration = Duration::from_secs(55);

/// How long the MCP server waits for room to hold a request before it answers busy without
/// running it. The wait counts toward the call's own deadline, so it gets the shortest one.
pub const ADMISSION_LIMIT: Duration = SHORT;

// ReviewQ's answer, not the host's timeout, ends every call, with time left to carry it back.
const _: () = assert!(LONG.as_secs() + 5 <= HOST_TOOL_TIMEOUT.as_secs());

/// What the model reads when a reviewing call that saves something passes its deadline;
/// `read_draft` only reads, so it gets the read's sentence. The service may still have stored
/// the call, so a blind repeat of a revision-guarded call would be refused as stale.
static SAVE_TIMED_OUT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "ReviewQ did not answer this call in time, but it may have stored it. Read what is saved with {} before repeating the call.",
        LedgerTool::ReadDraft.name()
    )
});
/// What the model reads when a management call that changes something passes its deadline.
/// Each such call carries a `submissionId`, and a repeat with the same one returns the stored
/// outcome instead of acting twice.
static CHANGE_TIMED_OUT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "ReviewQ did not answer this call in time, but it may have stored it. Read the review with {} before repeating the call, and repeat it only with the same submissionId.",
        ManagementTool::GetReview.name()
    )
});
/// What the model reads when `track_posting` passes its deadline.
static ACTION_TIMED_OUT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "ReviewQ did not answer this action in time, but it may have recorded it. Call {TRACK_POSTING} with operation reconcile before declaring the action again."
    )
});
/// What the model reads when a call's deadline passes before ReviewQ started it: it was still
/// waiting for its turn behind other calls. Nothing ran, so the call can be repeated as it is.
pub const NOT_STARTED: &str = "ReviewQ was busy with other calls and did not start this one in time, so nothing was stored. Repeat the call as it is.";
/// What the model reads when a read passes its deadline.
const READ_TIMED_OUT: &str =
    "ReviewQ did not answer this call in time. The call changes nothing, so it can be repeated.";

/// How long ReviewQ takes at most to answer one call of a tool, and the sentence the model
/// reads in its place when that time passes.
#[derive(Clone, Copy, Debug)]
pub struct ToolDeadline {
    pub limit: Duration,
    pub timed_out: &'static str,
}

impl ToolDeadline {
    /// How long the Claude plugin waits for the bridge's answer to a call of this tool.
    pub fn plugin_wait(&self) -> Duration {
        self.limit + PLUGIN_MARGIN
    }
}

/// The deadline of the tool a host lists as `name`: a reviewing tool, a management tool of the
/// MCP server, or the Claude plugin's `track_posting`. The MCP server answers a call within it
/// from the call's arrival, admission and the wait for a turn included, and so does the
/// Claude bridge's management route. The Claude bridge waits that long for the status check
/// and request of a reviewing call or `track_posting` together, and 5 seconds longer for a
/// management call, so the service's own answer reaches it. `submit_review` publishes a
/// version, so it gets the longer limit, and so does every call that reads GitLab or starts
/// native work. A name ReviewQ does not serve gets a read's deadline; its call is refused at
/// once.
pub fn tool_deadline(name: &str) -> ToolDeadline {
    let (limit, timed_out) = match (LedgerTool::from_name(name), ManagementTool::from_name(name)) {
        (Some(LedgerTool::SubmitReview), _) => (LONG, SAVE_TIMED_OUT.as_str()),
        (Some(LedgerTool::ReadDraft), _) => (SHORT, READ_TIMED_OUT),
        (Some(_), _) => (SHORT, SAVE_TIMED_OUT.as_str()),
        (None, Some(tool)) if tool.changes() => (LONG, CHANGE_TIMED_OUT.as_str()),
        (None, Some(_)) => (SHORT, READ_TIMED_OUT),
        (None, None) if name == TRACK_POSTING => (LONG, ACTION_TIMED_OUT.as_str()),
        (None, None) => (SHORT, READ_TIMED_OUT),
    };
    ToolDeadline { limit, timed_out }
}
