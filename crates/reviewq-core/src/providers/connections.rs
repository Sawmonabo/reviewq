//! What a Git hosting or issue tracker connection is, and the values the connection contract
//! takes and returns.

use std::collections::BTreeMap;
use std::fmt;

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::provider::{BoardId, UserId};
use reviewq_protocol::providers::FieldInput;

use crate::Error;
use crate::providers::paging::Position;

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

/// One value a `Choice` field offers, and its label.
#[derive(Clone, Copy, Debug)]
pub struct FieldChoice {
    pub value: &'static str,
    pub label: &'static str,
}

/// A connection's values: its provider, the address its URL field holds, and each other field
/// it declares except the secret one, by the field's key written in snake case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Connection {
    pub provider: ProviderId,
    pub origin: String,
    pub fields: BTreeMap<String, String>,
}

impl Connection {
    /// Whether this saved connection is the drafted one: the same provider and address, and the
    /// draft's value for every field the draft holds. A saved field the provider no longer
    /// declares is not compared; the next save drops it.
    pub fn holds(&self, draft: &Self) -> bool {
        self.provider == draft.provider
            && self.origin == draft.origin
            && draft
                .fields
                .iter()
                .all(|(key, value)| self.fields.get(key) == Some(value))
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
        self.connection.provider == other.connection.provider
            && self.connection.origin == other.connection.origin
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

/// The token a drafted connection goes on with: the saved one, or a new one.
pub enum TokenChange {
    Keep,
    Replace(SecretToken),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogKind {
    Projects(ProjectView),
    Reviewers,
    ReviewerSuggestions,
    Boards,
    Board(BoardId),
    Statuses,
    Filters,
    Sprints(BoardId),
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
    pub saved_reviewer_ids: Vec<UserId>,
    /// Where the page starts; `None` for the first.
    pub position: Option<Position>,
}

pub struct CatalogPage {
    pub items: Vec<CatalogItem>,
    /// Where the page after it starts; `None` where the provider says the list ends.
    pub next: Option<Position>,
}

pub struct CatalogItem {
    pub id: String,
    pub label: String,
    pub path: Option<String>,
    pub board_id: Option<BoardId>,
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
