//! One open Jira connection: its site, its API base on the site or Atlassian's gateway, its
//! sign-in header and lease, and the reads every part of the Jira folder shares.

use std::str::FromStr;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reviewq_core::Error;
use reviewq_core::providers::connections::{Connection, Identity, SecretToken};
use reviewq_core::providers::http::{AUTHORIZATION, HeaderMap, HeaderValue, HttpClient, Request};
use reviewq_core::providers::issue_trackers::services::IssueTrackerServices;
use reviewq_core::providers::{origin, safe_label};
use reviewq_core::settings::ConnectionLease;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use super::problems::TEXTS;
use super::{DESCRIPTOR, tickets};

pub(super) const METADATA_LIMIT: usize = 1024 * 1024;
/// Atlassian's API gateway, which a scoped Jira token reads Jira through instead of the site.
const ATLASSIAN_GATEWAY: &str = "api.atlassian.com";
/// The largest tenant reply ReviewQ reads.
const TENANT_LIMIT: usize = 16 * 1024;
/// The largest reply about the signed-in account ReviewQ reads.
const ACCOUNT_LIMIT: usize = 64 * 1024;

/// A Jira client pinned to one verified site and its cloud.
pub(super) struct Jira {
    pub(super) http: Arc<HttpClient>,
    pub(super) site: Url,
    pub(super) api: Url,
    headers: HeaderMap,
    pub(super) lease: Option<ConnectionLease>,
    pub(super) ticket_cache: tickets::Cache,
}

impl Jira {
    /// Opens a connection to `site` in the cloud `tenant`, signed in with `token`.
    pub(super) fn open(
        site: Site<'_>,
        token: &SecretToken,
        tenant: &str,
        services: &IssueTrackerServices,
        lease: Option<ConnectionLease>,
    ) -> Result<Self, Error> {
        let Site {
            url: site,
            email,
            token_type,
        } = site;
        let id = uuid::Uuid::parse_str(tenant).map_err(|_| Error::InvalidRequest)?;
        let api = match token_type {
            TokenType::Unscoped => site.clone(),
            TokenType::Scoped if services.validation => site
                .join(&format!("ex/jira/{id}/"))
                .map_err(|_| Error::Internal)?,
            TokenType::Scoped => Url::parse(&format!("https://{ATLASSIAN_GATEWAY}/ex/jira/{id}/"))
                .map_err(|_| Error::Internal)?,
        };
        let secret = STANDARD.encode(format!("{email}:{}", token.expose()));
        let mut auth =
            HeaderValue::from_str(&format!("Basic {secret}")).map_err(|_| Error::InvalidRequest)?;
        auth.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, auth);
        Ok(Self {
            http: services.http.clone(),
            site,
            api,
            headers,
            lease,
            ticket_cache: tickets::Cache::default(),
        })
    }

    /// The signed-in account; `Forbidden` when Jira says it is not active.
    pub(super) async fn identity(&self) -> Result<Identity, Error> {
        let reply: Account = self.read("rest/api/2/myself", &[], ACCOUNT_LIMIT).await?;
        if reply.active == Some(false) {
            return Err(Error::Forbidden);
        }
        Ok(Identity {
            id: safe_label(&reply.account_id, 512)?,
            label: safe_label(&reply.display_name, 512)?,
        })
    }

    /// Reads `path` under the API base. Jira Cloud's answers carry the retry and rate-limit
    /// headers the shared client reads.
    /// [Jira Cloud](https://developer.atlassian.com/cloud/jira/platform/rate-limiting/)
    pub(super) async fn read<T: DeserializeOwned>(
        &self,
        path: &str,
        parameters: &[(&str, String)],
        limit: usize,
    ) -> Result<T, Error> {
        let request = self.request(path, parameters)?;
        let (_, body) = self.http.bounded(request, limit).await?;
        serde_json::from_slice(&body).map_err(|_| Error::Unavailable)
    }

    /// Reads a list page under the API base through the streamed decoder, with no byte cap:
    /// `T` keeps only the fields ReviewQ uses.
    pub(super) async fn read_page<T: DeserializeOwned + Send + 'static>(
        &self,
        path: &str,
        parameters: &[(&str, String)],
    ) -> Result<T, Error> {
        let request = self.request(path, parameters)?;
        let (_, page) = self
            .http
            .decoded(request, |body| {
                serde_json::from_reader(body).map_err(|_| Error::Unavailable)
            })
            .await?;
        Ok(page)
    }

    pub(super) fn request(
        &self,
        path: &str,
        parameters: &[(&str, String)],
    ) -> Result<Request<'_>, Error> {
        let mut url = self.api.join(path).map_err(|_| Error::Internal)?;
        if url.origin() != self.api.origin() || !url.path().starts_with(self.api.path()) {
            return Err(Error::Forbidden);
        }
        if !parameters.is_empty() {
            url.query_pairs_mut().extend_pairs(parameters);
        }
        Ok(Request {
            texts: &TEXTS,
            url,
            headers: self.headers.clone(),
            lease: self.lease.as_ref(),
            gateway: Some(ATLASSIAN_GATEWAY),
        })
    }
}

