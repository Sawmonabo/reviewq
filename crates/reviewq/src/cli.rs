use std::path::PathBuf;
use std::sync::Arc;

use clap::builder::PossibleValuesParser;
use clap::{
    Arg, ArgAction, ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand,
    value_parser,
};
use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::commands::{
    AgentCommand, ArgKind, CommandArg, CommandArgs, CommandInput,
};
use reviewq_protocol::ids::{GitSha, NotificationId, SubmissionId};

use crate::{install, native_client, runtime, service, start_door};

mod action;
mod workflow;
mod workspace;

/// Where the agents' visible commands list in `reviewq --help`: between `refresh` and
/// `review`.
const AGENT_COMMANDS: usize = 10;
/// Where the agents' hidden commands start in `reviewq internal --help`: after the program's
/// own.
const AGENT_HIDDEN_COMMANDS: usize = 3;

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Parser)]
#[command(
    version,
    about = "Work with registered reviews and their native conversations"
)]
struct CommandLine {
    #[arg(long, global = true)]
    profile: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Install or update the user service from a local release.
    #[command(display_order = 0)]
    Install {
        #[arg(long, value_name = "DIRECTORY")]
        from: PathBuf,
    },
    /// Start the installed user service.
    #[command(display_order = 1)]
    Start,
    /// Stop the installed user service.
    #[command(display_order = 2)]
    Stop,
    /// Read recent entries from the installed user's service journal.
    #[command(display_order = 3)]
    Logs,
    /// Send one local test notification.
    #[command(display_order = 4)]
    NotifyTest,
    /// Remove the installed application. Keeps private review data unless --delete-data.
    #[command(display_order = 5)]
    Uninstall {
        /// Also delete ReviewQ's reviews, reports, settings and saved tokens once everything
        /// else is removed.
        #[arg(long)]
        delete_data: bool,
        /// Refuse unless the install record names this store; set by the dashboard's job.
        #[arg(long, hide = true, value_name = "STORE")]
        expect_store: Option<String>,
    },
    /// Serve the dashboard and API in the foreground.
    #[command(display_order = 6)]
    Serve(Serve),
    /// Open the local dashboard in a browser.
    #[command(display_order = 7)]
    Open(Open),
    /// Check the identity and readiness of the running service.
    #[command(display_order = 8)]
    Status,
    /// Refresh the queue from configured sources.
    #[command(display_order = 9)]
    Refresh,
    /// Record a local decision at the exact listed merge-request head.
    #[command(display_order = 11)]
    Review {
        target: String,
        sha: GitSha,
        #[arg(value_enum)]
        disposition: workspace::Disposition,
        /// Reuse this ID to recover an earlier decision response.
        #[arg(long)]
        submission_id: Option<SubmissionId>,
    },
    /// Mark only the named notification receipts as read.
    #[command(display_order = 12)]
    Ack {
        #[arg(required = true, num_args = 1..=2000)]
        ids: Vec<NotificationId>,
    },
    /// Record or reconcile publication intent for the current registered lead.
    #[command(display_order = 13)]
    Action {
        #[command(flatten)]
        scope: workflow::Profile,
        #[command(subcommand)]
        command: action::Action,
    },
    #[command(subcommand, hide = true)]
    Internal(Internal),
    /// Answer one connection to the start door; run by `reviewq-start@.service`.
    #[command(hide = true)]
    StartDoor,
}

#[derive(Subcommand)]
enum Internal {
    VerifyBundle {
        directory: PathBuf,
    },
    /// Print the headers an agent host's MCP client sends to ReviewQ, with the agent key.
    McpHeaders,
    /// Write a release folder from this program and a built web folder.
    BuildRelease {
        #[arg(long, value_name = "DIRECTORY")]
        web: PathBuf,
        #[arg(long, value_name = "COMMIT")]
        source: String,
        #[arg(value_name = "OUTPUT-PARENT")]
        output: Option<PathBuf>,
    },
}

#[derive(Args)]
pub(crate) struct Serve {
    #[arg(long, hide = true, conflicts_with_all = ["web", "port", "validation"])]
    pub(crate) managed: bool,
    #[arg(long, value_name = "DIR")]
    pub(crate) web: Option<PathBuf>,
    #[arg(long)]
    pub(crate) port: Option<u16>,
    /// WSL distribution used when opening a terminal.
    #[arg(long)]
    pub(crate) wsl_distribution: Option<String>,
    #[arg(long, requires = "runtime_root")]
    pub(crate) validation: bool,
    #[arg(long, requires = "validation")]
    pub(crate) runtime_root: Option<PathBuf>,
}

