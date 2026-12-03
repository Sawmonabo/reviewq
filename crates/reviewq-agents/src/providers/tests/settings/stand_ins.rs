//! The built Git host and issue tracker for the settings tests, each with its network reads
//! answered here.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, Identity, SavedConnection,
    VerifiedAccount,
};
use reviewq_core::providers::git_hosting::descriptor::GitHostingDescriptor;
use reviewq_core::providers::git_hosting::links::LinkTarget;
use reviewq_core::providers::git_hosting::provider::{
    GitHostingConnection, GitHostingIdKind, GitHostingProvider, VerifiedProjects,
};
use reviewq_core::providers::issue_trackers::descriptor::IssueTrackerDescriptor;
use reviewq_core::providers::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, IssueTrackerIdKind, IssueTrackerProvider, VerifiedBoards,
};
use reviewq_core::settings::ConnectionLease;
use reviewq_core::settings::workspace::{
    BoardSelectionDraft, CheckoutBinding, RepositoryBinding, RepositoryDraft, WorkspaceDraft,
};
use reviewq_protocol::api::settings::BoardType;
use reviewq_protocol::ids::{TicketKey, provider::ProjectId};
use reviewq_utils::fs::AbsolutePath;
use url::Url;

use super::TENANT;

/// The built Git host, its verify and project reads answered here.
pub(super) struct Hosting(pub(super) Arc<dyn GitHostingProvider>);

impl GitHostingProvider for Hosting {
    fn descriptor(&self) -> &'static GitHostingDescriptor {
        self.0.descriptor()
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        self.0.normalize(draft)
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move { Ok(account(authority, None)) })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        self.0.catalog(authority, query)
    }

    fn verify_draft_checkout<'a>(
        &'a self,
        connection: &'a SavedConnection,
        project: ProjectId,
        checkout: AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding, Error>> {
        self.0.verify_draft_checkout(connection, project, checkout)
    }

    fn verify_projects<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        skill_rule: &'a (dyn Fn(&RepositoryDraft) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedProjects, Error>> {
        Box::pin(async move {
            let mut repositories = Vec::new();
            for repository in &draft.repositories {
                if repository.checkout.is_none() {
                    skill_rule(repository)?;
                }
                repositories.push(RepositoryBinding {
                    project: repository.project.clone(),
                    path: format!("group/{}", repository.project),
                    checkout: repository.checkout.clone().map(|root| CheckoutBinding {
                        common_dir: AbsolutePath::from_canonical(root.as_path().join(".git"))
                            .unwrap(),
                        root,
                    }),
                    board_selection: repository.board_selection,
                    default_skills: repository.default_skills.clone(),
                });
            }
            Ok(VerifiedProjects { repositories })
        })
    }

    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
        discussions: Arc<DiscussionCache>,
    ) -> Result<GitHostingConnection, Error> {
        self.0.connect(connection, lease, discussions)
    }

    fn canonical_id(&self, kind: GitHostingIdKind, text: &str) -> Option<String> {
        self.0.canonical_id(kind, text)
    }

    fn link(&self, origin: &Url, target: LinkTarget<'_>) -> Url {
        self.0.link(origin, target)
    }
}

/// The built issue tracker, its verify and board reads answered here.
pub(super) struct Tracker(pub(super) Arc<dyn IssueTrackerProvider>);

impl IssueTrackerProvider for Tracker {
    fn descriptor(&self) -> &'static IssueTrackerDescriptor {
        self.0.descriptor()
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        self.0.normalize(draft)
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move { Ok(account(authority, Some(TENANT))) })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        self.0.catalog(authority, query)
    }

    fn valid_board_fields(&self, board: &BoardSelectionDraft) -> bool {
        self.0.valid_board_fields(board)
    }

    fn verify_boards<'a>(
        &'a self,
        _connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        enabled_rule: &'a (dyn Fn(&BoardScope) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedBoards, Error>> {
        Box::pin(async move {
            let mut boards = Vec::new();
            for selection in &draft.boards {
                let board = BoardScope {
                    label: format!("Board {}", selection.board_id),
                    board_type: BoardType::Scrum,
                    selection: selection.clone(),
                };
                if board.selection.enabled {
                    enabled_rule(&board)?;
                }
                boards.push(board);
            }
            Ok(VerifiedBoards { boards })
        })
    }

    fn canonical_id(&self, kind: IssueTrackerIdKind, text: &str) -> Option<String> {
        self.0.canonical_id(kind, text)
    }

    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>, Error> {
        self.0.connect(connection, lease)
    }

    fn is_key(&self, text: &str) -> bool {
        self.0.is_key(text)
    }

    fn ticket_link(&self, site: &Url, key: &TicketKey) -> Url {
        self.0.ticket_link(site, key)
    }
}

/// The account a verify answers for: the pinned one when the draft keeps it.
fn account(authority: ConnectionAuthority, tenant: Option<&str>) -> VerifiedAccount {
    match authority.pinned_account {
        Some(pinned) => VerifiedAccount {
            connection: authority.connection,
            ..pinned
        },
        None => VerifiedAccount {
            connection: authority.connection,
            identity: Identity {
                id: "7".to_owned(),
                label: "Ada".to_owned(),
            },
            tenant: tenant.map(str::to_owned),
        },
    }
}
