use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::FromArgMatches;
use reviewq_core::providers::agents::commands::{AgentCommand, CommandArgs, CommandInput};

use cli::{Command, CommandLine, Internal, Open};

mod cli;
mod client;
mod commands;
mod install;
mod internal;
mod runtime;
mod service;

type Failure = Box<dyn std::error::Error + Send + Sync>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("reviewq: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the command line and runs its command: `serve` on two worker threads, every other
/// command on the current thread.
fn run() -> Result<(), Failure> {
    let mut command = cli::command_line()?;
    let mut matches = command.get_matches_mut();
    if let Some((agent, args)) = cli::agent_command(&matches) {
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
        Some(Command::Serve(serve)) => commands::serve::serve(options.profile, serve).await,
        Some(Command::Status) => client::status(&runtime::profile(options.profile)?).await,
        Some(Command::Refresh) => client::refresh(&runtime::profile(options.profile)?).await,
        Some(Command::Review {
            target,
            sha,
            disposition,
            submission_id,
        }) => {
            commands::review::review(
                &runtime::profile(options.profile)?,
                target,
                sha,
                disposition,
                submission_id,
            )
            .await
        }
        Some(Command::Ack { ids }) => {
            commands::ack::ack(&runtime::profile(options.profile)?, ids).await
        }
        Some(Command::Action { scope, command }) => {
            commands::action::execute(options.profile, scope, command).await
        }
        Some(Command::Internal(Internal::VerifyBundle { directory })) => {
            internal::verify_bundle(&directory)
        }
        Some(Command::Internal(Internal::BuildRelease {
            web,
            source,
            output,
        })) => install::build::build_release(&web, &source, output.as_deref()).await,
        Some(Command::Internal(Internal::McpHeaders)) => {
            internal::mcp_headers(&runtime::profile(options.profile)?)
        }
        Some(Command::StartDoor) => internal::start_door().await,
        Some(Command::Open(open)) => service::open(options.profile, open).await,
        None => service::open(options.profile, Open::default()).await,
    }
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
        daemon: Arc::new(client::DataDir(data_dir.clone())),
        data_dir,
        args,
    };
    let result = (command.run)(input).await;
    if command.always_succeeds {
        return Ok(());
    }
    result
}
