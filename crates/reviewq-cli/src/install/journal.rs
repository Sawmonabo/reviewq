//! `install.json` in the state folder: the install record, what it says the installation is
//! doing, and each move from one state to the next. Every move checks the state it starts from,
//! then writes the whole record, under the installation lock the caller holds.

use std::collections::BTreeMap;
use std::path::PathBuf;

use reviewq_core::providers::agents::installer::AgentRecord;
use reviewq_core::providers::agents::installer::files::{conflict, read_json, write_json};
use reviewq_platform::desktop::windows::WindowsDesktop;
use serde::{Deserialize, Serialize};

use super::folders::Folders;
use super::{Failure, files, windows};

/// One installed release. Refuses a key it does not know, so a record another build wrote,
/// whose releases carry other keys, is never read as this build's.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Release {
    pub(super) id: String,
    pub binary: String,
    pub(super) unit: String,
    /// Each agent's record, by the agent's ID, for the agents this release set up.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) agents: BTreeMap<String, AgentRecord>,
    pub(super) windows: Option<windows::Registration>,
}

impl Release {
    pub(crate) fn windows_sender(&self) -> Result<Option<WindowsDesktop>, Failure> {
        self.windows
            .as_ref()
            .map(windows::Registration::sender)
            .transpose()
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Activation {
    pub(super) next: Release,
    pub(super) staging: String,
    pub(super) was_enabled: bool,
    pub(super) was_running: bool,
    pub(super) store_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) recovery: Option<RecoveryApproval>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct RecoveryApproval {
    pub(super) release_id: String,
    pub(super) store_id: String,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct InstallRecord {
    pub(super) active: Option<Release>,
    pub(super) store_id: Option<String>,
    pub(super) pending: Option<Activation>,
    pub(super) known: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) removal_stage: Option<String>,
    /// Set once a data deletion's checks have passed, until the data is gone. `store_id`
    /// names the store being deleted, and the record is deleted last. A refused deletion
    /// leaves it unset, so the data counts as kept.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) deleting_data: bool,
    /// The Windows notification identity an uninstall has yet to remove. The next uninstall
    /// removes it and the next install adopts it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) windows_left: Option<windows::Registration>,
}

impl InstallRecord {
    /// What the installation is doing. An interrupted removal or data deletion comes first,
    /// since an install finishes it before anything else, and an activation comes before the
    /// release it replaces.
    pub(super) fn state(&self) -> InstallState {
        if self.deleting_data {
            InstallState::DeletingData
        } else if self.removal_stage.is_some() {
            InstallState::Removing
        } else if self.pending.is_some() {
            InstallState::Activating
        } else if self.active.is_some() {
            InstallState::Installed
        } else {
            InstallState::Absent
        }
    }

    /// Whether the record holds nothing, so it can be deleted.
    pub(super) fn is_empty(&self) -> bool {
        self.active.is_none()
            && self.store_id.is_none()
            && self.pending.is_none()
            && self.known.is_empty()
            && self.removal_stage.is_none()
            && !self.deleting_data
            && self.windows_left.is_none()
    }

    /// Records `activation` as under way, with its release among the known ones.
    pub(super) fn begin_activation(
        &mut self,
        paths: &Folders,
        activation: Activation,
    ) -> Result<&Activation, Failure> {
        self.expect(&[InstallState::Absent, InstallState::Installed])?;
        if !self.known.contains(&activation.next.id) {
            self.known.push(activation.next.id.clone());
        }
        self.pending = Some(activation);
        write_json(&journal(paths), &*self)?;
        Ok(self
            .pending
            .as_ref()
            .ok_or("Activation was not recorded.")?)
    }

    /// Lets the service of `release_id` recover against the store `store_id`.
    pub(super) fn approve_recovery(
        &mut self,
        paths: &Folders,
        release_id: &str,
        store_id: &str,
    ) -> Result<(), Failure> {
        let pending = self
            .pending
            .as_mut()
            .ok_or("The activation journal is missing.")?;
        pending.recovery = Some(RecoveryApproval {
            release_id: release_id.to_owned(),
            store_id: store_id.to_owned(),
        });
        write_json(&journal(paths), &*self)
    }

    /// Makes `next` the active release, on the store `store_id`.
    pub(super) fn finish_activation(
        &mut self,
        paths: &Folders,
        next: &Release,
        store_id: String,
    ) -> Result<(), Failure> {
        self.expect(&[InstallState::Activating])?;
        self.active = Some(next.clone());
        self.store_id = Some(store_id);
        self.pending = None;
        if next.windows.is_some() {
            self.windows_left = None;
        }
        write_json(&journal(paths), &*self)
    }

    /// Ends the activation once the previous release is back.
    pub(super) fn roll_back_activation(&mut self, paths: &Folders) -> Result<(), Failure> {
        self.expect(&[InstallState::Activating])?;
        self.pending = None;
        write_json(&journal(paths), &*self)
    }

    /// Reserves the removal's folder once, so an interrupted removal resumes with it.
    pub(super) fn begin_removal(&mut self, paths: &Folders) -> Result<(), Failure> {
        self.expect(&[InstallState::Installed])?;
        self.removal_stage = Some(files::reserve_removal(paths)?);
        write_json(&journal(paths), &*self)
    }

    /// Leaves a record of what a removal keeps: the store's ID when its data is to be deleted,
    /// so the deletion checks it deletes that store, and the Windows identity left to remove.
    pub(super) fn finish_removal(
        &mut self,
        paths: &Folders,
        store_id: Option<String>,
        windows_left: Option<windows::Registration>,
    ) -> Result<(), Failure> {
        self.expect(&[InstallState::Removing])?;
        *self = Self {
            store_id,
            windows_left,
            ..Self::default()
        };
        write_json(&journal(paths), &*self)
    }

    /// Marks the data as being deleted, once the deletion's checks have passed.
    pub(super) fn begin_data_deletion(&mut self, paths: &Folders) -> Result<(), Failure> {
        self.expect(&[InstallState::Absent, InstallState::DeletingData])?;
        self.deleting_data = true;
        write_json(&journal(paths), &*self)
    }

    /// The record after the data is gone, when it has a Windows identity left to keep: only
    /// that. Without one the deletion removed the record with the data.
    pub(super) fn finish_data_deletion(&mut self, paths: &Folders) -> Result<(), Failure> {
        self.expect(&[InstallState::DeletingData])?;
        *self = Self {
            windows_left: self.windows_left.take(),
            ..Self::default()
        };
        write_json(&journal(paths), &*self)
    }

    /// Fails unless the record is in one of `states`: a move from any other is a fault.
    fn expect(&self, states: &[InstallState]) -> Result<(), Failure> {
        if states.contains(&self.state()) {
            return Ok(());
        }
        Err(format!(
            "The install record is {:?}, which this step cannot start from.",
            self.state()
        )
        .into())
    }
}

/// What the install record says the installation is doing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum InstallState {
    Absent,
    Installed,
    Activating,
    Removing,
    DeletingData,
}

pub(super) fn journal(paths: &Folders) -> PathBuf {
    paths.state.join("install.json")
}

pub(super) fn load(paths: &Folders) -> Result<InstallRecord, Failure> {
    Ok(read_json(&journal(paths))?.unwrap_or_default())
}

/// Writes `record` as it is: the release list a retention step changed, inside an installed
/// state or a rollback.
pub(super) fn save(paths: &Folders, record: &InstallRecord) -> Result<(), Failure> {
    write_json(&journal(paths), record)
}

pub(crate) fn installed(paths: &Folders) -> Result<Option<Release>, Failure> {
    let record = load(paths)?;
    if matches!(
        record.state(),
        InstallState::Activating | InstallState::Removing
    ) {
        return Err("Complete the interrupted ReviewQ installation or removal first.".into());
    }
    Ok(record.active)
}

pub(crate) fn active(paths: &Folders) -> Result<Release, Failure> {
    let active = installed(paths)?.ok_or("ReviewQ is not installed for this data directory.")?;
    files::verify_current(paths, &active)?;
    if files::unit_digest(&paths.unit)?.as_deref() != Some(&active.unit) {
        return Err(conflict(&paths.unit));
    }
    Ok(active)
}

pub(crate) fn verify_unit(paths: &Folders) -> Result<(), Failure> {
    let record = load(paths)?;
    let digest = files::unit_digest(&paths.unit)?.ok_or("ReviewQ has no installed user unit.")?;
    if record
        .active
        .iter()
        .chain(record.pending.iter().map(|step| &step.next))
        .any(|release| release.unit == digest)
    {
        return Ok(());
    }
    Err(conflict(&paths.unit))
}

#[cfg(test)]
mod tests {
    use reviewq_core::providers::agents::installer::files::ensure_dir;
    use reviewq_utils::fs::write_atomic;

