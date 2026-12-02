//! What a Git hosting provider is built with.

use std::path::PathBuf;
use std::sync::Arc;

use crate::providers::http::HttpClient;

/// The services core hands a Git hosting provider when it builds it.
#[derive(Clone)]
pub struct GitHostingServices {
    pub http: Arc<HttpClient>,
    /// Where a response body too large to keep in memory is spilled.
    pub scratch_dir: PathBuf,
    /// `serve --validation`: `http` on a numeric loopback address is allowed.
    pub validation: bool,
    /// The registered issue tracker's key check, `|_| false` when none is registered.
    pub is_key: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}
