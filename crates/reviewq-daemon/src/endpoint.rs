//! `service.json`, the running service's endpoint in its data directory: written at every
//! start, removed at shutdown and read by every command that calls the service. Also the data
//! directory's check and its ID.

use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use data_encoding::HEXLOWER;
use reviewq_platform::{folders, process};
use reviewq_transport::ServiceEndpoint;
use reviewq_utils::fs::write_atomic;
use reviewq_utils::hash::sha256;

use crate::Error;

pub(crate) const RUNTIME: &str = "service.json";
const MAX_DESCRIPTOR: u64 = 8192;
const MISMATCH: &str = "service endpoint does not match this build and profile";

/// The data directory when no other is named: `reviewq` in the data home.
pub fn default_data_dir() -> Option<PathBuf> {
    Some(folders::data_home()?.join("reviewq"))
}

pub fn has_descriptor(data_dir: &Path) -> Result<bool, std::io::Error> {
    match fs::symlink_metadata(data_dir.join(RUNTIME)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn validate_data_dir(path: &Path) -> Result<(), Error> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o777 != 0o700
        || path.canonicalize()? != path
    {
        return Err("expected an owner-only canonical profile directory".into());
    }
    Ok(())
}

/// The running service's endpoint, when the service runs this same build. A helper that runs
/// the service's own executable file proves that without reading it: while the service runs
/// the file, the kernel refuses to open it for writing (`ETXTBSY`), an upgrade replaces it by
/// rename, which gives a new inode, and any change to the file moves its change time. Any
/// other helper hashes itself as the service did at startup.
pub fn read_endpoint(data_dir: &Path) -> Result<ServiceEndpoint, Error> {
    let endpoint = read_descriptor(data_dir)?;
    let identity = endpoint.identity();
    if executable_file().ok().as_ref() != Some(&identity.executable_file)
        && HEXLOWER.encode(&process::executable_digest()?) != identity.build_digest
    {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}

/// The running service's endpoint, when the service runs the build whose digest is `digest`.
pub fn read_endpoint_with_build(data_dir: &Path, digest: &str) -> Result<ServiceEndpoint, Error> {
    let endpoint = read_descriptor(data_dir)?;
    if endpoint.identity().build_digest != digest {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}

pub fn data_dir_id(path: &Path) -> String {
    HEXLOWER.encode(&sha256(path.as_os_str().as_bytes()))
}

/// The running executable's file: device, inode, size, and modification and change times.
pub(crate) fn executable_file() -> Result<String, Error> {
    let file = fs::metadata("/proc/self/exe")?;
    Ok(format!(
        "{}:{}:{}:{}.{:09}:{}.{:09}",
        file.dev(),
        file.ino(),
        file.size(),
        file.mtime(),
        file.mtime_nsec(),
        file.ctime(),
        file.ctime_nsec()
    ))
}

/// The owner-only regular file at `path`, opened for reading without following a symlink.
/// Every failure names the path; one to open it keeps the I/O error's kind, so a caller can
/// tell a missing file.
pub(crate) fn private_file(path: &Path) -> Result<File, Error> {
    let named = |error: std::io::Error| {
        std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
    };
    let flags = (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .map_err(named)?;
    let meta = file.metadata().map_err(named)?;
    if !meta.is_file()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.nlink() != 1
        || meta.mode() & 0o777 != 0o600
    {
        return Err(format!("{} is not an owner-only regular file", path.display()).into());
    }
    Ok(file)
}

/// Writes the service descriptor. The service is its only writer, so the rename replaces
/// whatever entry is there, a symlink itself and never its target.
pub(crate) fn publish(data_dir: &Path, endpoint: &ServiceEndpoint) -> Result<(), Error> {
    let mut descriptor = serde_json::to_vec(endpoint)?;
    descriptor.push(b'\n');
    write_atomic(&data_dir.join(RUNTIME), &descriptor, true)?;
    Ok(())
}

/// The service descriptor in `data_dir`, when it is valid and names this data directory.
fn read_descriptor(data_dir: &Path) -> Result<ServiceEndpoint, Error> {
    validate_data_dir(data_dir)?;
    let file = private_file(&data_dir.join(RUNTIME))?;
    let mut data = Vec::new();
    file.take(MAX_DESCRIPTOR + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_DESCRIPTOR {
        return Err("service descriptor exceeds limit".into());
    }
    // A descriptor with other fields is another build's.
    let endpoint: ServiceEndpoint = serde_json::from_slice(&data).map_err(|_| MISMATCH)?;
    if !endpoint.is_valid() || endpoint.identity().profile_id != data_dir_id(data_dir) {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}
