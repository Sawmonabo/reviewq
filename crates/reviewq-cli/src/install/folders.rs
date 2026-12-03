use std::env;
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reviewq_agents::AGENT_PROVIDERS;
use reviewq_core::providers::agents::descriptor::AgentDescriptor;
use reviewq_core::providers::agents::installer::files::{
    absolute, ensure_dir, parent, private, sync,
};
use reviewq_daemon::endpoint::default_data_dir;
use reviewq_platform::folders;

use super::Failure;

#[derive(Clone)]
pub(crate) struct Folders {
    pub home: PathBuf,
    pub data_dir: PathBuf,
    pub config_home: PathBuf,
    pub state_home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    pub launcher: PathBuf,
    pub unit: PathBuf,
    pub start_socket: PathBuf,
    /// `reviewq-start@.service`, the template each start door connection runs.
    pub start_service: PathBuf,
    /// Each agent's home folder by the agent's ID, in the list's order, and whether its
    /// variable named it.
    pub agent_homes: Vec<(&'static str, PathBuf, bool)>,
}

impl Folders {
    pub(crate) fn resolve() -> Result<Self, Failure> {
        let home = folders::home().ok_or("HOME is not set.")?;
        absolute(&home)?;
        let data_dir = data_dir(None)?;
        // `HOME` is absolute here, so each folder has its fallback under it.
        let config_home = folders::config_home().ok_or("HOME is not set.")?;
        let state_home = folders::state_home().ok_or("HOME is not set.")?;
        let agent_homes = AGENT_PROVIDERS
            .iter()
            .map(|agent| {
                let rule = &agent.descriptor.home;
                let named = env::var_os(rule.variable).map(PathBuf::from);
                let named_is_used = named
                    .as_ref()
                    .is_some_and(|path| path.is_absolute() || !rule.relative_falls_back);
                let path = match &named {
                    Some(path) if named_is_used => path.clone(),
                    _ => home.join(rule.folder),
                };
                (agent.descriptor.id, path, named.is_some())
            })
            .collect::<Vec<_>>();
        for path in [&data_dir, &config_home, &state_home]
            .into_iter()
            .chain(agent_homes.iter().map(|(_, path, _)| path))
        {
            absolute(path)?;
        }
        Ok(Self {
            data_dir,
            launcher: home.join(".local/bin/reviewq"),
            config: config_home.join("reviewq"),
            unit: config_home.join("systemd/user/reviewq.service"),
            start_socket: config_home.join("systemd/user/reviewq-start.socket"),
            start_service: config_home.join("systemd/user/reviewq-start@.service"),
            state: state_home.join("reviewq"),
            home,
            config_home,
            state_home,
            agent_homes,
        })
    }

    /// The folders of a user whose home is `home`, each at its default place, with no agent
    /// home named.
    #[cfg(test)]
    pub(crate) fn under(home: PathBuf) -> Self {
        let config_home = home.join(".config");
        let state_home = home.join(".local/state");
        Self {
            data_dir: home.join(".local/share/reviewq"),
            launcher: home.join(".local/bin/reviewq"),
            config: config_home.join("reviewq"),
            unit: config_home.join("systemd/user/reviewq.service"),
            start_socket: config_home.join("systemd/user/reviewq-start.socket"),
            start_service: config_home.join("systemd/user/reviewq-start@.service"),
            state: state_home.join("reviewq"),
            home,
            config_home,
            state_home,
            agent_homes: Vec::new(),
        }
    }

    /// An agent's home folder, and whether its variable named it.
    pub(crate) fn agent_home(&self, descriptor: &AgentDescriptor) -> (PathBuf, bool) {
        self.agent_homes
            .iter()
            .find(|(agent, _, _)| *agent == descriptor.id)
            .map_or_else(
                || (self.home.join(descriptor.home.folder), false),
                |(_, path, named)| (path.clone(), *named),
            )
    }

    pub(super) fn prepare(&self) -> Result<(), Failure> {
        for path in [&self.data_dir, &self.state, &self.config] {
            ensure_dir(path, true)?;
        }
        ensure_dir(&self.data_dir.join("releases"), true)?;
        ensure_dir(parent(&self.launcher)?, false)?;
        ensure_dir(parent(&self.unit)?, false)
    }

    /// The installation lock's file. It outlives every installation; only an uninstall that
    /// deletes the data deletes it, last of all and while holding it.
    pub(super) fn lock_path(&self) -> PathBuf {
        self.state.join("install.lock")
    }

