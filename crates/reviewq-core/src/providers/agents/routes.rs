//! The routes an agent declares, as plain data: the service mounts each one under `/api/v1`,
//! checks its access and body limit, and writes the reply around what the agent's handler
//! answers.

use std::sync::Arc;

use bytes::Bytes;
use futures_util::future::BoxFuture;
pub use reqwest::header::HeaderMap;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use tokio::time::Instant;

use crate::{Error, Result};

/// One route an agent's hooks, plugin or install steps call.
#[derive(Clone)]
pub struct Route {
    pub method: Method,
    /// The path under `/api/v1`, a constant of the folder that declares the route.
    pub path: &'static str,
    /// The longest body the route reads. The service refuses a longer one as `InvalidRequest`
    /// before the handler runs, and caps every body at 64 KiB or this limit, whichever is
    /// larger, as `PayloadTooLarge`.
    pub body_limit: usize,
    pub access: RouteAccess,
    pub handler: Arc<dyn RouteHandler>,
}

/// The method a route answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    /// The method as HTTP writes it, which a signed request also signs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

/// Who may call a route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteAccess {
    /// The bridge credential in its header, on a JSON body: an agent's hooks and plugin.
    Bridge,
    /// The signed check over the route's method, path, query and body, with a signed reply:
    /// the command-line program and the installer.
    Control {
        /// The longest reply the service signs, and the program reads.
        reply_limit: usize,
    },
}

/// What the service hands a route's handler.
pub struct RouteRequest {
    pub headers: HeaderMap,
    /// The body as received, at most the route's `body_limit` bytes.
    pub body: Bytes,
    /// When the request's headers were read, for deadlines.
    pub arrived: Instant,
}

impl RouteRequest {
    /// The body decoded as `T`; `InvalidRequest` when it does not decode.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|_| Error::InvalidRequest)
    }
}

/// Answers one route.
pub trait RouteHandler: Send + Sync {
    /// The reply's data as JSON text. The service writes `Success { data, cursor }` around it,
    /// copying the text as it is, with the event cursor it reads after the handler returns,
    /// and writes an error as the one failure reply. A handler may wait a long time.
    fn handle(&self, request: RouteRequest) -> BoxFuture<'_, Result<Box<RawValue>>>;
}

/// `data` encoded once as a handler's reply.
pub fn reply<T: Serialize>(data: &T) -> Result<Box<RawValue>> {
    serde_json::value::to_raw_value(data).map_err(|_| Error::Internal)
}
