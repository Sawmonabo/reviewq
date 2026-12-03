use std::fs;
use std::path::Path;

use reviewq_core::providers::agents::installer::files::{
    conflict, exists, read_json, sync, write_json,
};
use reviewq_daemon::endpoint::{BridgeDescriptor, ServiceEndpoint};
use serde::Deserialize;

use super::{Failure, folders::Folders};

const LOCATOR: &str = "bridge.json";

/// The one field of `bridge.json` the install compares. The install reads the file before the
/// new service rewrites it, so the file may be another build's.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owner {
    installation_id: String,
}

pub(super) fn check(paths: &Folders, owned_installation: bool) -> Result<(), Failure> {
    let path = paths.config.join(LOCATOR);
    if let Some(saved) = read_json::<Owner>(&path)?
        && (!owned_installation
            || saved.installation_id != reviewq_daemon::endpoint::data_dir_id(&paths.data_dir))
    {
        return Err(conflict(&path));
    }
    Ok(())
}

pub(super) fn remove(paths: &Folders) -> Result<(), Failure> {
    check(paths, true)?;
    let path = paths.config.join(LOCATOR);
    if exists(&path)? {
        fs::remove_file(path)?;
        sync(&paths.config)?;
    }
    Ok(())
}

pub(crate) fn publish(endpoint: &ServiceEndpoint) -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    check(&paths, true)?;
    write_json(&paths.config.join(LOCATOR), &endpoint.bridge_descriptor())
}

pub(crate) fn clear(endpoint: &ServiceEndpoint) -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    let path = paths.config.join(LOCATOR);
    if let Some(saved) = read_json::<BridgeDescriptor>(&path)? {
        if saved != endpoint.bridge_descriptor() {
            return Err(conflict(&path));
        }
        fs::remove_file(path)?;
        sync(&paths.config)?;
    }
    Ok(())
}

pub(crate) fn verify(data_dir: &Path, endpoint: &ServiceEndpoint) -> Result<(), Failure> {
    let paths = Folders::resolve()?;
    if paths.data_dir != data_dir || super::journal::installed(&paths)?.is_none() {
        return Ok(());
    }
    let path = paths.config.join(LOCATOR);
    if read_json::<BridgeDescriptor>(&path)?.as_ref() != Some(&endpoint.bridge_descriptor()) {
        return Err(format!(
            "The bridge does not match the active service at {}.",
            path.display()
        )
        .into());
    }
    Ok(())
}
