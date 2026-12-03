//! What a handler reads from a request before it runs: its path, query and body, each refused
//! as `invalid_request` when it does not decode, and the browser checks.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request};
use axum::http::StatusCode;
use axum::http::request::Parts;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
use serde::de::DeserializeOwned;

use super::ApiState;
use super::error::ApiError;

pub(super) struct ApiPath<T>(pub(super) T);

impl<S: Send + Sync, T: DeserializeOwned + Send> FromRequestParts<S> for ApiPath<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Path::from_request_parts(parts, state)
            .await
            .map(|Path(value)| Self(value))
            .map_err(|_| Error::InvalidRequest.into())
    }
}

pub(super) struct ApiQuery<T>(pub(super) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::from_request_parts(parts, state)
            .await
            .map(|Query(value)| Self(value))
            .map_err(|_| Error::InvalidRequest.into())
    }
}

pub(super) struct ApiBytes(pub(super) Bytes);

impl<S: Send + Sync> FromRequest<S> for ApiBytes {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        Bytes::from_request(request, state)
            .await
            .map(Self)
            .map_err(|error| {
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    Error::PayloadTooLarge
                } else {
                    Error::InvalidRequest
                }
                .into()
            })
    }
}

/// The request body decoded as JSON, refused as `invalid_request` when it does not decode and
/// as `payload_too_large` past the route's body limit, as `ApiBytes` is.
pub(super) struct ApiJson<T>(pub(super) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, Self::Rejection> {
        let ApiBytes(bytes) = ApiBytes::from_request(request, state).await?;
        serde_json::from_slice(&bytes)
            .map(Self)
            .map_err(|_| Error::InvalidRequest.into())
    }
}

/// A browser read: the page's own address and fetch site, checked from the headers before the
/// handler reads anything else of the request.
pub(super) struct BrowserRead(pub(super) Actor);

impl FromRequestParts<Arc<ApiState>> for BrowserRead {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        entry: &Arc<ApiState>,
    ) -> Result<Self, Self::Rejection> {
        entry.auth.browser_actor(&parts.headers, false).map(Self)
    }
}

/// A browser change: a read's checks, then the page's origin and its proof, checked from the
/// headers before the handler reads anything else of the request.
pub(super) struct BrowserWrite(pub(super) Actor);

impl FromRequestParts<Arc<ApiState>> for BrowserWrite {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        entry: &Arc<ApiState>,
    ) -> Result<Self, Self::Rejection> {
        entry.auth.browser_actor(&parts.headers, true).map(Self)
    }
}
