//! An agent's commands as plain data, which the command-line program turns into its own
//! subcommands and runs; what the program learns from an agent's own environment; and how an
//! agent's steps outside the service reach it.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::ResourceId;

use crate::Result;
use crate::providers::agents::routes::HeaderMap;

/// Why a command or a request to the service failed; printed as it is.
pub type CommandError = Box<dyn std::error::Error + Send + Sync>;

/// One argument of an agent's command, declared in the order the help lists it.
pub struct CommandArg {
    /// The argument's ID, by which `CommandArgs` gives its value; its value name is this in
    /// upper case.
    pub name: &'static str,
    /// The long flag, without its dashes; `None` for a positional argument.
    pub long: Option<&'static str>,
    pub kind: ArgKind,
    /// The help line, byte for byte.
    pub help: Option<&'static str>,
    /// The values the argument takes; empty for any value.
    pub choices: &'static [&'static str],
    /// The argument this one needs beside it.
    pub requires: Option<&'static str>,
    /// Whether a value may begin with a hyphen.
    pub allow_hyphen_values: bool,
}

/// What an argument holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArgKind {
    /// A required text by position.
    Positional,
    /// A flag that holds no value.
    Flag,
    /// A flag followed by a text.
    Value,
    /// A flag followed by a path, which need not be text.
    Path,
}

/// The values of a command's arguments, by `CommandArg::name`: a flag is there only when it
/// was given.
pub struct CommandArgs(BTreeMap<&'static str, OsString>);

impl CommandArgs {
    /// The value of the argument `name`, when it was given.
    pub fn one(&self, name: &str) -> Option<&OsStr> {
        self.0.get(name).map(OsString::as_os_str)
    }

    /// Whether the flag `name` was given.
    pub fn flag(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }
}

impl FromIterator<(&'static str, OsString)> for CommandArgs {
    fn from_iter<I: IntoIterator<Item = (&'static str, OsString)>>(values: I) -> Self {
        Self(values.into_iter().collect())
    }
}

/// One command an agent declares: under `reviewq internal` (hidden) or at the top level
/// (visible).
pub struct AgentCommand {
    pub name: &'static str,
    /// The help line of a visible command, byte for byte.
    pub about: Option<&'static str>,
    pub args: &'static [CommandArg],
    /// Exits 0 whatever happens, so it never breaks the agent's session.
    pub always_succeeds: bool,
    pub run: fn(CommandInput) -> BoxFuture<'static, Result<(), CommandError>>,
}

/// What a command runs with.
pub struct CommandInput {
    /// ReviewQ's data directory, as the global `--data-dir` chose it.
    pub data_dir: PathBuf,
    pub args: CommandArgs,
    pub daemon: Arc<dyn DaemonClient>,
}

/// What a command run inside an agent's session proves about it: the route that tells its
/// registered lead, the body that names the session there, and the tool call the command runs
/// inside.
pub struct TerminalClaim {
    /// The path under `/api/v1` the body is posted to, the agent's own constant.
    pub registration_route: &'static str,
    pub body: serde_json::Value,
    pub call: ResourceId,
    /// Printed when the route refuses.
    pub unregistered: &'static str,
}

/// The running service, as the command-line program reaches it for an agent.
pub trait DaemonClient: Send + Sync {
    /// The signed status check, then one POST of the request's body to its path under
    /// `/api/v1`, with the bridge credential and, when given, the session proof. Fails when the
    /// service is not this installation's ready service or either request fails; a refusal is
    /// a reply with its status.
    fn post(&self, request: DaemonRequest) -> BoxFuture<'_, Result<DaemonReply, CommandError>>;

    /// One signed GET of a path under `/api/v1` that the agent declares, such as its hooks
    /// route; the reply's bytes, read up to the route's declared `reply_limit`.
    fn control_get(
        &self,
        path: &'static str,
        reply_limit: usize,
    ) -> BoxFuture<'_, Result<Vec<u8>, CommandError>>;

    /// The dashboard's address, for a link's URL.
    fn browser_address(&self) -> Result<String, CommandError>;
}

/// One POST an agent's command makes.
pub struct DaemonRequest {
    /// The route's path under `/api/v1`, a constant of the folder that declares it.
    pub path: String,
    pub body: Vec<u8>,
    /// The session proof the agent's plugin carries, sent in its header.
    pub proof: Option<RequestProof>,
    /// The longest reply read.
    pub reply_limit: usize,
    /// How long each request may take, the status check's included.
    pub per_try: RequestLimit,
}

/// A session proof and the agent's own way of adding it to a request's headers, which refuses
/// a proof of the wrong form.
pub struct RequestProof {
    pub value: String,
    pub add: fn(&mut HeaderMap, &str) -> Result<()>,
}

/// How long one request of a command may take.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestLimit {
    /// The client's own limit.
    Client,
    /// This long.
    Within(Duration),
    /// No limit: the wait around the call bounds it, and a held question has none.
    Unbounded,
}

/// The service's answer to a `DaemonRequest`.
pub struct DaemonReply {
    pub status: u16,
    pub body: Vec<u8>,
}
