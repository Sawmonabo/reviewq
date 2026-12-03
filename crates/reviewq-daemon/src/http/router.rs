//! The service's one router: the `/api/v1` routes, `/mcp`, the stopped page, the web
//! folder's assets and the app document, behind the signing of control requests, the start-up
//! gate and the request checks.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use reviewq_core::Error;
use reviewq_protocol::control::{
    ACK, REFRESH, REFRESH_STATUS, REVIEW, ROUTES, STATUS, STATUS_QUEUE,
};
use tower_http::services::ServeDir;

use super::error::ApiError;
use super::middleware::{Signing, checks, signing, starting};
use super::routes::{
    self, changes, control, diagrams, launch, markdown, queue, sessions, settings, status, system,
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
    let (agent_routes, mut control_routes) = agent_callbacks::routes(&entry.core)?;
    control_routes.extend(ROUTES);
    let api = Router::new()
        .route(STATUS.path, get(status::status))
        .route(STATUS_QUEUE.path, get(status::queue))
        .route("/providers", get(system::lists))
        .route("/drawings/{reference}", get(diagrams::read))
        .route(REVIEW.path, post(control::review))
        .route(
            ACK.path,
            post(control::ack).layer(DefaultBodyLimit::max(ACK.body_limit)),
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
        .route(REFRESH.path, post(queue::start_refresh))
        .route(REFRESH_STATUS.path, get(queue::refresh_status))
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
        .merge(agent_routes)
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
            "/runs/{run_id}/sessions/{session_key}/history/content/scan",
            get(transcripts::scan),
        )
        .route(
            "/runs/{run_id}/sessions/{session_key}/history/content/markdown",
            get(transcripts::markdown),
        )
        .route(
            "/markdown/cut",
            post(markdown::cut).layer(DefaultBodyLimit::max(markdown::MAX_CUT_BYTES)),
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
        .layer(middleware::from_fn_with_state(
            Arc::new(Signing {
                entry: entry.clone(),
                routes: control_routes,
            }),
            signing,
        ))
        .with_state(entry))
}

async fn api_not_found() -> ApiError {
    Error::NotFound.into()
}
