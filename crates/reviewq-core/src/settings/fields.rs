//! A connection's values checked against the fields its provider declares: the provider a
//! request names, the connection its values draw, the token it goes on with, and the values a
//! saved connection shows.

use std::collections::BTreeMap;

use reviewq_protocol::api::settings::{self as dto, ConnectionKind};
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::providers::FieldInput;

use crate::Error;
use crate::providers::Registries;
use crate::providers::connections::{Connection, SecretToken, SettingsField, TokenChange};

/// The kind of connection `provider` makes and the fields it declares, from the registry that
/// holds it; `InvalidRequest` when neither registry does.
pub(super) fn declared(
    registries: &Registries,
    provider: &ProviderId,
) -> Result<(ConnectionKind, &'static [SettingsField]), Error> {
    if let Ok(found) = registries.git_hosting().get(provider) {
        return Ok((ConnectionKind::GitHosting, found.descriptor().fields));
    }
    let found = registries.issue_trackers().get(provider)?;
    Ok((ConnectionKind::IssueTracker, found.descriptor().fields))
}

/// The connection `values` draw for `provider`, with the kind it makes: the URL field's value is
/// the origin, and each other field's value is kept under its key in snake case, as the saved
/// row holds it. `InvalidRequest` when no registry holds the provider, a value's key is not a
/// field it declares or is its secret field, a field has no value, or a value is not one of the
/// field's choices.
pub(super) fn connection(
    registries: &Registries,
    provider: ProviderId,
    mut values: BTreeMap<String, String>,
) -> Result<(ConnectionKind, Connection), Error> {
    let (kind, fields) = declared(registries, &provider)?;
    let mut origin = None;
    let mut kept = BTreeMap::new();
    for field in fields
        .iter()
        .filter(|field| field.input != FieldInput::Password)
    {
        let value = values.remove(field.key).ok_or(Error::InvalidRequest)?;
        if field.input == FieldInput::Choice
            && !field.choices.iter().any(|choice| choice.value == value)
        {
            return Err(Error::InvalidRequest);
        }
        if field.input == FieldInput::Url && origin.is_none() {
            origin = Some(value);
        } else {
            kept.insert(stored_key(field.key), value);
        }
    }
    if !values.is_empty() {
        return Err(Error::InvalidRequest);
    }
    let connection = Connection {
        provider,
        origin: origin.ok_or(Error::Internal)?,
        fields: kept,
    };
    Ok((kind, connection))
}

/// The token a request asks a connection to go on with.
pub(super) fn token(input: dto::TokenInput) -> Result<TokenChange, Error> {
    Ok(match input {
        dto::TokenInput::Keep => TokenChange::Keep,
        dto::TokenInput::Replace { value } => TokenChange::Replace(SecretToken::new(value)?),
    })
}

/// The values a saved `connection` shows, by the key of each field `fields` declares except the
/// secret one; `Internal` when the saved connection lacks one.
pub(super) fn values(
    fields: &[SettingsField],
    connection: &Connection,
) -> Result<BTreeMap<String, String>, Error> {
    let mut origin = Some(&connection.origin);
    let mut values = BTreeMap::new();
    for field in fields
        .iter()
        .filter(|field| field.input != FieldInput::Password)
    {
        let value = match origin.filter(|_| field.input == FieldInput::Url) {
            Some(value) => {
                origin = None;
                value
            }
            None => connection
                .fields
                .get(&stored_key(field.key))
                .ok_or(Error::Internal)?,
        };
        values.insert(field.key.to_owned(), value.clone());
    }
    Ok(values)
}

/// A declared key as a saved connection's fields hold it: in snake case, so `tokenType` is
/// kept as `token_type`.
fn stored_key(key: &str) -> String {
    let mut stored = String::with_capacity(key.len() + 2);
    for letter in key.chars() {
        if letter.is_ascii_uppercase() {
            stored.push('_');
            stored.push(letter.to_ascii_lowercase());
        } else {
            stored.push(letter);
        }
    }
    stored
}
