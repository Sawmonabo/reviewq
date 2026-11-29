use std::process::ExitCode;

mod cli;
mod install;
mod json_edit;
mod native_client;
mod runtime;
mod runtime_settings;
mod service;
mod start_door;

fn main() -> ExitCode {
    match cli::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("reviewq: {error}");
            ExitCode::FAILURE
        }
    }
}
