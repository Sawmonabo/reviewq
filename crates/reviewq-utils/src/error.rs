//! The two errors of these helpers. Neither converts into another crate's error by `?`
//! alone, so each caller states its own answer.

use std::string::FromUtf8Error;

use crate::text::with_full_stop;

/// Why running a command or reading a line failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The program would not start.
    #[error(transparent)]
    Spawn(std::io::Error),
    /// Reading or waiting failed after the start.
    #[error(transparent)]
    Io(std::io::Error),
    #[error("Output exceeded its limit.")]
    TooLarge,
    #[error("The deadline passed.")]
    Deadline,
    /// The command did not succeed: "{program} did not complete successfully." or, with a
    /// reason, "{program} did not complete successfully: {reason}." The reason is the command's
    /// own words, so it follows a colon and the sentence ends with one full stop.
    #[error("{program} did not complete successfully{}", reason_suffix(.reason))]
    Failed { program: String, reason: String },
    /// The output is not UTF-8.
    #[error(transparent)]
    NotText(FromUtf8Error),
    #[error("The last line has no newline.")]
    Unterminated,
}

/// Why a bounded wait ended without its result.
#[derive(Debug, thiserror::Error)]
pub enum WaitError {
    /// The deadline passed.
    #[error("The deadline passed.")]
    Deadline,
    /// The work was stopped: the caller's stop flag was set or the semaphore closed.
    #[error("The work was stopped.")]
    Closed,
    /// No Tokio runtime was there to wait on.
    #[error("Internal failure.")]
    Internal,
}

fn reason_suffix(reason: &str) -> String {
    if reason.is_empty() {
        ".".to_owned()
    } else {
        format!(": {}", with_full_stop(reason))
    }
}
