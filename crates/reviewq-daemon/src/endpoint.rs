//! The running service's endpoint, and `service.json`, where it lives in its data directory:
//! written at every start, removed at shutdown and read by every command that calls the
//! service. Also the data directory's check and its ID.

use std::fs::{self, File};
use std::io::Read;
use std::net::SocketAddr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use axum::http::HeaderMap;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use data_encoding::HEXLOWER;
use reviewq_core::Error;
use reviewq_platform::{folders, process};
use reviewq_utils::fs::{FileRefusal, FileRule, Mode, open_regular, write_atomic};
use reviewq_utils::hash::sha256;
use rustix::io::Errno;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use signature::{BRIDGE, INSTANCE, decode, put, random, value};

pub mod signature;

pub(crate) const RUNTIME: &str = "service.json";
const MAX_DESCRIPTOR: u64 = 8192;
const MISMATCH: &str = "Service endpoint does not match this build and data directory.";
/// A file only its owner reads: a regular file of mode 0600 with one link.
const PRIVATE: FileRule = FileRule {
    owner: true,
    private_mode: Mode::Exactly(0o600),
    single_link: true,
    limit: None,
};

/// The fields of the private service descriptor that a signed control request needs: the
/// two addresses, the instance, the service's identity and the control key. A reader that
/// makes no bridge request decodes only these, so it reads the descriptor of another build
/// that has them.
#[derive(Clone, Deserialize, Serialize)]
pub struct ControlEndpoint {
    browser: SocketAddr,
    bridge_address: SocketAddr,
    instance: String,
    identity: ServiceIdentity,
    control_key: [u8; 32],
}

impl ControlEndpoint {
    pub fn browser(&self) -> SocketAddr {
        self.browser
    }
    /// The address of the listener the agents' bridge and the signed control requests use.
    pub fn bridge_address(&self) -> SocketAddr {
        self.bridge_address
    }
    /// The MCP address an agent's ReviewQ plugin gets, `http://localhost:<port>/mcp`, decided
    /// only here. Proxy settings commonly leave `localhost` direct, as they do `127.0.0.1`, and
    /// both loopback listeners share the port. The agent's program uses what the machine's
    /// `localhost` resolves to, IPv4 alone where the hosts file names only `127.0.0.1`.
    pub fn mcp_url(&self) -> String {
        format!("http://localhost:{}/mcp", self.browser.port())
    }
    /// The `Host` values a request may carry: either listener's address, or `localhost` with
    /// their port. A DNS-rebinding page sends its own host name, never these.
    pub fn hosts(&self) -> Vec<String> {
        let mut hosts = vec![
            self.browser.to_string(),
            self.bridge_address.to_string(),
            format!("localhost:{}", self.browser.port()),
        ];
        hosts.dedup();
        hosts
    }
    pub fn instance(&self) -> &str {
        &self.instance
    }
    pub fn identity(&self) -> &ServiceIdentity {
        &self.identity
    }

    pub fn is_valid(&self) -> bool {
        self.browser.ip().is_loopback()
            && self.bridge_address.ip().is_loopback()
            && self.browser.port() != 0
            && self.bridge_address.port() != 0
            && decode(&self.instance).is_some()
    }
}

impl AsRef<ControlEndpoint> for ControlEndpoint {
    fn as_ref(&self) -> &ControlEndpoint {
        self
    }
}

/// Connection details stored in the private service descriptor: the control fields and the
/// bridge key.
#[derive(Clone, Deserialize, Serialize)]
pub struct ServiceEndpoint {
    #[serde(flatten)]
    control: ControlEndpoint,
    bridge_key: [u8; 32],
}

impl ServiceEndpoint {
    pub fn new(
        browser: SocketAddr,
        bridge_address: SocketAddr,
        identity: ServiceIdentity,
    ) -> Result<Self, Error> {
        if !browser.ip().is_loopback()
            || !bridge_address.ip().is_loopback()
            || browser.port() != bridge_address.port()
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            control: ControlEndpoint {
                browser,
                bridge_address,
                instance: URL_SAFE_NO_PAD.encode(random()?),
                identity,
                control_key: random()?,
            },
            bridge_key: random()?,
        })
    }

    pub fn control(&self) -> &ControlEndpoint {
        &self.control
    }

    pub fn bridge_descriptor(&self) -> BridgeDescriptor {
        let control = &self.control;
        BridgeDescriptor {
            installation_id: control.identity.data_dir_id.clone(),
            bridge_address: control.bridge_address,
            browser_url: format!("http://{}/", control.browser),
            instance: control.instance.clone(),
            secret: URL_SAFE_NO_PAD.encode(self.bridge_key),
        }
    }

    pub fn bridge_headers(&self) -> Result<HeaderMap, Error> {
        let mut headers = HeaderMap::new();
        put(&mut headers, INSTANCE, &self.control.instance)?;
        put(
            &mut headers,
            BRIDGE,
            &URL_SAFE_NO_PAD.encode(self.bridge_key),
        )?;
        headers
            .get_mut(BRIDGE)
            .ok_or(Error::Internal)?
            .set_sensitive(true);
        Ok(headers)
    }

    pub(crate) fn verify_bridge(&self, headers: &HeaderMap) -> Result<(), Error> {
        let control = &self.control;
        if headers.get_all(BRIDGE).iter().count() != 1
            || value(headers, INSTANCE) != Some(control.instance())
            || value(headers, "host") != Some(control.bridge_address.to_string().as_str())
            || headers.contains_key("origin")
        {
            return Err(Error::Unauthorized);
        }
        let key = value(headers, BRIDGE)
            .and_then(decode)
            .ok_or(Error::Unauthorized)?;
        if !bool::from(self.bridge_key.ct_eq(&key)) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

impl AsRef<ControlEndpoint> for ServiceEndpoint {
    fn as_ref(&self) -> &ControlEndpoint {
        &self.control
    }
}

/// Owner-private locator for the installed agents' bridge.
#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeDescriptor {
    installation_id: String,
    bridge_address: SocketAddr,
    browser_url: String,
    instance: String,
    secret: String,
}

