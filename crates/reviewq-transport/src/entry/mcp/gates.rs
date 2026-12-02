use std::sync::Arc;

use reviewq_core::access::AppError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// How many tool calls run at once.
const OVERALL: usize = 32;

/// The turns of tool calls, which the MCP server and the Claude bridge's management route
/// share: a call waits, in arrival order, for a running place. The caller's tool deadline
/// bounds the wait.
pub(in crate::entry) struct Gates {
    overall: Arc<Semaphore>,
}

pub(super) struct Permit {
    _overall: OwnedSemaphorePermit,
}

impl Default for Gates {
    fn default() -> Self {
        Self {
            overall: Arc::new(Semaphore::new(OVERALL)),
        }
    }
}

impl Gates {
    pub(super) async fn enter(&self) -> Result<Permit, AppError> {
        let overall = self
            .overall
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| AppError::Unavailable)?;
        Ok(Permit { _overall: overall })
    }
}