    use super::{Failure, Folders, InstallState, journal, load};

    /// The one upgrade across builds is the older build's uninstall, then this build's install.
    /// What that uninstall leaves is read; a record that still names an older build's release
    /// is refused, and stays as it was.
    #[test]
    fn an_older_record_is_read_only_once_its_release_is_uninstalled() -> Result<(), Failure> {
        let home = tempfile::tempdir()?;
        let paths = Folders::under(home.path().canonicalize()?);
        ensure_dir(&paths.state, true)?;
        let uninstalled = b"{\"active\":null,\"store_id\":null,\"pending\":null,\"known\":[],\"removing\":false}\n";
        write_atomic(&journal(&paths), uninstalled, false)?;
        assert_eq!(load(&paths)?.state(), InstallState::Absent);

        let release = "{\"id\":\"a\",\"binary\":\"b\",\"store\":2,\"unit\":\"c\",\"skill\":null,\"claude\":null,\"windows\":null}";
        let installed = format!(
            "{{\"active\":{release},\"store_id\":\"s\",\"pending\":null,\"known\":[\"a\"],\"removing\":false}}\n"
        );
        write_atomic(&journal(&paths), installed.as_bytes(), true)?;
        assert!(load(&paths).is_err());
        assert_eq!(std::fs::read(journal(&paths))?, installed.as_bytes());
        Ok(())
    }
}
