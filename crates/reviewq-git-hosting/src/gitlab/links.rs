//! GitLab's web addresses: a project, a merge request, a note, a commit and a file, built under
//! the stored origin with every path segment percent-encoded.

use reviewq_core::providers::git_hosting::links::LinkTarget;
use url::Url;

/// The web address of `target` under `origin`, a URL that can hold a path.
pub(super) fn link(origin: &Url, target: LinkTarget<'_>) -> Url {
    match target {
        LinkTarget::Project { path } => appended(origin, path, [""; 0]),
        LinkTarget::MergeRequest { path, iid } => {
            appended(origin, path, ["-", "merge_requests", iid.as_str()])
        }
        LinkTarget::Note { path, iid, note } => {
            let mut url = appended(origin, path, ["-", "merge_requests", iid.as_str()]);
            url.set_fragment(Some(&format!("note_{note}")));
            url
        }
        LinkTarget::Commit { path, sha } => appended(origin, path, ["-", "commit", sha.as_str()]),
        LinkTarget::File {
            path,
            sha,
            file,
            line,
        } => {
            let rest = ["-", "blob", sha.as_str()]
                .into_iter()
                .chain(file.split('/'));
            let mut url = appended(origin, path, rest);
            if let Some(line) = line {
                url.set_fragment(Some(&format!("L{line}")));
            }
            url
        }
    }
}

/// `{origin}/{path}`, then `rest` when it has a segment, each segment percent-encoded. Before
/// each of the two parts an empty last segment left by a trailing `/` is dropped. `origin` can
/// always hold a path, so the append always happens.
fn appended<'a>(origin: &Url, path: &str, rest: impl IntoIterator<Item = &'a str>) -> Url {
    let mut url = origin.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty().extend(path.split('/'));
        let mut rest = rest.into_iter().peekable();
        if rest.peek().is_some() {
            segments.pop_if_empty().extend(rest);
        }
    }
    url
}
