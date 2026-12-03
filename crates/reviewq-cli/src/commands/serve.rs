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

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Serves the data directory the global `--data-dir` or `--runtime-root` names, or the
/// installed one, in the foreground until the service stops.
pub(crate) async fn serve(named: Option<PathBuf>, options: Serve) -> Result<(), Failure> {
    if options.managed && named.is_some() {
        return Err("The managed unit uses the installed data directory.".into());
    }
    let data_dir = match (named, options.runtime_root.as_ref()) {
        (Some(_), Some(_)) => return Err("Use either --data-dir or --runtime-root.".into()),
        (None, Some(root)) => root.clone(),
        (named, None) => install::folders::data_dir(named)?,
    };
    raise_open_files();
    let settings = Settings::load(&data_dir, options.validation)?;
    let port = settings.port(options.port)?;
    let web = match options.web.as_ref() {
        Some(path) => path.clone(),
        None if options.validation => {
            return Err("Validation requires an explicit web asset directory.".into());
        }
        None => data_dir.join("current/web"),
    }
    .canonicalize()?;
    let retained_assets = data_dir.join(install::PREVIOUS_ASSETS);
    let retained_assets = (options.web.is_none()
        && retained_assets
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir()))
    .then_some(retained_assets);
    if !web.join("index.html").is_file() {
        return Err("Build the browser assets before serving.".into());
    }
    if options.validation && data_dir == install::folders::data_dir(None)? {
        return Err("Validation requires a separate private runtime.".into());
    }
    create_data_dir(&data_dir)?;
    let agent_verifier = agent_key::verifier(&data_dir)?;
    let build_digest = HEXLOWER.encode(&process::executable_digest()?);
    let installation: Arc<dyn Installation> = if options.managed {
        Arc::new(install::Managed::verify(&data_dir, &build_digest).await?)
    } else {
        if install::folders::data_dir(None)
            .as_ref()
            .is_ok_and(|installed| *installed == data_dir)
            && install::journal::installed(&install::folders::Folders::resolve()?)?.is_some()
        {
            return Err("Use reviewq start for the installed data directory.".into());
        }
        Arc::new(install::Unmanaged::new(&data_dir, options.validation))
    };
    let choose = match options.port {
        Some(_) => "choose another with `--port`".to_owned(),
        None => format!(
            "set another `port` in {}",
            runtime_settings::config_path(&data_dir, options.validation).display()
        ),
    };
    reviewq_daemon::run(Options {
        data_dir,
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
        return Err("The data directory must be a canonical absolute path.".into());
    }
    create_private_dirs(path).map_err(|refusal| -> Failure {
        match refusal {
            DirRefusal::NotDirectory(_) => {
                "Data directory ancestors must be real directories.".into()
            }
            DirRefusal::UnownedParent(_) => {
                "Cannot create a data directory below an unowned parent.".into()
            }
            DirRefusal::Io(error) => error.into(),
        }
    })?;
    validate_data_dir(path)
}
