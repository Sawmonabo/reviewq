use std::path::PathBuf;

use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches, Args, CommandFactory, Parser, Subcommand, value_parser};
use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::commands::{AgentCommand, ArgKind, CommandArg, CommandArgs};
use reviewq_core::providers::tool_names;
use reviewq_git_hosting::GIT_HOSTING_PROVIDERS;
use reviewq_issue_trackers::ISSUE_TRACKER_PROVIDERS;
use reviewq_protocol::ids::{GitSha, NotificationId, SubmissionId};

use crate::commands::{action, review};

/// Where the agents' visible commands list in `reviewq --help`: between `refresh` and
/// `review`.
const AGENT_COMMANDS: usize = 10;
/// Where the agents' hidden commands start in `reviewq internal --help`: after the program's
/// own.
const AGENT_HIDDEN_COMMANDS: usize = 3;
/// `action reconcile`'s help line, naming the Git hosting provider.
const RECONCILE_ABOUT: &str = "Recheck the current action against fresh {git_hosting} evidence";

type Failure = Box<dyn std::error::Error + Send + Sync>;

#[derive(Parser)]
#[command(
    name = "reviewq",
    version,
    about = "Work with registered reviews and their native conversations"
)]
pub(crate) struct CommandLine {
    #[arg(long, global = true)]
    pub(crate) profile: Option<PathBuf>,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Subcommand)]
pub(crate) enum Command {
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
        disposition: review::Disposition,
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
        scope: action::Scope,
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
pub(crate) enum Internal {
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

/// The program's commands with each agent's: its visible ones at the top level, between
/// `refresh` and `review`, and its hidden ones under `internal`, where each agent's first
/// lists before any agent's second, and commands in the same place list by name. The help
/// lines that name a provider are filled from the providers this program is built with.
pub(crate) fn command_line() -> Result<clap::Command, Failure> {
    let names = tool_names(
        AGENT_PROVIDERS.iter().map(|agent| agent.descriptor),
        GIT_HOSTING_PROVIDERS
            .iter()
            .map(|provider| provider.descriptor),
        ISSUE_TRACKER_PROVIDERS
            .iter()
            .map(|provider| provider.descriptor),
    )?;
    // Each command keeps its place: clap's `mut_subcommand` would move it last.
    let mut command = CommandLine::command().mut_subcommands(|command| {
        if command.get_name() != "action" {
            return command;
        }
        command.mut_subcommands(|action| {
            if action.get_name() != "reconcile" {
                return action;
            }
            action.about(names.fill(RECONCILE_ABOUT))
        })
    });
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
    Ok(command)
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
pub(crate) fn agent_command(matches: &ArgMatches) -> Option<(&'static AgentCommand, CommandArgs)> {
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
            ArgKind::Path => chosen
                .get_raw(arg.name)
                .and_then(|mut values| values.next())
                .map(|value| (arg.name, value.to_os_string())),
            ArgKind::Positional | ArgKind::Value => chosen
                .get_one::<String>(arg.name)
                .map(|text| (arg.name, text.into())),
        })
        .collect();
    Some((command, args))
}

#[cfg(test)]
mod tests {
    use reviewq_agents::AGENT_PROVIDERS;

    /// `reviewq --help` lists the agents' commands between `refresh` and `review`, where the
    /// program listed them before the agents declared them; clap lists a command added after
    /// the derived ones last unless it is told where.
    #[test]
    fn help_lists_the_agents_commands_between_refresh_and_review() {
        let help = super::command_line().unwrap().render_help().to_string();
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
