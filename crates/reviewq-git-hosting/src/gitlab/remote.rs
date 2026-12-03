//! Whether a checkout's Git remote points at a GitLab project.

use percent_encoding::percent_decode_str;
use reviewq_core::Error;
use reviewq_core::providers::git_hosting::reviews::ConfiguredProject;
use url::Url;

use super::client::GitLab;

/// The scheme of a remote written as an SSH URL.
pub(super) const SSH_SCHEME: &str = "ssh";
/// The user GitLab's SSH remotes log in as, as in `git@host:group/project.git`.
pub(super) const SSH_USER: &str = "git";

impl GitLab {
    pub(super) async fn verify_checkout_remote(
        &self,
        project: ConfiguredProject,
        remote: String,
    ) -> Result<ConfiguredProject, Error> {
        if project.origin != self.identity
            || remote.len() > 4096
            || remote.chars().any(char::is_control)
        {
            return Err(Error::NotFound);
        }
        let path = match Url::parse(&remote) {
            Ok(url) if matches!(url.scheme(), "https" | "http") => {
                if url.origin() != self.origin.origin()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(Error::NotFound);
                }
                url.path().to_owned()
            }
            Ok(url) if url.scheme() == SSH_SCHEME => {
                if url.port().is_some_and(|port| port != 22) {
                    return Err(Error::NotFound);
                }
                self.ssh_project_path(&url)?.to_owned()
            }
            _ => self.scp_project_path(&remote)?.to_owned(),
        };
        let path = percent_decode_str(&path)
            .decode_utf8()
            .map_err(|_| Error::InvalidRequest)?;
        let path = path.trim_start_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let expected = self.project(&project.project_id).await?;
        if path != expected.path_with_namespace {
            return Err(Error::NotFound);
        }
        Ok(project)
    }

    pub(super) fn ssh_project_path<'a>(&self, url: &'a Url) -> Result<&'a str, Error> {
        if url.scheme() != SSH_SCHEME
            || !url
                .host_str()
                .zip(self.origin.host_str())
                .is_some_and(|(host, origin)| host.eq_ignore_ascii_case(origin))
            || url.username() != SSH_USER
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::NotFound);
        }
        Ok(url.path())
    }

    pub(super) fn scp_project_path<'a>(&self, remote: &'a str) -> Result<&'a str, Error> {
        let origin = self.origin.host_str().ok_or(Error::Internal)?;
        let (host, path) = remote
            .strip_prefix(SSH_USER)
            .and_then(|address| address.strip_prefix('@'))
            .and_then(|address| address.split_at_checked(origin.len()))
            .ok_or(Error::NotFound)?;
        if !host.eq_ignore_ascii_case(origin) {
            return Err(Error::NotFound);
        }
        path.strip_prefix(':').ok_or(Error::NotFound)
    }
}
