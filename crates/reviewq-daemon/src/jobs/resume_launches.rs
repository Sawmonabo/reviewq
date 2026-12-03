//! The launches a restart found saved in line, entered again once the service is operational.

use reviewq_core::Core;

/// Enters again the launches a restart found saved in line. The scheduler starts it once the
/// service is operational.
pub(super) async fn resume_saved_launches(core: Core) {
    core.launch().resume_saved().await;
}