/// Identity established from the running executable, canonical data directory and opened
/// store.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceIdentity {
    pub build_digest: String,
    /// The running executable's file, as `device:inode:size:mtime:ctime` with nanosecond
    /// times, so a helper that runs the same file can skip hashing itself.
    pub executable_file: String,
    pub data_dir_id: String,
    pub store_id: String,
    pub store_application_id: i64,
}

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

pub fn validate_data_dir(path: &Path) -> Result<(), crate::Error> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::getuid().as_raw()
        || meta.mode() & 0o777 != 0o700
        || path.canonicalize()? != path
    {
        return Err("Expected an owner-only canonical data directory.".into());
    }
    Ok(())
}

/// The running service's endpoint, when the service runs this same build. A helper that runs
/// the service's own executable file proves that without reading it: while the service runs
/// the file, the kernel refuses to open it for writing (`ETXTBSY`), an upgrade replaces it by
/// rename, which gives a new inode, and any change to the file moves its change time. Any
/// other helper hashes itself as the service did at startup.
pub fn read_endpoint(data_dir: &Path) -> Result<ServiceEndpoint, crate::Error> {
    let endpoint: ServiceEndpoint = read_descriptor(data_dir)?;
    let identity = endpoint.control.identity();
    if executable_file().ok().as_ref() != Some(&identity.executable_file)
        && HEXLOWER.encode(&process::executable_digest()?) != identity.build_digest
    {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}

/// The running service's endpoint, when the service runs the build whose digest is `digest`:
/// the whole of it, or only its `ControlEndpoint` for a caller that makes no bridge request.
pub fn read_endpoint_with_build<T: AsRef<ControlEndpoint> + DeserializeOwned>(
    data_dir: &Path,
    digest: &str,
) -> Result<T, crate::Error> {
    let endpoint: T = read_descriptor(data_dir)?;
    if endpoint.as_ref().identity().build_digest != digest {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}

pub fn data_dir_id(path: &Path) -> String {
    HEXLOWER.encode(&sha256(path.as_os_str().as_bytes()))
}

/// The running executable's file: device, inode, size, and modification and change times.
pub(crate) fn executable_file() -> Result<String, crate::Error> {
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
pub(crate) fn private_file(path: &Path) -> Result<File, crate::Error> {
    let named = |error: std::io::Error| {
        std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
    };
    match open_regular(path, &PRIVATE) {
        Ok((file, _)) => Ok(file),
        // The rule drops the error of a missing file; the operating system's own is the same.
        Err(FileRefusal::Missing) => Err(named(Errno::NOENT.into()).into()),
        Err(FileRefusal::Io(error)) => Err(named(error).into()),
        Err(_) => Err(format!("{} is not an owner-only regular file.", path.display()).into()),
    }
}

/// Writes the service descriptor. The service is its only writer, so the rename replaces
/// whatever entry is there, a symlink itself and never its target.
pub(crate) fn publish(data_dir: &Path, endpoint: &ServiceEndpoint) -> Result<(), crate::Error> {
    let mut descriptor = serde_json::to_vec(endpoint)?;
    descriptor.push(b'\n');
    write_atomic(&data_dir.join(RUNTIME), &descriptor, true)?;
    Ok(())
}

/// The fields `T` holds of the service descriptor in `data_dir`, when they are valid and name
/// this data directory.
fn read_descriptor<T: AsRef<ControlEndpoint> + DeserializeOwned>(
    data_dir: &Path,
) -> Result<T, crate::Error> {
    validate_data_dir(data_dir)?;
    let file = private_file(&data_dir.join(RUNTIME))?;
    let mut data = Vec::new();
    file.take(MAX_DESCRIPTOR + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_DESCRIPTOR {
        return Err("Service descriptor exceeds limit.".into());
    }
    // A descriptor without the fields `T` reads is another build's.
    let endpoint: T = serde_json::from_slice(&data).map_err(|_| MISMATCH)?;
    let control = endpoint.as_ref();
    if !control.is_valid() || control.identity().data_dir_id != data_dir_id(data_dir) {
        return Err(MISMATCH.into());
    }
    Ok(endpoint)
}
