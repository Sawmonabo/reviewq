//! Jira Cloud as an issue tracker provider: what it declares, its settings checks and its
//! connections, read from a verified site or through Atlassian's gateway.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::error::ProblemKind;
use reviewq_core::providers::connections::{
    CatalogPage, CatalogQuery, Connection, ConnectionAuthority, FieldChoice, SavedConnection,
    SecretToken, SettingsField, VerifiedAccount,
};
use reviewq_core::providers::issue_trackers::descriptor::IssueTrackerDescriptor;
use reviewq_core::providers::issue_trackers::provider::{
    BoardScope, IssueTrackerConnection, IssueTrackerIdKind, IssueTrackerProvider, VerifiedBoards,
};
use reviewq_core::providers::issue_trackers::registry::IssueTrackerRegistration;
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::providers::{check_account, origin};
use reviewq_core::settings::ConnectionLease;
use reviewq_core::settings::workspace::{BoardSelectionDraft, WorkspaceDraft};
use reviewq_protocol::ids::TicketKey;
use reviewq_protocol::providers::FieldInput;
use url::Url;

use boards::valid_estimate_field;
use client::{Jira, Site, canonical_number};
use keys::{valid_issue_key, valid_project};

mod archive;
mod board_tickets;
mod boards;
mod catalog;
mod client;
mod comments;
mod issues;
mod jql;
mod keys;
mod list_end;
mod problems;
mod sprints;
mod tickets;
mod wiki;

pub(crate) const REGISTRATION: IssueTrackerRegistration = IssueTrackerRegistration {
    descriptor: &DESCRIPTOR,
    build,
};

static DESCRIPTOR: IssueTrackerDescriptor = IssueTrackerDescriptor {
    id: "jira",
    name: "Jira Cloud",
    short_name: "Jira",
    summary: "Project boards, review statuses and ticket details",
    logo: include_str!("jira/logo.svg"),
    fields: &[
        SettingsField {
            key: "site",
            label: "Jira site",
            input: FieldInput::Url,
            placeholder: Some("https://team.atlassian.net"),
            choices: NO_CHOICES,
            default: None,
        },
        SettingsField {
            key: "email",
            label: "Account email",
            input: FieldInput::Email,
            placeholder: None,
            choices: NO_CHOICES,
            default: None,
        },
        SettingsField {
            key: "token",
            label: "API token",
            input: FieldInput::Password,
            placeholder: None,
            choices: NO_CHOICES,
            default: None,
        },
        SettingsField {
            key: "tokenType",
            label: "Token type",
            input: FieldInput::Choice,
            placeholder: None,
            choices: &[
                FieldChoice {
                    value: "unscoped",
                    label: "Unscoped",
                },
                FieldChoice {
                    value: "scoped",
                    label: "Scoped",
                },
            ],
            default: Some("unscoped"),
        },
    ],
    texts: &problems::TEXTS,
};

const NO_CHOICES: &[FieldChoice] = &[];
/// The longest email address a Jira connection takes, in bytes.
const MAX_EMAIL_BYTES: usize = 320;

/// Jira, built once with the service's shared client.
struct JiraProvider {
    services: IssueTrackerServices,
}

impl JiraProvider {
    /// A connection checked with the site's cloud: the account's own when one is pinned
    /// (`Conflict` when the site now names another), else the one the site names.
    async fn verified(
        &self,
        connection: &Connection,
        token: &SecretToken,
        pinned_account: Option<&VerifiedAccount>,
    ) -> Result<(Jira, String), Error> {
        let site = Site::parse(connection, self.services.validation)?;
        let tenant = site.tenant(&self.services.http).await?;
        if pinned_account
            .and_then(|account| account.tenant.as_deref())
            .is_some_and(|expected| expected != tenant)
        {
            return Err(Error::Conflict);
        }
        let jira = Jira::open(site, token, &tenant, &self.services, None)?;
        Ok((jira, tenant))
    }
}

