//! `reviewq serve`: settles the data directory, the web folder and the mode, builds the
//! installation the service runs under, and hands them to the service.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use data_encoding::HEXLOWER;
use reviewq_daemon::endpoint::validate_data_dir;
use reviewq_daemon::http::listener::raise_open_files;
use reviewq_daemon::installation::Installation;
use reviewq_daemon::runtime_settings::{self, Settings};
use reviewq_daemon::{Options, agent_key};
use reviewq_platform::process;
use reviewq_utils::fs::{DirRefusal, create_private_dirs};

use crate::cli::Serve;
use crate::install;
use crate::install::folders::data_dir;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Serves the data directory the global `--profile` or `--runtime-root` names, or the
/// installed one, in the foreground until the service stops.
pub(crate) async fn serve(profile: Option<PathBuf>, options: Serve) -> Result<(), Failure> {
    if options.managed && profile.is_some() {
        return Err("The managed unit uses the installed XDG profile.".into());
    }
    let profile = match (profile, options.runtime_root.as_ref()) {
        (Some(_), Some(_)) => return Err("use either --profile or --runtime-root".into()),
        (None, Some(root)) => root.clone(),
        (profile, None) => data_dir(profile)?,
    };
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
    if options.validation && profile == data_dir(None)? {
        return Err("validation requires a separate private runtime".into());
    }
    create_data_dir(&profile)?;
    let agent_verifier = agent_key::verifier(&profile)?;
    let build_digest = HEXLOWER.encode(&process::executable_digest()?);
    let installation: Arc<dyn Installation> = if options.managed {
        Arc::new(install::Managed::verify(&profile, &build_digest).await?)
    } else {
        if data_dir(None)
            .as_ref()
            .is_ok_and(|installed| *installed == profile)
            && install::journal::installed(&install::folders::Folders::resolve()?)?.is_some()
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

/// Makes the data directory at the absolute `path` and each missing folder above it, private
/// to the user, then checks that it is the user's own private folder.
fn create_data_dir(path: &Path) -> Result<(), Failure> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err("the profile must be a canonical absolute path".into());
    }
    create_private_dirs(path).map_err(|refusal| -> Failure {
        match refusal {
            DirRefusal::NotDirectory(_) => "profile ancestors must be real directories".into(),
            DirRefusal::UnownedParent(_) => {
                "cannot create a profile below an unowned parent".into()
            }
            DirRefusal::Io(error) => error.into(),
        }
    })?;
    validate_data_dir(path)
}
