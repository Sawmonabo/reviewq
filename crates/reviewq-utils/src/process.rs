//! Running a command without input, with bounded output and an optional time limit.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::Error;

/// How long a command may run and how much of its output is read.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most time from the start to the command's end; `None` waits as long as it runs.
    pub time: Option<Duration>,
    /// The most of its output read; more answers `TooLarge` at once.
    pub output: usize,
    /// The most of its error output kept, the rest read and dropped so the command never
    /// waits on a full pipe; `None` sends the error output to null.
    pub errors: Option<usize>,
}

/// What a finished command printed.
pub struct Output {
    /// The program's file name.
    pub program: String,
    pub success: bool,
    pub output: Vec<u8>,
    /// The start of its error output, when it was asked for, and otherwise empty.
    pub errors: Vec<u8>,
}

impl Output {
    /// Its output when it succeeded, else `Failed` with no reason.
    pub fn succeeded(self) -> Result<Vec<u8>, Error> {
        if self.success {
            return Ok(self.output);
        }
        Err(Error::Failed {
            program: self.program,
            reason: String::new(),
        })
    }

    /// The same, read as text: the output must be UTF-8 and is trimmed, and the error output
    /// is read lossily.
    pub fn into_text(self) -> Result<TextOutput, Error> {
        Ok(TextOutput {
            output: String::from_utf8(self.output)
                .map_err(Error::NotText)?
                .trim()
                .to_owned(),
            errors: String::from_utf8_lossy(&self.errors).into_owned(),
            program: self.program,
            success: self.success,
        })
    }
}

/// What a finished command printed, as text.
pub struct TextOutput {
    pub program: String,
    pub success: bool,
    /// Its output, trimmed.
    pub output: String,
    /// The start of its error output, when it was asked for, and otherwise empty.
    pub errors: String,
}

impl TextOutput {
    /// Whether it succeeded and its output, or, unless `allow_failure`, its failure with the
    /// command's own reason when its error output was read.
    pub fn checked(self, allow_failure: bool) -> Result<(bool, String), Error> {
        if self.success || allow_failure {
            return Ok((self.success, self.output));
        }
        let reason = self.reason();
        Err(Error::Failed {
            program: self.program,
            reason,
        })
    }

    /// The command's error output as one line of at most 400 characters.
    pub fn reason(&self) -> String {
        let line = self.errors.split_whitespace().collect::<Vec<_>>().join(" ");
        line.chars().take(400).collect()
    }
}

/// Runs `command` without input within `limits`. Its output and error output are read at
/// once; output past its limit ends the command at once, which is then reaped, without
/// waiting for the error output to close. No child outlives the call.
pub async fn run(mut command: Command, limits: Limits) -> Result<Output, Error> {
    let program = Path::new(command.as_std().get_program())
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let finished = async {
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if limits.errors.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .kill_on_drop(true)
            .spawn()
            .map_err(Error::Spawn)?;
        let stdout = child.stdout.take().expect("the output is piped");
        let stderr = child.stderr.take();
        let (mut output, mut errors) = (Vec::new(), Vec::new());
        let read_output = async {
            stdout
                .take(limits.output as u64 + 1)
                .read_to_end(&mut output)
                .await
                .map_err(Error::Io)?;
            if output.len() > limits.output {
                return Err(Error::TooLarge);
            }
            Ok(())
        };
        let read_errors = async {
            if let (Some(mut stderr), Some(limit)) = (stderr, limits.errors) {
                (&mut stderr)
                    .take(limit as u64)
                    .read_to_end(&mut errors)
                    .await
                    .map_err(Error::Io)?;
                tokio::io::copy(&mut stderr, &mut tokio::io::sink())
                    .await
                    .map_err(Error::Io)?;
            }
            Ok(())
        };
        if let Err(error) = tokio::try_join!(read_output, read_errors) {
            let _ = child.start_kill();
            let _ = child.wait().await;
            return Err(error);
        }
        let success = child.wait().await.map_err(Error::Io)?.success();
        Ok(Output {
            program,
            success,
            output,
            errors,
        })
    };
    match limits.time {
        Some(time) => tokio::time::timeout(time, finished)
            .await
            .map_err(|_| Error::Deadline)?,
        None => finished.await,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::process::Command;

    use super::{Limits, run};
    use crate::Error;

    /// A command that overflows its output while its error output stays open fails with the
    /// limit at once, rather than waiting out the time limit for the error output to close.
    #[tokio::test]
    async fn overflowing_output_fails_with_the_limit() {
        let limits = Limits {
            time: Some(Duration::from_secs(25)),
            output: 512 * 1024,
            errors: Some(64 * 1024),
        };
        let refused = run(Command::new("yes"), limits).await;
        assert!(matches!(refused, Err(Error::TooLarge)));
    }
}
