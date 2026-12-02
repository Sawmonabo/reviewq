//! GitLab as a Git hosting provider: what it declares, and its settings checks and connections.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::access::GITLAB;
use reviewq_core::changes::discussions::observations::DiscussionCache;
use reviewq_core::error::ProblemKind;
use reviewq_core::providers::connections::{
    CatalogKind, CatalogPage, CatalogQuery, Connection, ConnectionAuthority, FieldChoice,
    FieldInput, ProjectView, SavedConnection, SettingsField, VerifiedAccount,
};
use reviewq_core::providers::git_hosting::GitHostingOrigin;
use reviewq_core::providers::git_hosting::descriptor::{
    GitHostingDescriptor, LinkRule, ProfileLink,
};
use reviewq_core::providers::git_hosting::links::LinkTarget;
use reviewq_core::providers::git_hosting::provider::{
    GitHostingConnection, GitHostingIdKind, GitHostingProvider, VerifiedProjects,
};
use reviewq_core::providers::git_hosting::registry::GitHostingRegistration;
use reviewq_core::providers::git_hosting::services::GitHostingServices;
use reviewq_core::providers::{check_account, origin};
use reviewq_core::reports::web_link;
use reviewq_core::settings::workspace::{
    CheckoutBinding, RepositoryBinding, RepositoryDraft, WorkspaceDraft,
};
use reviewq_core::settings::{ConnectionLease, read_checkout};
use reviewq_protocol::ids::provider::{IdForm, ProjectId};
use reviewq_utils::fs::AbsolutePath;

use client::{GitLab, canonical_number, valid_id};

mod approvals;
mod change_reads;
mod client;
mod diffs;
mod discussions;
mod lookup;
mod merge_requests;
mod paths;
mod projects;
mod remote;
mod review_listing;
mod reviewers;
mod tickets;
mod workflow;

pub(crate) const REGISTRATION: GitHostingRegistration = GitHostingRegistration {
    descriptor: &DESCRIPTOR,
    build,
};

static DESCRIPTOR: GitHostingDescriptor = GitHostingDescriptor {
    id: "gitlab",
    name: "GitLab",
    short_name: "GitLab",
    summary: "Merge requests, repository scope and review discussions",
    logo: include_str!("../../../web/src/features/settings/gitlab.svg"),
    fields: &[
        SettingsField {
            key: "origin",
            label: "GitLab address",
            input: FieldInput::Url,
            placeholder: Some("https://gitlab.example.com"),
            choices: NO_CHOICES,
            default: None,
        },
        SettingsField {
            key: "token",
            label: "Personal access token",
            input: FieldInput::Password,
            placeholder: None,
            choices: NO_CHOICES,
            default: None,
        },
    ],
    merge_request_link: LinkRule {
        schemes: &["https", "http"],
        path_pattern: r"^/[^/]+(?:/[^/]+)+/-/merge_requests/[1-9]\d*$",
        placeholder: "https://gitlab.example.com/team/project/-/merge_requests/42",
    },
    report_column: "GitLab",
    update_label: ("MR update", "MR updates"),
    changes_suffix: "/diffs",
    note_id: IdForm {
        pattern: "[1-9][0-9]{0,18}",
        example: "123456",
        hint: "in digits only, such as 123456",
        exact: concat!(
            "[1-9][0-9]{0,17}|[1-8][0-9]{18}|9[0-1][0-9]{17}|92[0-1][0-9]{16}|",
            "922[0-2][0-9]{15}|9223[0-2][0-9]{14}|92233[0-6][0-9]{13}|922337[0-1][0-9]{12}|",
            "92233720[0-2][0-9]{10}|922337203[0-5][0-9]{9}|9223372036[0-7][0-9]{8}|",
            "92233720368[0-4][0-9]{7}|922337203685[0-3][0-9]{6}|9223372036854[0-6][0-9]{5}|",
            "92233720368547[0-6][0-9]{4}|922337203685477[0-4][0-9]{3}|",
            "9223372036854775[0-7][0-9]{2}|922337203685477580[0-6][0-9]{0}|9223372036854775807",
        ),
        description: "A positive upstream numeric identity in a compact projection.",
    },
    profile_link: ProfileLink {
        path: "/{username}",
        username_pattern: r"^[\w][\w.-]*$",
    },
    texts: &GITLAB,
};

const NO_CHOICES: &[FieldChoice] = &[];

/// GitLab, built once with the service's shared client.
struct GitLabProvider {
    services: GitHostingServices,
}

impl GitLabProvider {
    /// A connection to the saved GitLab account; `missing_token` when no token is saved.
    fn open(&self, saved: &SavedConnection, missing_token: Error) -> Result<GitLab, Error> {
        let Connection::GitLab { origin } = &saved.account.connection else {
            return Err(Error::InvalidRequest);
        };
        let token = saved.token.as_ref().ok_or(missing_token)?;
        GitLab::open(origin, token.expose(), &self.services)
    }
}

