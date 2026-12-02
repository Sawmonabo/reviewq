//! GitLab's web links: a project, merge request, note, commit or file under a project's path,
//! each path segment percent-encoded.

use reviewq_core::Error;
use reviewq_core::providers::git_hosting::GitHostingOrigin;
use reviewq_core::providers::git_hosting::links::LinkTarget;
use url::Url;

/// The web address of `target` on `origin`.
pub(super) fn link(origin: &GitHostingOrigin, target: LinkTarget<'_>) -> Result<String, Error> {
    let base = Url::parse(origin.as_str())
        .ok()
        .filter(|url| !url.cannot_be_a_base())
        .ok_or(Error::Internal)?;
    let url = match target {
        LinkTarget::Project { path } => appended(&base, path.split('/')),
        LinkTarget::MergeRequest { path, iid } => {
            appended(&base, merge_request(path, &iid.to_string()))
        }
        LinkTarget::Note { path, iid, note } => {
            let mut url = appended(&base, merge_request(path, &iid.to_string()));
            url.set_fragment(Some(&format!("note_{note}")));
            url
        }
        LinkTarget::Commit { path, sha } => {
            appended(&base, path.split('/').chain(["-", "commit", sha.as_str()]))
        }
        LinkTarget::File {
            path,
            sha,
            file,
            line,
        } => {
            let mut url = appended(
                &base,
                path.split('/')
                    .chain(["-", "blob", sha.as_str()])
                    .chain(file.split('/')),
            );
            if let Some(line) = line {
                url.set_fragment(Some(&format!("L{line}")));
            }
            url
        }
    };
    Ok(url.into())
}

/// The path segments of merge request `iid` in the project at `path`.
fn merge_request<'a>(path: &'a str, iid: &'a str) -> impl Iterator<Item = &'a str> {
    path.split('/').chain(["-", "merge_requests", iid])
}

/// `url` with `segments` appended after its path, each percent-encoded, and no empty segment
/// left between them by a trailing `/`.
fn appended<'a>(url: &Url, segments: impl IntoIterator<Item = &'a str>) -> Url {
    let mut url = url.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(segments);
    }
    url
}
