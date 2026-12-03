//! The `/api/v1` routes, one file for each feature.

use std::sync::Arc;

use axum::Router;

use super::ApiState;

pub(super) mod actions;
pub(super) mod changes;
pub(super) mod control;
pub(super) mod decisions;
pub(super) mod diagrams;
pub(super) mod followups;
pub(super) mod launch;
pub(super) mod markdown;
pub(super) mod notifications;
pub(super) mod queue;
pub(super) mod reports;
pub(super) mod sessions;
pub(super) mod settings;
pub(super) mod status;
pub(super) mod system;
pub(super) mod transcripts;

/// The routes each feature's file lists itself: the recovery, follow-up, action, decision,
/// notification and report routes.
pub(super) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .merge(sessions::recovery_routes())
        .merge(followups::routes())
        .merge(actions::routes())
        .merge(decisions::routes())
        .merge(notifications::routes())
        .merge(reports::routes())
}
