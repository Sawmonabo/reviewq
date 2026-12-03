use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_core::sessions::terminal::TerminalProgram;
use reviewq_utils::fs::AbsolutePath;
use tokio::process::Command;
use tokio::sync::Mutex;

mod catalog;
mod interrupt;
mod launch;

pub(crate) struct Cli {
    executable: PathBuf,
    home: AbsolutePath,
    home_is_explicit: bool,
    catalogue: Mutex<Option<(AbsolutePath, Instant, Arc<catalog::Catalogue>)>>,
    /// The program and home folder as configured, which reopen a session in a terminal.
    pub(super) terminal: TerminalProgram,
}

impl Cli {
    pub(crate) fn new(
        executable: PathBuf,
        home: PathBuf,
        home_is_explicit: bool,
    ) -> Result<Self, Error> {
        let terminal = TerminalProgram {
            executable: executable.clone(),
            home: home.clone(),
            home_is_explicit,
            wsl_distribution: None,
        };
        let executable = executable.canonicalize().map_err(|_| Error::Unavailable)?;
        if !executable.is_file() {
            return Err(Error::Unavailable);
        }
        let home = directory(home)?;
        Ok(Self {
            executable,
            home,
            home_is_explicit,
            catalogue: Mutex::new(None),
            terminal,
        })
    }

    /// Names the WSL distribution a Windows terminal opens a session in.
    pub(crate) fn with_wsl_distribution(mut self, distribution: Option<String>) -> Self {
        self.terminal.wsl_distribution = distribution;
        self
    }

    fn command(&self, checkout: &Path) -> Command {
        let config_dir = self.home_is_explicit.then_some(self.home.as_path());
        super::jobs::program_command(&self.executable, config_dir, checkout)
    }

    async fn verify_checkout(&self, checkout: &AbsolutePath) -> Result<(), Error> {
        let path = checkout.as_path();
        if !tokio::fs::canonicalize(path)
            .await
            .is_ok_and(|canonical| canonical == path)
            || !tokio::fs::metadata(path)
                .await
                .is_ok_and(|metadata| metadata.is_dir())
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    async fn catalogue(&self, checkout: AbsolutePath) -> Result<Arc<catalog::Catalogue>, Error> {
        self.verify_checkout(&checkout).await?;
        let mut last = self.catalogue.lock().await;
        if let Some((scope, observed, result)) = &*last
            && scope == &checkout
            && observed.elapsed() <= Duration::from_secs(3)
        {
            return Ok(result.clone());
        }
        let observed = Arc::new(catalog::read(self, &checkout).await?);
        *last = Some((checkout, Instant::now(), observed.clone()));
        Ok(observed)
    }
}

fn directory(path: PathBuf) -> Result<AbsolutePath, Error> {
    let path = path.canonicalize().map_err(|_| Error::Unavailable)?;
    if !path.is_dir() {
        return Err(Error::Unavailable);
    }
    AbsolutePath::from_canonical(path).map_err(|_| Error::Unavailable)
}
