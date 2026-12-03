//! The service's one router: the `/api/v1` routes, `/mcp`, the stopped page, the web
//! folder's assets and the app document, behind the start-up gate and the request checks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use reviewq_core::Error;
use tower_http::services::ServeDir;

use super::error::ApiError;
use super::middleware::{checks, starting};
use super::routes::{
    self, changes, control, diagrams, launch, queue, sessions, settings, status, system,
    transcripts,
};
use super::{ApiState, agent_callbacks, desktop_channel, events, mcp};

/// Mounts production assets and the private versioned HTTP routes.
pub(crate) fn router(
    entry: Arc<ApiState>,
    web: &Path,
    retained_assets: Option<&Path>,
    agent_verifier: [u8; 32],
) -> Result<Router, Error> {
    let api = Router::new()
        .route("/status", get(status::status))
        .route("/providers", get(system::lists))
        .route("/drawings/{reference}", get(diagrams::read))
        .route("/control/review", post(control::review))
        .route(
            "/control/ack",
            post(control::ack).layer(DefaultBodyLimit::max(160 * 1024)),
        )
        .route("/settings", get(settings::read).put(settings::save))
        .route("/settings/test", post(settings::test))
        .route("/settings/catalog", post(settings::catalog))
        .route("/settings/checkout/skills", post(settings::checkout_skills))
        .route("/settings/disconnect", post(settings::disconnect))
        .route("/events", get(events::feed))
        .route("/session", get(status::browser_proof))
        .route("/notifications/desktop/channel", get(desktop_channel::open))
        .route("/queue", get(queue::queue))
        .route("/queue/sync", get(queue::sync))
        .route("/queue/sprints", post(queue::load_sprints))
        .route("/queue/refresh", post(queue::start_refresh))
        .route("/queue/refresh/{refresh_id}", get(queue::refresh_status))
        .route("/tracking", post(queue::track))
        .route("/tickets/{key}", get(queue::ticket))
        .route("/reviews/resolve", get(queue::resolve))
        .route("/reviews/{review_id}", get(queue::overview))
        .route("/reviews/{review_id}/changes/files", get(changes::files))
        .route(
            "/reviews/{review_id}/changes/revision",
            get(changes::revision),
        )
        .route(
            "/reviews/{review_id}/changes/selected",
            get(changes::selected),
        )
        .route("/reviews/{review_id}/changes/paths", get(changes::paths))
        .route(
            "/reviews/{review_id}/changes/patch",
            get(changes::patch::patch),
        )
        .route("/reviews/{review_id}/changes/source", get(changes::source))
        .route("/reviews/{review_id}/changes/search", get(changes::search))
        .route(
            "/reviews/{review_id}/changes/notes",
            get(changes::search_notes),
        )
        .route(
            "/reviews/{review_id}/changes/notes/destination",
            get(changes::note_destination),
        )
        .route(
            "/reviews/{review_id}/changes/discussions",
            get(changes::discussions),
        )
        .route(
            "/reviews/{review_id}/changes/approvals",
            get(changes::approvals),
        )
        .route("/runs/{run_id}", get(queue::run))
        .route("/runs", get(queue::runs))
        .route("/archive", get(queue::archive))
        .route("/runs/catalog", post(launch::catalog))
        .route("/runs/prepare", post(launch::prepare))
        .route(
            "/runs/start",
            post(launch::start).layer(DefaultBodyLimit::max(144 * 1024)),
        )
        .route(
            "/reviews/{review_id}/launches/{submission_id}",
            get(launch::receipt),
        )
        .route(
            "/reviews/{review_id}/launches/{submission_id}/cancel",
            post(launch::cancel),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/terminal",
            get(sessions::terminal),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/terminal/open",
            post(sessions::open_terminal),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/questions",
            get(sessions::questions),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/questions/{request_id}/answer",
            post(sessions::answer_question),
        )
        .route("/sessions/register", post(sessions::register))
        .merge(routes::routes())
        .merge(system::routes())
        .merge(transcripts::routes())
        .merge(agent_callbacks::routes(&entry.core)?)
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/page",
            get(transcripts::page),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/content",
            get(transcripts::content),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/content/window",
            get(transcripts::document),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/content/markdown",
            get(transcripts::markdown),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/messages",
            get(sessions::messages).post(sessions::send_message),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/messages/{submission_id}",
            get(sessions::message),
        )
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(64 * 1024));
    let router = Router::new()
        .merge(mcp::mount(entry.clone(), agent_verifier))
        .route("/stopped.html", get(system::stopped_page))
        .nest("/api/v1", api);
    let assets = ServeDir::new(web.join("assets"));
    let router = if let Some(previous) = retained_assets {
        router.nest_service("/assets", assets.fallback(ServeDir::new(previous)))
    } else {
        router.nest_service("/assets", assets)
    };
    Ok(router
        .fallback_service(system::web_folder(web, &entry.core))
        .layer(tower_http::timeout::RequestBodyTimeoutLayer::new(
            Duration::from_secs(30),
        ))
        .layer(middleware::from_fn_with_state(entry.clone(), checks))
        .layer(middleware::from_fn_with_state(
            entry.startup.clone(),
            starting,
        ))
        .with_state(entry))
}

async fn api_not_found() -> ApiError {
    Error::NotFound.into()
}
