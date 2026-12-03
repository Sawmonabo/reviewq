//! The web addresses a composed report links to, and the one copy of the Git hosting link
//! rules the provider's `link` also uses and of the ticket link the issue tracker uses. Each is built with the `url` crate from the origins
//! ReviewQ stores, so every path segment is percent-encoded.

use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{GitSha, TicketKey};
use url::Url;

use crate::Error;
use crate::providers::git_hosting::GitHostingOrigin;
use crate::providers::git_hosting::links::LinkTarget;

/// Most ticket links the report's first line holds.
pub const MAX_TICKET_LINKS: usize = 3;

/// The project, merge request and issue tracker site that a version's links point into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportLinks {
    /// `{origin}/{project path}`.
    project: Url,
    /// `{project}/-/merge_requests/{iid}`.
    merge_request: Url,
    /// The issue tracker's site, when one is configured.
    ticket_site: Option<Url>,
}

impl ReportLinks {
    /// The links of merge request `iid` in `project_path` on the Git hosting `origin`, and of
    /// tickets on `ticket_site` when one is stored. Fails with `Internal` when an origin is
    /// not a URL that can hold a path.
    pub fn new(
        origin: &str,
        project_path: &str,
        iid: MergeRequestIid,
        ticket_site: Option<&str>,
    ) -> Result<Self, Error> {
        let project = project(&base(origin)?, project_path);
        let merge_request = merge_request(&project, iid);
        let ticket_site = ticket_site.map(base).transpose()?;
        Ok(Self {
            project,
            merge_request,
            ticket_site,
        })
    }

    pub(super) fn project(&self) -> &Url {
        &self.project
    }

    pub(super) fn merge_request(&self) -> &Url {
        &self.merge_request
    }

    /// `{site}/browse/{key}`, or `None` when no issue tracker site is stored.
    pub(super) fn ticket(&self, key: &TicketKey) -> Option<Url> {
        self.ticket_site.as_ref().map(|site| ticket(site, key))
    }

    /// The file at `path` in commit `sha`, at `line` when given.
    pub(super) fn blob(&self, sha: &GitSha, path: &str, line: Option<u32>) -> Url {
        file(&self.project, sha, path, line)
    }

    pub(super) fn commit(&self, sha: &GitSha) -> Url {
        commit(&self.project, sha)
    }

    /// The merge request's note `note`, a note ID of ASCII digits.
    pub(super) fn note(&self, note: &str) -> Url {
        note_in(&self.merge_request, note)
    }
}

/// The web address of `target` on `origin`, by the same rules as a report's links. Fails with
/// `Internal` when `origin` is not a URL that can hold a path.
pub fn web_link(origin: &GitHostingOrigin, target: LinkTarget<'_>) -> Result<Url, Error> {
    let base = base(origin.as_str())?;
    Ok(match target {
        LinkTarget::Project { path } => project(&base, path),
        LinkTarget::MergeRequest { path, iid } => merge_request(&project(&base, path), iid),
        LinkTarget::Note { path, iid, note } => {
            note_in(&merge_request(&project(&base, path), iid), note)
        }
        LinkTarget::Commit { path, sha } => commit(&project(&base, path), sha),
        LinkTarget::File {
            path,
            sha,
            file: name,
            line,
        } => file(&project(&base, path), sha, name, line),
    })
}

/// The web address of ticket `key` on the issue tracker `site`, by the same rule as a
/// report's ticket links. Fails with `Internal` when `site` is not a URL that can hold a path.
pub fn ticket_link(site: &str, key: &TicketKey) -> Result<Url, Error> {
    Ok(ticket(&base(site)?, key))
}

/// `origin` parsed, or `Internal` when it is not a URL that can hold a path.
fn base(origin: &str) -> Result<Url, Error> {
    Url::parse(origin)
        .ok()
        .filter(|url| !url.cannot_be_a_base())
        .ok_or(Error::Internal)
}

/// `{origin}/{project path}`.
fn project(base: &Url, path: &str) -> Url {
    appended(base, path.split('/'))
}

/// `{project}/-/merge_requests/{iid}`.
fn merge_request(project: &Url, iid: MergeRequestIid) -> Url {
    appended(project, ["-", "merge_requests", &iid.to_string()])
}

/// `{merge request}#note_{note}`.
fn note_in(merge_request: &Url, note: &str) -> Url {
    let mut url = merge_request.clone();
    url.set_fragment(Some(&format!("note_{note}")));
    url
}

/// `{site}/browse/{key}`.
fn ticket(site: &Url, key: &TicketKey) -> Url {
    appended(site, ["browse", key.as_str()])
}

/// `{project}/-/commit/{sha}`.
fn commit(project: &Url, sha: &GitSha) -> Url {
    appended(project, ["-", "commit", sha.as_str()])
}

/// `{project}/-/blob/{sha}/{path}#L{line}`, without the fragment when no line is given.
fn file(project: &Url, sha: &GitSha, path: &str, line: Option<u32>) -> Url {
    let mut url = appended(
        project,
        ["-", "blob", sha.as_str()]
            .into_iter()
            .chain(path.split('/')),
    );
    if let Some(line) = line {
        url.set_fragment(Some(&format!("L{line}")));
    }
    url
}

/// `url` with `segments` appended after its path, each percent-encoded, and no empty segment
/// left between them by a trailing `/`. `url` can always hold a path, because `base` refuses
/// any other, so the append always happens.
fn appended<I>(url: &Url, segments: I) -> Url
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let mut url = url.clone();
    if let Ok(mut path) = url.path_segments_mut() {
        path.pop_if_empty().extend(segments);
    }
    url
}