#[derive(Default, Args)]
pub(crate) struct Open {
    /// Print the local dashboard address.
    #[arg(long)]
    pub(crate) print_url: bool,
}

pub(crate) fn run() -> Result<(), Failure> {
    let mut command = command_line();
    let mut matches = command.get_matches_mut();
    if let Some((agent, args)) = agent_command(&matches) {
        let profile = matches.get_one::<PathBuf>("profile").cloned();
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(run_agent(agent, args, profile));
    }
    let options = CommandLine::from_arg_matches_mut(&mut matches)
        .unwrap_or_else(|error| error.format(&mut command).exit());
    let mut runtime = if matches!(options.command, Some(Command::Serve(_))) {
        let mut runtime = tokio::runtime::Builder::new_multi_thread();
        runtime.worker_threads(2);
        runtime
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    runtime.enable_all().build()?.block_on(execute(options))
}

async fn execute(options: CommandLine) -> Result<(), Failure> {
    if options.profile.is_some()
        && matches!(
            options.command,
            Some(
                Command::Install { .. }
                    | Command::Uninstall { .. }
                    | Command::Start
                    | Command::Stop
                    | Command::Logs
                    | Command::NotifyTest
            )
        )
    {
        return Err("Managed lifecycle commands use the installed XDG profile.".into());
    }
    match options.command {
        Some(Command::Install { from }) => install::install(&from).await,
        Some(Command::Uninstall {
            delete_data,
            expect_store,
        }) => {
            install::uninstall::uninstall(install::uninstall::Options {
                delete_data,
                expect_store,
            })
            .await
        }
        Some(Command::Start) => service::operate(true).await,
        Some(Command::Stop) => service::operate(false).await,
        Some(Command::Logs) => service::logs().await,
        Some(Command::NotifyTest) => service::notify().await,
        Some(Command::Serve(serve)) => {
            if serve.managed && options.profile.is_some() {
                return Err("The managed unit uses the installed XDG profile.".into());
            }
            let profile = match (options.profile, serve.runtime_root.as_ref()) {
                (Some(_), Some(_)) => return Err("use either --profile or --runtime-root".into()),
                (None, Some(root)) => root.clone(),
                (profile, None) => runtime::profile(profile)?,
            };
            runtime::serve(profile, serve).await
        }
        Some(Command::Status) => native_client::status(&runtime::profile(options.profile)?).await,
        Some(Command::Refresh) => native_client::refresh(&runtime::profile(options.profile)?).await,
        Some(Command::Review {
            target,
            sha,
            disposition,
            submission_id,
        }) => {
            workspace::review(
                &runtime::profile(options.profile)?,
                target,
                sha,
                disposition,
                submission_id,
            )
            .await
        }
        Some(Command::Ack { ids }) => {
            workspace::ack(&runtime::profile(options.profile)?, ids).await
        }
        Some(Command::Action { scope, command }) => {
            action::execute(options.profile, scope, command).await
        }
        Some(Command::Internal(Internal::VerifyBundle { directory })) => {
            crate::install::verify_bundle(&directory)
        }
        Some(Command::Internal(Internal::BuildRelease {
            web,
            source,
            output,
        })) => install::build::build_release(&web, &source, output.as_deref()).await,
        Some(Command::Internal(Internal::McpHeaders)) => {
            let headers = reviewq_daemon::agent_key::headers(&runtime::profile(options.profile)?)?;
            println!("{headers}");
            Ok(())
        }
        Some(Command::StartDoor) => start_door::run().await,
        Some(Command::Open(open)) => service::open(options.profile, open).await,
        None => service::open(options.profile, Open::default()).await,
    }
}

/// The program's commands with each agent's: its visible ones at the top level, between
/// `refresh` and `review`, and its hidden ones under `internal`, where each agent's first
/// lists before any agent's second, and commands in the same place list by name.
fn command_line() -> clap::Command {
    let mut command = CommandLine::command();
    for agent in AGENT_PROVIDERS {
        for visible in agent.commands {
            command = command.subcommand(subcommand(visible).display_order(AGENT_COMMANDS));
        }
        command = command.mut_subcommand("internal", |internal| {
            agent
                .hidden_commands
                .iter()
                .enumerate()
                .fold(internal, |internal, (place, hidden)| {
                    internal
                        .subcommand(subcommand(hidden).display_order(AGENT_HIDDEN_COMMANDS + place))
                })
        });
    }
    command
}

/// An agent's command as clap lists and reads it.
fn subcommand(command: &AgentCommand) -> clap::Command {
    let built = clap::Command::new(command.name).args(command.args.iter().map(argument));
    match command.about {
        Some(about) => built.about(about),
        None => built,
    }
}

/// One argument of an agent's command, as the program's own commands declare theirs: its
/// value name is its name in upper case.
fn argument(declared: &CommandArg) -> Arg {
    let mut arg = Arg::new(declared.name)
        .value_name(declared.name.to_uppercase())
        .allow_hyphen_values(declared.allow_hyphen_values);
    if let Some(long) = declared.long {
        arg = arg.long(long);
    }
    if let Some(help) = declared.help {
        arg = arg.help(help);
    }
    if let Some(other) = declared.requires {
        arg = arg.requires(other);
    }
    match declared.kind {
        ArgKind::Flag => return arg.action(ArgAction::SetTrue),
        ArgKind::Positional => arg = arg.required(true).action(ArgAction::Set),
        ArgKind::Value | ArgKind::Path => arg = arg.action(ArgAction::Set),
    }
    match (declared.kind, declared.choices) {
        (ArgKind::Path, _) => arg.value_parser(value_parser!(PathBuf)),
        (_, []) => arg.value_parser(value_parser!(String)),
        (_, choices) => arg.value_parser(PossibleValuesParser::new(choices.iter().copied())),
    }
}

/// The agent's command `matches` chose, with its arguments' values; `None` for the program's
/// own.
fn agent_command(matches: &ArgMatches) -> Option<(&'static AgentCommand, CommandArgs)> {
    let (name, chosen) = matches.subcommand()?;
    let (hidden, (name, chosen)) = match name {
        "internal" => (true, chosen.subcommand()?),
        _ => (false, (name, chosen)),
    };
    let command = AGENT_PROVIDERS
        .iter()
        .flat_map(|agent| {
            if hidden {
                agent.hidden_commands
            } else {
                agent.commands
            }
        })
        .find(|command| command.name == name)?;
    let args = command
        .args
        .iter()
        .filter_map(|arg| match arg.kind {
            ArgKind::Flag => chosen.get_flag(arg.name).then(|| (arg.name, "true".into())),
            _ => chosen
                .get_raw(arg.name)
                .and_then(|mut values| values.next())
                .map(|value| (arg.name, value.to_os_string())),
        })
        .collect();
    Some((command, args))
}

/// Runs an agent's command over the data directory `profile` chooses. A command that always
/// succeeds exits 0 whatever happens, so it never breaks the agent's session.
async fn run_agent(
    command: &AgentCommand,
    args: CommandArgs,
    profile: Option<PathBuf>,
) -> Result<(), Failure> {
    let data_dir = match runtime::profile(profile) {
        Ok(data_dir) => data_dir,
        Err(_) if command.always_succeeds => return Ok(()),
        Err(error) => return Err(error),
    };
    let input = CommandInput {
        daemon: Arc::new(native_client::DataDir(data_dir.clone())),
        data_dir,
        args,
    };
    let result = (command.run)(input).await;
    if command.always_succeeds {
        return Ok(());
    }
    result
}

#[cfg(test)]
mod tests {
    use reviewq_agents::AGENT_PROVIDERS;

    /// `reviewq --help` lists the agents' commands between `refresh` and `review`, where the
    /// program listed them before the agents declared them; clap lists a command added after
    /// the derived ones last unless it is told where.
    #[test]
    fn help_lists_the_agents_commands_between_refresh_and_review() {
        let help = super::command_line().render_help().to_string();
        let listed: Vec<&str> = help
            .lines()
            .skip_while(|line| *line != "Commands:")
            .skip(1)
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_whitespace().next())
            .collect();
        let mut agents: Vec<&str> = AGENT_PROVIDERS
            .iter()
            .flat_map(|agent| agent.commands)
            .map(|command| command.name)
            .collect();
        agents.sort_unstable();
        let refresh = listed.iter().position(|name| *name == "refresh").unwrap();
        let after = &listed[refresh + 1..];
        assert_eq!(after[..agents.len()], agents[..]);
        assert_eq!(after[agents.len()], "review");
    }
}
