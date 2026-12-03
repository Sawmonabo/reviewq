//! The launches a restart found saved in line, entered again once the service is operational.

use std::sync::Arc;

use tokio::sync::watch;

use crate::http::ApiState;
use crate::startup::StartupState;

/// Once the service is operational, enters again the launches a restart found saved in line.
pub(crate) async fn resume_saved_launches(
    entry: Arc<ApiState>,
    mut startup: watch::Receiver<StartupState>,
) {
    if startup
        .wait_for(|state| *state == StartupState::Operational)
        .await
        .is_err()
    {
        return;
    }
    entry.core.launch().resume_saved().await;
}
