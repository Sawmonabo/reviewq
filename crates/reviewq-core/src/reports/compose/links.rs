//! The web addresses a composed report links to. The stored origins are parsed once per
//! snapshot, and the Git hosting and issue tracker providers build each link under them.

use reviewq_protocol::ids::provider::MergeRequestIid;
use reviewq_protocol::ids::{GitSha, TicketKey};
use url::Url;

use crate::providers::git_hosting::links::LinkTarget;
use crate::providers::git_hosting::provider::GitHostingProvider;
use crate::providers::issue_trackers::provider::IssueTrackerProvider;
use crate::providers::link_base;
use crate::settings::{git_hosting, issue_tracker};
use crate::{Core, Error};

/// Most ticket links the report's first line holds.
pub const MAX_TICKET_LINKS: usize = 3;

/// The Git hosting origin, project and merge request, and the issue tracker site, that a
/// version's links point into.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportLinks {
    origin: Url,
    project_path: String,
    iid: MergeRequestIid,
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
        iid: &MergeRequestIid,
        ticket_site: Option<&str>,
    ) -> Result<Self, Error> {
        Ok(Self {
            origin: link_base(origin)?,
            project_path: project_path.to_owned(),
            iid: iid.clone(),
            ticket_site: ticket_site.map(link_base).transpose()?,
        })
    }
}

/// The built Git hosting and issue tracker providers, which build a report's links.
#[derive(Clone, Copy)]
pub(crate) struct LinkProviders<'a> {
    git_hosting: &'a dyn GitHostingProvider,
    issue_tracker: &'a dyn IssueTrackerProvider,
}

impl<'a> LinkProviders<'a> {
    /// The providers start-up built; `Unavailable` before they are installed.
    pub(crate) fn of(core: &'a Core) -> Result<Self, Error> {
        Ok(Self {
            git_hosting: git_hosting(core)?.as_ref(),
            issue_tracker: issue_tracker(core)?.as_ref(),
        })
    }
}

impl LinkForms for LinkProviders<'_> {
    fn link(&self, origin: &Url, target: LinkTarget<'_>) -> Url {
        self.git_hosting.link(origin, target)
    }

    fn ticket_link(&self, site: &Url, key: &TicketKey) -> Url {
        self.issue_tracker.ticket_link(site, key)
    }
}

/// A report's links while it is composed: the project's and the merge request's built once,
/// every other one when compose writes it.
pub(super) struct Links<'a> {
    stored: &'a ReportLinks,
    forms: &'a dyn LinkForms,
    project: Url,
    merge_request: Url,
}

impl<'a> Links<'a> {
    pub(super) fn new(stored: &'a ReportLinks, forms: &'a dyn LinkForms) -> Self {
        let path = stored.project_path.as_str();
        let iid = &stored.iid;
        Self {
            project: forms.link(&stored.origin, LinkTarget::Project { path }),
            merge_request: forms.link(&stored.origin, LinkTarget::MergeRequest { path, iid }),
            stored,
            forms,
        }
    }

    pub(super) fn project(&self) -> &Url {
        &self.project
    }

    pub(super) fn merge_request(&self) -> &Url {
        &self.merge_request
    }

    /// The ticket's link, or `None` when no issue tracker site is stored.
    pub(super) fn ticket(&self, key: &TicketKey) -> Option<Url> {
        let site = self.stored.ticket_site.as_ref()?;
        Some(self.forms.ticket_link(site, key))
    }

    /// The file at `file` in commit `sha`, at `line` when given.
    pub(super) fn blob(&self, sha: &GitSha, file: &str, line: Option<u32>) -> Url {
        self.link(LinkTarget::File {
            path: &self.stored.project_path,
            sha,
            file,
            line,
        })
    }

    pub(super) fn commit(&self, sha: &GitSha) -> Url {
        self.link(LinkTarget::Commit {
            path: &self.stored.project_path,
            sha,
        })
    }

    /// The merge request's note `note`, a note ID of ASCII digits.
    pub(super) fn note(&self, note: &str) -> Url {
        self.link(LinkTarget::Note {
            path: &self.stored.project_path,
            iid: &self.stored.iid,
            note,
        })
    }

    fn link(&self, target: LinkTarget<'_>) -> Url {
        self.forms.link(&self.stored.origin, target)
    }
}

/// What builds a report's links under its stored origins: the built providers, or a test's
/// own forms.
pub(crate) trait LinkForms {
    fn link(&self, origin: &Url, target: LinkTarget<'_>) -> Url;
    fn ticket_link(&self, site: &Url, key: &TicketKey) -> Url;
}
