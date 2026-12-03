use std::fs::DirBuilder;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use data_encoding::HEXLOWER;
use reviewq_daemon::endpoint::{default_data_dir, read_endpoint, validate_data_dir};
use reviewq_daemon::http::listener::raise_open_files;
use reviewq_daemon::installation::Installation;
use reviewq_daemon::runtime_settings::{self, Settings};
use reviewq_daemon::{Options, agent_key};
use reviewq_platform::process;
use reviewq_transport::ServiceEndpoint;

use crate::cli::Serve;
use crate::install;

type Failure = Box<dyn std::error::Error + Send + Sync>;

pub(crate) fn profile(override_path: Option<PathBuf>) -> Result<PathBuf, Failure> {
    if let Some(path) = override_path {
        return Ok(path);
    }
    Ok(default_data_dir().ok_or("cannot resolve a private profile")?)
}

pub(crate) async fn serve(profile: PathBuf, options: Serve) -> Result<(), Failure> {
    raise_open_files();
    let settings = Settings::load(&profile, options.validation)?;
    let port = settings.port(options.port)?;
    let web = match options.web.as_ref() {
        Some(path) => path.clone(),
        None if options.validation => {
            return Err("validation requires an explicit web asset directory".into());
        }
        None => profile.join("current/web"),
    }
    .canonicalize()?;
    let retained_assets = profile.join(install::PREVIOUS_ASSETS);
    let retained_assets = (options.web.is_none()
        && retained_assets
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir()))
    .then_some(retained_assets);
    if !web.join("index.html").is_file() {
        return Err("build the browser assets before serving".into());
    }
    if options.validation && profile == self::profile(None)? {
        return Err("validation requires a separate private runtime".into());
    }
    create_profile(&profile)?;
    let agent_verifier = agent_key::verifier(&profile)?;
    let build_digest = HEXLOWER.encode(&process::executable_digest()?);
    let installation: Arc<dyn Installation> = if options.managed {
        Arc::new(install::Managed::verify(&profile, &build_digest).await?)
    } else {
        if self::profile(None)
            .as_ref()
            .is_ok_and(|installed| *installed == profile)
            && install::installed(&install::paths::Paths::resolve()?)?.is_some()
        {
            return Err("Use reviewq start for the installed profile.".into());
        }
        Arc::new(install::Unmanaged::new(&profile, options.validation))
    };
    let choose = match options.port {
        Some(_) => "choose another with `--port`".to_owned(),
        None => format!(
            "set another `port` in {}",
            runtime_settings::config_path(&profile, options.validation).display()
        ),
    };
    reviewq_daemon::run(Options {
        data_dir: profile,
        web,
        retained_assets,
        port,
        port_hint: choose,
        validation: options.validation,
        settings,
        wsl_distribution: options.wsl_distribution,
        agent_verifier,
        build_digest,
        installation,
    })
    .await
}

fn create_profile(path: &Path) -> Result<(), Failure> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err("the profile must be a canonical absolute path".into());
    }
    let user = rustix::process::getuid().as_raw();
    let mut current = PathBuf::from("/");
    for name in path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    }) {
        current.push(name);
        match current.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err("profile ancestors must be real directories".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if current
                    .parent()
                    .ok_or("missing profile parent")?
                    .metadata()?
                    .uid()
                    != user
                {
                    return Err("cannot create a profile below an unowned parent".into());
                }
                DirBuilder::new().mode(0o700).create(&current)?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    validate_data_dir(path)
}

pub(crate) fn read_native_endpoint(profile: &Path) -> Result<ServiceEndpoint, Failure> {
    let endpoint = read_endpoint(profile)?;
    install::bridge::verify(profile, &endpoint)?;
    Ok(endpoint)
}
