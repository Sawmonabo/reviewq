//! The one error of these functions.

/// Why a command run with `systemd::LIMITS` failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `TooLarge` and `Deadline` show the two sentences a lifecycle command has always shown;
    /// every other case shows the helpers' own text. The caller can still match the inner
    /// error.
    #[error("{}", run_text(.0))]
    Run(#[from] reviewq_utils::Error),
}

fn run_text(error: &reviewq_utils::Error) -> String {
    match error {
        reviewq_utils::Error::TooLarge => "Command output exceeded the 512 KiB limit.".to_owned(),
        reviewq_utils::Error::Deadline => "A local lifecycle command timed out.".to_owned(),
        other => other.to_string(),
    }
}