impl GitHostingProvider for GitLabProvider {
    fn descriptor(&self) -> &'static GitHostingDescriptor {
        &DESCRIPTOR
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        let Connection::GitLab { origin: entered } = draft else {
            return Err(Error::InvalidRequest);
        };
        let origin = origin(&entered, self.services.validation)
            .map_err(|_| Error::Provider(GITLAB.problem(ProblemKind::InvalidAddress, None)))?
            .origin()
            .ascii_serialization();
        Ok(Connection::GitLab { origin })
    }

    fn verify(
        &self,
        authority: ConnectionAuthority,
    ) -> BoxFuture<'_, Result<VerifiedAccount, Error>> {
        Box::pin(async move {
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            let Connection::GitLab { origin } = &connection else {
                return Err(Error::InvalidRequest);
            };
            let gitlab = GitLab::open(origin, token.expose(), &self.services)?;
            let identity = gitlab.current_user().await?;
            check_account(pinned_account.as_ref(), &identity.id)?;
            gitlab
                .project_catalog(CatalogQuery {
                    kind: CatalogKind::Projects(ProjectView::Member),
                    text: None,
                    states: Vec::new(),
                    saved_reviewer_ids: Vec::new(),
                    offset: 0,
                })
                .await?;
            Ok(VerifiedAccount {
                connection,
                identity,
                tenant: None,
            })
        })
    }

    fn catalog(
        &self,
        authority: ConnectionAuthority,
        query: CatalogQuery,
    ) -> BoxFuture<'_, Result<CatalogPage, Error>> {
        Box::pin(async move {
            let ConnectionAuthority {
                connection,
                token,
                pinned_account,
            } = authority;
            let Connection::GitLab { origin } = &connection else {
                return Err(Error::InvalidRequest);
            };
            let gitlab = GitLab::open(origin, token.expose(), &self.services)?;
            let reviewers = query.kind == CatalogKind::Reviewers;
            if reviewers || pinned_account.is_some() {
                check_account(pinned_account.as_ref(), &gitlab.current_user().await?.id)?;
            }
            if reviewers {
                gitlab.reviewer_catalog(query).await
            } else {
                gitlab.project_catalog(query).await
            }
        })
    }

    fn verify_draft_checkout<'a>(
        &'a self,
        connection: &'a SavedConnection,
        project: ProjectId,
        checkout: AbsolutePath,
    ) -> BoxFuture<'a, Result<CheckoutBinding, Error>> {
        Box::pin(async move {
            let gitlab = self.open(connection, Error::Unauthorized)?;
            checked_checkout(&gitlab, project, &checkout).await
        })
    }

    fn verify_projects<'a>(
        &'a self,
        connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        skill_rule: &'a (dyn Fn(&RepositoryDraft) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedProjects, Error>> {
        Box::pin(async move {
            let gitlab = self.open(connection, Error::PreconditionFailed)?;
            let mut repositories = Vec::with_capacity(draft.repositories.len());
            for repo in &draft.repositories {
                let path = gitlab.verify_project(repo.project).await?;
                let checkout = match &repo.checkout {
                    Some(checkout) => {
                        Some(checked_checkout(&gitlab, repo.project, checkout).await?)
                    }
                    None => {
                        skill_rule(repo)?;
                        None
                    }
                };
                repositories.push(RepositoryBinding {
                    project: repo.project,
                    path,
                    checkout,
                    board_selection: repo.board_selection,
                    default_skills: repo.default_skills.clone(),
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
        let Connection::GitLab { origin } = &connection.account.connection else {
            return Err(Error::InvalidRequest);
        };
        let token = connection.token.as_ref().ok_or(Error::Unauthorized)?;
        let account = connection
            .account
            .identity
            .id
            .parse::<u64>()
            .ok()
            .filter(|id| valid_id(*id))
            .ok_or(Error::Conflict)?;
        let mut gitlab = GitLab::open(origin, token.expose(), &self.services)?;
        gitlab.account = Some(account);
        gitlab.lease = Some(lease);
        gitlab.discussions = discussions;
        let gitlab = Arc::new(gitlab);
        Ok(GitHostingConnection {
            reviews: gitlab.clone(),
            changes: gitlab,
        })
    }

    fn canonical_id(&self, _kind: GitHostingIdKind, text: &str) -> Option<String> {
        canonical_number(text)
    }

    fn link(&self, origin: &GitHostingOrigin, target: LinkTarget<'_>) -> Result<String, Error> {
        web_link(origin, target).map(String::from)
    }
}

fn build(services: GitHostingServices) -> Arc<dyn GitHostingProvider> {
    Arc::new(GitLabProvider { services })
}

/// The checkout at `path`, once its remote is shown to be `project`'s.
async fn checked_checkout(
    gitlab: &GitLab,
    project: ProjectId,
    path: &AbsolutePath,
) -> Result<CheckoutBinding, Error> {
    let (checked, remote) = read_checkout(path).await?;
    gitlab
        .verify_checkout_remote(gitlab.configured_project(project), remote)
        .await?;
    Ok(checked)
}
