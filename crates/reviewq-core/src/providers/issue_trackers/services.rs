//! What an issue tracker provider is built with.

use std::sync::Arc;

use crate::providers::http::HttpClient;

/// The services core hands an issue tracker provider when it builds it.
#[derive(Clone)]
pub struct IssueTrackerServices {
    pub http: Arc<HttpClient>,
    /// `serve --validation`: `http` on a numeric loopback address is allowed.
    pub validation: bool,
}
