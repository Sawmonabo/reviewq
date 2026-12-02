//! What a Git hosting or issue tracker connection is, and the values the connection contract
//! takes and returns.

use std::fmt;

use crate::Error;
use crate::settings::TokenChange;
use crate::settings::scope::{JiraTokenType, Provider};

/// One field of a connection a provider declares, in the order the settings page draws it.
#[derive(Clone, Copy, Debug)]
pub struct SettingsField {
    /// The field's key, as the connection's values hold it.
    pub key: &'static str,
    pub label: &'static str,
    pub input: FieldInput,
    pub placeholder: Option<&'static str>,
    /// The values a `Choice` field takes, in the order offered.
    pub choices: &'static [FieldChoice],
    pub default: Option<&'static str>,
}

/// How a settings field is entered. The token is the `Password` field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FieldInput {
    Url,
    Email,
    Password,
    Choice,
}

/// One value a `Choice` field offers, and its label.
#[derive(Clone, Copy, Debug)]
pub struct FieldChoice {
    pub value: &'static str,
    pub label: &'static str,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Connection {
    GitLab {
        origin: String,
    },
    Jira {
        site: String,
        email: String,
        token_type: JiraTokenType,
    },
}

impl Connection {
    pub fn provider(&self) -> Provider {
        match self {
            Self::GitLab { .. } => Provider::GitLab,
            Self::Jira { .. } => Provider::Jira,
        }
    }

    pub fn origin(&self) -> &str {
        match self {
            Self::GitLab { origin } => origin,
            Self::Jira { site, .. } => site,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Identity {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedAccount {
    pub connection: Connection,
    pub identity: Identity,
    /// The tenant the provider's service named for the account, such as an issue tracker's
    /// cloud ID; `None` when the service has none.
    pub tenant: Option<String>,
}

impl VerifiedAccount {
    pub fn same_authority(&self, other: &Self) -> bool {
        self.connection.provider() == other.connection.provider()
            && self.connection.origin() == other.connection.origin()
            && self.identity.id == other.identity.id
            && self.tenant == other.tenant
    }
}

#[derive(Clone)]
pub struct SecretToken(Box<str>);

impl SecretToken {
    pub fn new(value: String) -> Result<Self, Error> {
        if value.is_empty() || value.len() > 8192 || value.chars().any(char::is_control) {
            return Err(Error::InvalidRequest);
        }
        Ok(Self(value.into_boxed_str()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str("SecretToken(<private>)")
    }
}

pub struct SavedConnection {
    pub account: VerifiedAccount,
    pub token: Option<SecretToken>,
}

pub struct DraftConnection {
    pub connection: Connection,
    pub token: TokenChange,
}

pub struct ConnectionAuthority {
    pub connection: Connection,
    pub token: SecretToken,
    pub pinned_account: Option<VerifiedAccount>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogKind {
    Projects(ProjectView),
    Reviewers,
    ReviewerSuggestions,
    Boards,
    Board(u64),
    Statuses,
    Filters,
    Sprints(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectView {
    Member,
    Starred,
    All,
}

pub struct CatalogQuery {
    pub kind: CatalogKind,
    pub text: Option<String>,
    pub states: Vec<String>,
    pub saved_reviewer_ids: Vec<u64>,
    pub offset: u32,
}

pub struct CatalogPage {
    pub items: Vec<CatalogItem>,
    pub next: Option<u32>,
}

pub struct CatalogItem {
    pub id: String,
    pub label: String,
    pub path: Option<String>,
    pub board_id: Option<u64>,
    pub state: Option<String>,
    pub board_type: Option<String>,
    pub status_ids: Vec<String>,
    pub estimate_field: Option<String>,
    pub reviewer: Option<CatalogReviewer>,
    pub outside_view: Option<bool>,
}

pub struct CatalogReviewer {
    pub username: String,
    pub public_email: Option<String>,
}
