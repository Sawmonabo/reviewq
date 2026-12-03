//! What every agent's hidden commands share: reading the hook or plugin input within a limit,
//! forwarding a hook to ReviewQ, and reading ReviewQ's answer to it.

use std::io::Read;
use std::time::Duration;

use reviewq_core::providers::agents::commands::{
    CommandArgs, DaemonClient, DaemonRequest, RequestLimit,
};
use reviewq_protocol::reply::Success;
use reviewq_protocol::tools::calls::{CompactionReply, StopCheckReply};

/// One hook request, connection included.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// The status check and the hook request together. Both agents stop a hook after 5 seconds.
pub(crate) const TOTAL_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest hook input read. A `Stop` input can carry the turn's whole last message, and a
/// larger input is not forwarded.
pub(crate) const INPUT_LIMIT: usize = 4 * 1024 * 1024;
/// Largest hook reply: a read-back of at most 8,000 bytes of UTF-8 inside the envelope.
pub(crate) const REPLY_LIMIT: usize = 64 * 1024;

/// What a command fails with; the caller prints it or, for a hook, ignores it.
pub(crate) type Failure = Box<dyn std::error::Error + Send + Sync>;

/// The answer a forwarded hook expects from ReviewQ.
#[derive(Clone, Copy)]
pub(crate) enum Answer {
    /// A `Stop` hook: a `StopCheckReply` that may keep the turn open.
    Gate,
    /// A `SessionStart` hook after compaction: a `CompactionReply` for the model's context.
    Readback,
}

impl Answer {
    /// The text the reply asks the agent to act on: for a block with a reason, the reason,
    /// which each agent prints in its own form; for a read-back, its text. `None` when the
    /// reply allows the turn to end or carries no text. Fails when `reply` is not the expected
    /// envelope.
    pub(crate) fn read(self, reply: &[u8]) -> Result<Option<String>, Failure> {
        Ok(match self {
            Self::Gate => match serde_json::from_slice::<Success<StopCheckReply>>(reply)?.data {
                StopCheckReply {
                    block: true,
                    reason: Some(reason),
                } if !reason.is_empty() => Some(reason),
                StopCheckReply { .. } => None,
            },
            Self::Readback => {
                let CompactionReply { text } =
                    serde_json::from_slice::<Success<CompactionReply>>(reply)?.data;
                (!text.is_empty()).then_some(text)
            }
        })
    }
}

/// Posts a hook's `body` to the route `path` once, after the status check, and returns the
/// reply's body. Fails when the service is not running, the listener is not this
/// installation's ready service, either request takes longer than `REQUEST_TIMEOUT` or both
/// together longer than `TOTAL_TIMEOUT`, or ReviewQ refuses the hook; a hook command then
/// prints nothing.
pub(crate) async fn forward(
    daemon: &dyn DaemonClient,
    path: &str,
    body: Vec<u8>,
) -> Result<Vec<u8>, Failure> {
    let reply = tokio::time::timeout(
        TOTAL_TIMEOUT,
        daemon.post(DaemonRequest {
            path: path.to_owned(),
            body,
            proof: None,
            reply_limit: REPLY_LIMIT,
            per_try: RequestLimit::Within(REQUEST_TIMEOUT),
        }),
    )
    .await
    .map_err(|_| "ReviewQ did not answer the hook in time.")??;
    if !(200..300).contains(&reply.status) {
        return Err("ReviewQ refused the hook.".into());
    }
    Ok(reply.body)
}

/// The value of the text argument `name`, when it was given. The command line reads a
/// positional argument or a flag's value as text, so only a value that is not one fails.
pub(crate) fn text(args: &CommandArgs, name: &str) -> Result<Option<String>, Failure> {
    args.one(name)
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("The argument {name} is not text.").into())
        })
        .transpose()
}

/// Reads all of stdin, refusing more than `limit` bytes.
pub(crate) fn read_input(limit: usize) -> Result<Vec<u8>, Failure> {
    read_within(limit)?.ok_or_else(|| "ReviewQ companion input exceeds its limit.".into())
}

/// Reads all of stdin, or returns `None` when it holds more than `limit` bytes. Past the
/// limit the rest is read and discarded, so memory stays within `limit` and the writer never
/// meets a closed pipe.
pub(crate) fn read_within(limit: usize) -> Result<Option<Vec<u8>>, Failure> {
    let mut stdin = std::io::stdin().lock();
    let mut input = Vec::new();
    (&mut stdin)
        .take((limit + 1) as u64)
        .read_to_end(&mut input)?;
    if input.len() > limit {
        std::io::copy(&mut stdin, &mut std::io::sink())?;
        return Ok(None);
    }
    Ok(Some(input))
}
