//! `reviewq action`: records or reconciles publication intent for the registered lead of the
//! agent session this process runs in.

use std::path::PathBuf;

use clap::{Args, Subcommand, ValueEnum};
use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::actions::{DECLARE, RECONCILE};
use reviewq_core::providers::agents::commands::TerminalClaim;
use reviewq_protocol::api::actions as dto;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::tools::action::Declaration;
use serde_json::Value;

use crate::client::{self, Context};
use crate::install::folders::data_dir;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// An isolated service to act on in place of the data directory's.
#[derive(Args)]
pub(crate) struct Scope {
    #[arg(long, global = true, conflicts_with = "profile")]
    runtime_root: Option<PathBuf>,
    #[arg(long, global = true, requires = "runtime_root")]
    port: Option<u16>,
}

#[derive(Subcommand)]
pub(crate) enum Action {
    /// Record the current user's exact publication instruction.
    Declare {
        #[arg(long, value_enum)]
        intent: Intent,
        #[arg(long)]
        reviewed_sha: GitSha,
        #[arg(long, value_name = "JSON")]
        comments_file: Option<PathBuf>,
    },
    Reconcile,
}

#[derive(Clone, Copy, ValueEnum)]
pub(crate) enum Intent {
    Comments,
    Approval,
    Both,
    Cancel,
}

impl From<Intent> for dto::Intent {
    fn from(value: Intent) -> Self {
        match value {
            Intent::Comments => Self::Comments,
            Intent::Approval => Self::Approval,
            Intent::Both => Self::Both,
            Intent::Cancel => Self::Cancel,
        }
    }
}

pub(crate) async fn execute(
    profile: Option<PathBuf>,
    scope: Scope,
    command: Action,
) -> Result<(), Failure> {
    let context = connect(profile, scope).await?;
    let (route, body) = match command {
        Action::Declare {
            intent,
            reviewed_sha,
            comments_file,
        } => {
            let comments = comments_file
                .as_deref()
                .map(|path| client::json_file(path, 64 * 1024))
                .transpose()?
                .unwrap_or_default();
            let command = dto::DeclareCommand {
                session_key: context.session.clone(),
                call_id: context.call.clone(),
                turn_id: None,
                request_entry_id: None,
                declaration: Declaration {
                    intent: intent.into(),
                    reviewed_sha: GitSha::new(reviewed_sha.as_str())
                        .map_err(|_| "Invalid reviewed SHA.")?,
                    comments,
                },
            };
            (format!("/api/v1{DECLARE}"), serde_json::to_vec(&command)?)
        }
        Action::Reconcile => (
            format!("/api/v1{RECONCILE}"),
            serde_json::to_vec(&dto::ReconcileCommand {
                session_key: context.session.clone(),
                call_id: context.call.clone(),
            })?,
        ),
    };
    let reply: Value = context
        .post(&route, &body)
        .await
        .map_err(|error| error.report("publication state", &context.session))?;
    client::print(&reply)
}

/// Connects to the active service as the registered lead of the agent session this process
/// runs in, which the first agent that finds its session names.
async fn connect(profile: Option<PathBuf>, scope: Scope) -> Result<Context, Failure> {
    let claim = current_session()?;
    if scope
        .runtime_root
        .as_ref()
        .is_some_and(|path| !path.is_absolute())
    {
        return Err("The isolated runtime root must be absolute.".into());
    }
    let profile = data_dir(scope.runtime_root.or(profile))?;
    Context::connect(&profile, scope.port, claim).await
}

/// The session the first agent in list order finds this process running in. When none does,
/// the sentence of the first agent that looked.
fn current_session() -> Result<TerminalClaim, &'static str> {
    let mut refusal = None;
    for read in AGENT_PROVIDERS
        .iter()
        .filter_map(|agent| agent.current_session)
    {
        match read() {
            Ok(claim) => return Ok(claim),
            Err(sentence) => {
                refusal.get_or_insert(sentence);
            }
        }
    }
    Err(refusal.unwrap_or("Run this command from an agent's conversation."))
}