    /// Holds the installation lock, waiting while an install, uninstall, start or stop has it.
    pub(crate) fn lock(&self) -> Result<File, Failure> {
        loop {
            let file = self.lock_file()?;
            file.lock()?;
            if let Some(file) = self.still_named(file)? {
                return Ok(file);
            }
        }
    }

    /// Holds the installation lock without waiting, or returns `None` while another
    /// install, uninstall, start or stop has it.
    pub(crate) fn try_lock(&self) -> Result<Option<File>, Failure> {
        loop {
            let file = self.lock_file()?;
            match file.try_lock() {
                Ok(()) => {
                    if let Some(file) = self.still_named(file)? {
                        return Ok(Some(file));
                    }
                }
                Err(TryLockError::WouldBlock) => return Ok(None),
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }

    fn lock_file(&self) -> Result<File, Failure> {
        loop {
            ensure_dir(&self.state, true)?;
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(self.lock_path())
            {
                // The uninstall that deleted the lock's file removed its folder in between.
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                opened => return Ok(opened?),
            }
        }
    }

    /// The locked `file` when it is still the lock file at its path, or `None` when an
    /// uninstall deleted that file while this process waited for it: the caller then locks
    /// the file there now. Checked before `private`, which refuses a deleted file.
    fn still_named(&self, file: File) -> Result<Option<File>, Failure> {
        let path = self.lock_path();
        let held = file.metadata()?;
        match path.symlink_metadata() {
            Ok(named) if named.dev() == held.dev() && named.ino() == held.ino() => {
                private(&file, &path)?;
                Ok(Some(file))
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Holds the installation lock for a repair the service makes after it started. An install
    /// or rollback starts the service while it still holds the lock, so this asks again for up
    /// to two minutes, and returns `None` when the lock is still held then: the next start
    /// repairs.
    pub(crate) async fn lock_after_start(&self) -> Result<Option<File>, Failure> {
        const RETRY: Duration = Duration::from_secs(2);
        const WAIT: Duration = Duration::from_secs(120);
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(lock) = self.try_lock()? {
                return Ok(Some(lock));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(RETRY).await;
        }
    }

    /// Returns once no install, uninstall or start holds the installation lock. Creates
    /// nothing; a missing or unreadable lock file counts as free.
    pub(crate) async fn wait_unlocked(&self) {
        let path = self.lock_path();
        loop {
            let held = OpenOptions::new()
                .read(true)
                .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
                .open(&path)
                .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)));
            if !held {
                return;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// The data directory `named`, or the installed one.
pub(crate) fn data_dir(named: Option<PathBuf>) -> Result<PathBuf, Failure> {
    if let Some(path) = named {
        return Ok(path);
    }
    if let Some(path) = default_data_dir() {
        return Ok(path);
    }
    // With no absolute `XDG_DATA_HOME`, the data home is under `HOME`, which is then unset or
    // relative; the sentences are the installer's for the same `HOME`.
    match folders::home() {
        None => Err("HOME is not set.".into()),
        Some(home) => {
            Err(format!("Expected a canonical absolute path at {}.", home.display()).into())
        }
    }
}

pub(super) fn link(path: &Path, target: &Path, replace: bool) -> Result<(), Failure> {
    let directory = parent(path)?;
    let stage = tempfile::Builder::new()
        .prefix(".reviewq-link.")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(directory)?;
    let sibling = stage.path().join("link");
    symlink(target, &sibling)?;
    if replace {
        fs::rename(&sibling, path)?;
    } else {
        rustix::fs::renameat_with(
            rustix::fs::CWD,
            &sibling,
            rustix::fs::CWD,
            path,
            rustix::fs::RenameFlags::NOREPLACE,
        )?;
    }
    sync(directory)
}

#[cfg(test)]
mod tests {
    use super::{Failure, Folders};

    #[test]
    fn a_waiter_relocks_once_an_uninstall_deletes_the_lock_file() -> Result<(), Failure> {
        let home = tempfile::tempdir()?;
        let home = home.path().canonicalize()?;
        let paths = Folders::under(home);
        let uninstall = paths.lock()?;
        // A waiter opened the file before the uninstall deleted it, and locks it once released.
        let waiter = paths.lock_file()?;
        std::fs::remove_file(paths.lock_path())?;
        drop(uninstall);
        waiter.try_lock()?;
        assert!(paths.still_named(waiter)?.is_none());
        // It locks the new file instead, so the next process waits rather than sharing it.
        let _held = paths.lock()?;
        assert!(paths.try_lock()?.is_none());
        Ok(())
    }
}