impl IssueTrackerProvider for JiraProvider {
    fn descriptor(&self) -> &'static IssueTrackerDescriptor {
        &DESCRIPTOR
    }

    fn normalize(&self, draft: Connection) -> Result<Connection, Error> {
        if draft.provider.as_str() != DESCRIPTOR.id {
            return Err(Error::InvalidRequest);
        }
        let origin = origin(&draft.origin, self.services.validation)
            .map_err(|_| {
                Error::Provider(problems::TEXTS.problem(ProblemKind::InvalidAddress, None))
            })?
            .origin()
            .ascii_serialization();
        let email = draft.fields.get("email").ok_or(Error::InvalidRequest)?;
        let (local, domain) = email.split_once('@').ok_or(Error::InvalidRequest)?;
        if local.is_empty()
            || domain.is_empty()
            || email.len() > MAX_EMAIL_BYTES
            || email.contains(':')
            || email
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(Connection { origin, ..draft })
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
            let (jira, tenant) = self
                .verified(&connection, &token, pinned_account.as_ref())
                .await?;
            let identity = jira.identity().await?;
            check_account(pinned_account.as_ref(), &identity.id)?;
            Ok(VerifiedAccount {
                connection,
                identity,
                tenant: Some(tenant),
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
            let (jira, _) = self
                .verified(&connection, &token, pinned_account.as_ref())
                .await?;
            if pinned_account.is_some() {
                check_account(pinned_account.as_ref(), &jira.identity().await?.id)?;
            }
            jira.catalog(query).await
        })
    }

    fn valid_board_fields(&self, board: &BoardSelectionDraft) -> bool {
        board
            .ticket_project_keys
            .iter()
            .all(|key| valid_project(key))
            && board
                .estimate_field
                .as_deref()
                .is_none_or(valid_estimate_field)
    }

    fn verify_boards<'a>(
        &'a self,
        connection: &'a SavedConnection,
        draft: &'a WorkspaceDraft,
        enabled_rule: &'a (dyn Fn(&BoardScope) -> Result<(), Error> + Sync),
    ) -> BoxFuture<'a, Result<VerifiedBoards, Error>> {
        Box::pin(async move {
            let tenant = connection
                .account
                .tenant
                .as_deref()
                .ok_or(Error::Conflict)?;
            let token = connection.token.as_ref().ok_or(Error::PreconditionFailed)?;
            let site = Site::parse(&connection.account.connection, self.services.validation)?;
            let jira = Jira::open(site, token, tenant, &self.services, None)?;
            jira.verify_boards(draft, enabled_rule).await
        })
    }

    fn canonical_id(&self, _kind: IssueTrackerIdKind, text: &str) -> Option<String> {
        canonical_number(text)
    }

    fn connect(
        &self,
        connection: &SavedConnection,
        lease: ConnectionLease,
    ) -> Result<Arc<dyn IssueTrackerConnection>, Error> {
        let token = connection.token.as_ref().ok_or(Error::Unauthorized)?;
        let tenant = connection
            .account
            .tenant
            .as_deref()
            .ok_or(Error::Conflict)?;
        let site = Site::parse(&connection.account.connection, self.services.validation)?;
        Ok(Arc::new(Jira::open(
            site,
            token,
            tenant,
            &self.services,
            Some(lease),
        )?))
    }

    fn is_key(&self, text: &str) -> bool {
        valid_issue_key(text)
    }

    fn ticket_link(&self, site: &Url, key: &TicketKey) -> Url {
        ticket_link(site, key)
    }
}

fn build(services: IssueTrackerServices) -> Arc<dyn IssueTrackerProvider> {
    Arc::new(JiraProvider { services })
}

/// `{site}/browse/{key}`, the key percent-encoded as a path segment. `site` can always hold a
/// path, so the append always happens.
fn ticket_link(site: &Url, key: &TicketKey) -> Url {
    let mut url = site.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty().extend(["browse", key.as_str()]);
    }
    url
}