/// A saved Jira connection's values, with its site parsed under the rule it was saved with.
pub(super) struct Site<'a> {
    url: Url,
    email: &'a str,
    token_type: TokenType,
}

impl<'a> Site<'a> {
    /// The values of a saved Jira `connection`, its site under the `validation` rule:
    /// `InvalidRequest` for another provider's connection, `Internal` when its email or token
    /// type is missing or the token type is not one Jira offers.
    pub(super) fn parse(connection: &'a Connection, validation: bool) -> Result<Self, Error> {
        if connection.provider.as_str() != DESCRIPTOR.id {
            return Err(Error::InvalidRequest);
        }
        let email = connection.fields.get("email").ok_or(Error::Internal)?;
        let token_type = match connection.fields.get("token_type").map(String::as_str) {
            Some("unscoped") => TokenType::Unscoped,
            Some("scoped") => TokenType::Scoped,
            _ => return Err(Error::Internal),
        };
        Ok(Self {
            url: origin(&connection.origin, validation)?,
            email,
            token_type,
        })
    }

    /// The cloud ID the site names, read without a token: a hyphenated UUID that is not nil.
    pub(super) async fn tenant(&self, http: &HttpClient) -> Result<String, Error> {
        let url = self
            .url
            .join("_edge/tenant_info")
            .map_err(|_| Error::Internal)?;
        let request = Request {
            texts: &TEXTS,
            url,
            headers: HeaderMap::new(),
            lease: None,
            gateway: Some(ATLASSIAN_GATEWAY),
        };
        let (_, body) = http.bounded(request, TENANT_LIMIT).await?;
        let tenant: Tenant = serde_json::from_slice(&body).map_err(|_| Error::Unavailable)?;
        let id = uuid::Uuid::parse_str(&tenant.cloud_id).map_err(|_| Error::Unavailable)?;
        if id.is_nil() || id.hyphenated().to_string() != tenant.cloud_id {
            return Err(Error::Unavailable);
        }
        Ok(tenant.cloud_id)
    }
}

/// How a Jira token reads Jira: on the site, or through Atlassian's gateway.
#[derive(Clone, Copy)]
enum TokenType {
    Unscoped,
    Scoped,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tenant {
    cloud_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    account_id: String,
    display_name: String,
    active: Option<bool>,
}

/// Whether Jira's numeric ID is one ReviewQ keeps: 1 to `i64::MAX`.
pub(super) fn valid_id(id: u64) -> bool {
    (1..=i64::MAX as u64).contains(&id)
}

/// Jira's numeric ID `id` as the text ID ReviewQ keeps, or `Unavailable` when Jira sent a
/// number ReviewQ does not keep.
pub(super) fn jira_id<T: FromStr>(id: u64) -> Result<T, Error> {
    if !valid_id(id) {
        return Err(Error::Unavailable);
    }
    id.to_string().parse().map_err(|_| Error::Unavailable)
}

/// The number Jira writes as the ID text `id`, or `NotFound` when `id` is not written as Jira
/// writes its IDs.
pub(super) fn number(id: &str) -> Result<u64, Error> {
    id.parse::<u64>()
        .ok()
        .filter(|number| valid_id(*number) && !id.starts_with(['0', '+']))
        .ok_or(Error::NotFound)
}

/// The text Jira's IDs are written in: the decimal of a number ReviewQ keeps.
pub(super) fn canonical_number(text: &str) -> Option<String> {
    text.parse::<u64>()
        .ok()
        .filter(|number| valid_id(*number))
        .map(|number| number.to_string())
}
