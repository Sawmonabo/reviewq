//! A Git host and an issue tracker for core's own tests, which cannot build the real ones:
//! they write each web link as the stored origin or site, and do nothing else.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::provider::{IdForm, ProjectId};
use reviewq_protocol::ids::{ProviderId, TicketKey};
use reviewq_utils::fs::AbsolutePath;
use url::Url;

use super::agents::registry::AgentRegistry;
use super::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, SavedConnection, VerifiedAccount,
};
use super::git_hosting::descriptor::{GitHostingDescriptor, LinkRule, ProfileLink};
use super::git_hosting::links::LinkTarget;
use super::git_hosting::provider::{
    GitHostingConnection, GitHostingIdKind, GitHostingProvider, VerifiedProjects,
};
use super::git_hosting::registry::{GitHostingRegistration, GitHostingRegistry};
use super::git_hosting::services::GitHostingServices;
use super::http::HttpClient;
use super::issue_trackers::descriptor::IssueTrackerDescriptor;
use super::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, IssueTrackerIdKind, IssueTrackerProvider, VerifiedBoards,
};
use super::issue_trackers::registry::{IssueTrackerRegistration, IssueTrackerRegistry};
use super::issue_trackers::services::IssueTrackerServices;
use super::{ProviderTexts, Registries};
use crate::Result;
use crate::changes::discussions::observations::DiscussionCache;
use crate::settings::ConnectionLease;
use crate::settings::workspace::{
    BoardSelectionDraft, CheckoutBinding, RepositoryDraft, WorkspaceDraft,
};

static HOST: GitHostingDescriptor = GitHostingDescriptor {
    id: "host",
    name: "Host",
    short_name: "Host",
    summary: "",
    logo: "",
    fields: &[],
    merge_request_link: LinkRule {
        schemes: &["https"],
        path_pattern: "^/.+$",
        placeholder: "",
    },
    report_column: "Host",
    update_label: ("Update", "Updates"),
    changes_suffix: "",
    note_id: IdForm {
        pattern: "[1-9][0-9]{0,18}",
        example: "123456",
        hint: "in digits only, such as 123456",
        exact: "[1-9][0-9]{0,18}",
        description: "A note ID.",
    },
    profile_link: ProfileLink {
        path: "/{username}",
        username_pattern: "^.+$",
    },
    texts: &HOST_TEXTS,
};
static HOST_TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("host"),
    sentence: |_, _| "".into(),
};
static TRACKER: IssueTrackerDescriptor = IssueTrackerDescriptor {
    id: "tracker",
    name: "Tracker",
    short_name: "Tracker",
    summary: "",
    logo: "",
    fields: &[],
    texts: &TRACKER_TEXTS,
};
static TRACKER_TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("tracker"),
    sentence: |_, _| "".into(),
};

struct Host;

impl GitHostingProvider for Host {
    fn descriptor(&self) -> &'static GitHostingDescriptor {
        &HOST
    }

    fn normalize(&self, _draft: Connection) -> Result<Connection> {
        unreachable!()
    }

    fn verify(&self, _authority: ConnectionAuthority) -> BoxFuture<'_, Result<VerifiedAccount>> {
        unreachable!()
    }

    fn catalog(
        &self,
        _authority: ConnectionAuthority,
        _query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage>> {
        unreachable!()
    }

    fn verify_draft_checkout<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        _project: ProjectId,
        _checkout: AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding>> {
        unreachable!()
    }

    fn verify_projects<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        _draft: &'a WorkspaceDraft,
        _skill_rule: &'a (dyn Fn(&RepositoryDraft) -> Result<()> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedProjects>> {
        unreachable!()
    }

    fn connect(
        &self,
        _connection: &SavedConnection,
        _lease: ConnectionLease,
        _discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection> {
        unreachable!()
    }

    fn canonical_id(&self, _kind: GitHostingIdKind, _text: &str) -> Option<String> {
        unreachable!()
    }

    fn link(&self, origin: &Url, _target: LinkTarget<'_>) -> Url {
        origin.clone()
    }
}

struct Tracker;

impl IssueTrackerProvider for Tracker {
    fn descriptor(&self) -> &'static IssueTrackerDescriptor {
        &TRACKER
    }

    fn normalize(&self, _draft: Connection) -> Result<Connection> {
        unreachable!()
    }

    fn verify(&self, _authority: ConnectionAuthority) -> BoxFuture<'_, Result<VerifiedAccount>> {
        unreachable!()
    }

    fn catalog(
        &self,
        _authority: ConnectionAuthority,
        _query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage>> {
        unreachable!()
    }

    fn valid_board_fields(&self, _board: &BoardSelectionDraft) -> bool {
        unreachable!()
    }

    fn verify_boards<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        _draft: &'a WorkspaceDraft,
        _enabled_rule: &'a (dyn Fn(&BoardScope) -> Result<()> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedBoards>> {
        unreachable!()
    }

    fn canonical_id(&self, _kind: IssueTrackerIdKind, _text: &str) -> Option<String> {
        unreachable!()
    }

    fn connect(
        &self,
        _connection: &SavedConnection,
        _lease: ConnectionLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>> {
        unreachable!()
    }

    fn is_key(&self, _text: &str) -> bool {
        false
    }

    fn ticket_link(&self, site: &Url, _key: &TicketKey) -> Url {
        site.clone()
    }
}

/// The stand-in Git host and issue tracker, and no agent, ready for `Core::install_providers`.
pub(crate) fn registries() -> Registries {
    let http = Arc::new(HttpClient::new().unwrap());
    let git_hosting = GitHostingServices {
        http: http.clone(),
        scratch_dir: std::env::temp_dir(),
        validation: false,
        is_key: Arc::new(|_| false),
    };
    let issue_trackers = IssueTrackerServices {
        http,
        validation: false,
    };
    let host = GitHostingRegistration {
        descriptor: &HOST,
        build: |_| Arc::new(Host),
    };
    let tracker = IssueTrackerRegistration {
        descriptor: &TRACKER,
        build: |_| Arc::new(Tracker),
    };
    Registries::new(
        AgentRegistry::new(Vec::new()).unwrap(),
        GitHostingRegistry::new(&[host], &git_hosting).unwrap(),
        IssueTrackerRegistry::new(&[tracker], &issue_trackers).unwrap(),
    )
    .unwrap()
}
