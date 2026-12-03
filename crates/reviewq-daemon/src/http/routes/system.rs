//! The pages the service writes itself and the System page's routes. The System routes say
//! what is running and start at login, quit and uninstall; each change is a browser mutation,
//! and the installed-mode and install-lock refusals of the service's own controls reach the
//! page as `409` with their sentence. The app document carries the provider lists inside
//! itself, in the one element every tab reads first; `GET /api/v1/providers` gives the same
//! lists to the development server, which fills its own copy of the document.

use std::path::{Component, Path};
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any_service, get, post};
use axum::{Json, Router};
use futures_util::future::BoxFuture;
use percent_encoding::percent_decode_str;
use reviewq_core::system::{self, SystemRefusal};
use reviewq_core::{Core, Error};
use reviewq_protocol::api::system::{self as dto, SystemMode};
use reviewq_protocol::providers::ProviderLists;
use reviewq_protocol::reply::Success;
use reviewq_protocol::timestamp::Timestamp;
use serde::de::DeserializeOwned;
use tower_http::services::ServeDir;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiBytes, BrowserRead, BrowserWrite};
use crate::http::reply::success;
use crate::system::System;

/// The page's one installed marker. Only the installed service turns the Start button on.
const INSTALLED_OFF: &str = "data-installed=\"off\"";
const INSTALLED_ON: &str = "data-installed=\"on\"";
/// The one empty element of `index.html` that the lists are written into.
const EMPTY_ELEMENT: &str = r#"<script type="application/json" id="provider-lists"></script>"#;
/// Where the element's text goes: after its opening tag, before `</script>`.
const TEXT_AT: usize = EMPTY_ELEMENT.len() - "</script>".len();

/// The document's file, and the core whose lists go into it.
#[derive(Clone)]
struct Page {
    file: Arc<Path>,
    core: Core,
}

pub(crate) fn routes() -> Router<Arc<ApiState>> {
    Router::new()
        .route("/system", get(facts))
        .route("/system/quit", post(quit))
        .route("/system/login-start", post(login_start))
        .route("/system/uninstall", post(uninstall))
}

async fn facts(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
) -> Result<Json<dto::SystemFactsResponse>, ApiError> {
    let controls = port(&entry)?;
    // A source that cannot load, such as one with a broken saved token, leaves only the
    // last refresh unknown, so Quit and Uninstall stay on the page.
    let sync = async {
        let active = entry.core.settings().connections().await.ok()?;
        entry
            .core
            .queue()
            .refresh_sync(actor, active.revision)
            .await
            .ok()
    };
    let (facts, sync) = tokio::join!(controls.facts(), sync);
    let facts = facts?;
    let (last_refresh_at, cursor) = match sync {
        Some(sync) => (
            sync.value
                .last_success_at_ms
                .and_then(Timestamp::from_unix_milliseconds),
            sync.cursor,
        ),
        None => (None, entry.committed()?),
    };
    let data = system::facts(
        controls.mode(),
        facts,
        last_refresh_at,
        entry.auth.origin.clone(),
    )?;
    Ok(Json(success(data, cursor)?))
}

async fn quit(State(entry): State<Arc<ApiState>>, _: BrowserWrite) -> Result<Response, ApiError> {
    decided(port(&entry)?.quit()).await?;
    Ok(StatusCode::ACCEPTED.into_response())
}

async fn login_start(
    State(entry): State<Arc<ApiState>>,
    _: BrowserWrite,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::LoginStartResponse>, ApiError> {
    let system = port(&entry)?;
    let input: dto::LoginStartRequest = read(&bytes)?;
    let start_at_login = decided(system.set_start_at_login(input.enabled)).await?;
    Ok(Json(success(
        dto::LoginStart { start_at_login },
        entry.committed()?,
    )?))
}

async fn uninstall(
    State(entry): State<Arc<ApiState>>,
    _: BrowserWrite,
    ApiBytes(bytes): ApiBytes,
) -> Result<Response, ApiError> {
    let system = port(&entry)?;
    let input: dto::UninstallRequest = read(&bytes)?;
    decided(system.uninstall(input.delete_data)).await?;
    Ok(StatusCode::ACCEPTED.into_response())
}

/// `GET /stopped.html`: the page shown while ReviewQ is stopped, read from the build. In the
/// installed service it carries `data-installed="on"` in place of its one `data-installed="off"`; nothing
/// else in it changes. Without the file, the answer is `404`.
pub(crate) async fn stopped_page(State(entry): State<Arc<ApiState>>) -> Response {
    let Ok(page) = tokio::fs::read_to_string(&entry.stopped_page).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let installed = entry
        .system
        .as_deref()
        .is_some_and(|system| system.mode() == SystemMode::Installed);
    let page = if installed && page.matches(INSTALLED_OFF).count() == 1 {
        page.replacen(INSTALLED_OFF, INSTALLED_ON, 1)
    } else {
        page
    };
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], page).into_response()
}

/// The service's own controls, or `Unavailable` when this listener has none.
fn port(entry: &ApiState) -> Result<&System, Error> {
    entry.system.as_deref().ok_or(Error::Unavailable)
}

/// The value of a change the port made, or its refusal as the page's `409`.
async fn decided<T>(
    change: BoxFuture<'_, Result<Result<T, SystemRefusal>, Error>>,
) -> Result<T, ApiError> {
    change
        .await?
        .map_err(|refusal| ApiError::Refused(refusal.to_string()))
}

fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidRequest)
}

/// `GET /api/v1/providers`: the lists, for the development server. No sign-in: the lists are
/// in every served page, and the development server reads them from its own process.
pub(crate) async fn lists(
    State(entry): State<Arc<ApiState>>,
) -> Result<Json<Success<ProviderLists>>, ApiError> {
    let lists = entry.core.providers()?.provider_lists().clone();
    Ok(Json(success(lists, entry.committed()?)?))
}

/// The web folder's files, with the app document in place of its `index.html`: the page with
/// the provider lists in its one empty element. A path that names the folder or that file, in
/// any spelling the file service accepts, answers `200` with the document; a path the folder
/// does not hold answers `404` with the same document; every other file is sent as it is.
pub(crate) fn web_folder(web: &Path, core: &Core) -> MethodRouter {
    let page = Page {
        file: web.join("index.html").into(),
        core: core.clone(),
    };
    let missing = get(document).with_state(page.clone());
    any_service(ServeDir::new(web).not_found_service(missing))
        .layer(middleware::from_fn_with_state(page, document_first))
}

/// Answers a read of the document itself, so the file service never sends `index.html` as the
/// build wrote it.
async fn document_first(State(page): State<Page>, request: Request, next: Next) -> Response {
    if matches!(*request.method(), Method::GET | Method::HEAD) && is_document(request.uri().path())
    {
        return document(State(page)).await;
    }
    next.run(request).await
}

/// Whether the file service would answer `path` with the web folder's `index.html`: the folder
/// itself or that file. It reads a path as the file service does: leading slashes dropped,
/// percent escapes decoded, `.` parts skipped.
fn is_document(path: &str) -> bool {
    let Ok(path) = percent_decode_str(path.trim_start_matches('/')).decode_utf8() else {
        return false;
    };
    let mut names = Path::new(&*path)
        .components()
        .filter(|part| !matches!(part, Component::CurDir));
    match (names.next(), names.next()) {
        (None, _) => true,
        (Some(Component::Normal(name)), None) => name == "index.html",
        _ => false,
    }
}

/// The page as the build wrote it, with the lists written in. It is sent as it is when the lists
/// are not installed or the empty element is not there exactly once; the browser then treats
/// the lists as missing. Without the file, the answer is `404`.
async fn document(State(page): State<Page>) -> Response {
    let Ok(text) = tokio::fs::read_to_string(&page.file).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let text = page
        .core
        .providers()
        .ok()
        .and_then(|registries| filled(&text, registries.provider_lists()))
        .unwrap_or(text);
    ([(header::CONTENT_TYPE, "text/html")], text).into_response()
}

/// `page` with `lists` as the text of its one empty element, every `<` written as `<` so
/// the text cannot end the element. `None` when the element is missing or there twice.
fn filled(page: &str, lists: &ProviderLists) -> Option<String> {
    let mut elements = page.match_indices(EMPTY_ELEMENT);
    let (start, _) = elements.next()?;
    if elements.next().is_some() {
        return None;
    }
    let json = serde_json::to_string(lists).ok()?;
    let escapes = json.matches('<').count();
    let mut text = String::with_capacity(page.len() + json.len() + escapes * 5);
    text.push_str(&page[..start]);
    text.push_str(&EMPTY_ELEMENT[..TEXT_AT]);
    for (index, part) in json.split('<').enumerate() {
        if index > 0 {
            text.push_str("\\u003c");
        }
        text.push_str(part);
    }
    text.push_str(&page[start + TEXT_AT..]);
    Some(text)
}

#[cfg(test)]
mod tests {
    use reviewq_protocol::ids::ProviderId;
    use reviewq_protocol::providers::{IssueTrackerProviderInfo, ProviderLists};

    use super::{EMPTY_ELEMENT, filled, is_document};

    fn lists() -> ProviderLists {
        ProviderLists {
            agents: Vec::new(),
            git_hosting: Vec::new(),
            issue_trackers: vec![IssueTrackerProviderInfo {
                id: ProviderId::new("tracker").unwrap(),
                name: "Tracker".into(),
                short_name: "Tracker".into(),
                summary: "Boards".into(),
                logo: "<svg><!-- a --></svg></script><script>alert(1)</script>".into(),
                fields: Vec::new(),
            }],
        }
    }

    #[test]
    fn the_lists_cannot_end_their_element() {
        let page = format!("<head>{EMPTY_ELEMENT}</head><body></body>");
        let page = filled(&page, &lists()).unwrap();
        let text = page
            .strip_prefix(r#"<head><script type="application/json" id="provider-lists">"#)
            .and_then(|rest| rest.strip_suffix("</script></head><body></body>"))
            .unwrap();
        assert!(!text.contains('<'));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(text).unwrap(),
            serde_json::to_value(lists()).unwrap()
        );
    }

    #[test]
    fn every_spelling_of_the_document_gets_the_lists() {
        for path in [
            "/",
            "//",
            "/index.html",
            "//index.html",
            "/index%2Ehtml",
            "/%69ndex.html",
            "/./index.html",
            "/index.html/",
        ] {
            assert!(is_document(path), "{path}");
        }
        for path in [
            "/stopped.html",
            "/assets/index.html",
            "/index.html/more",
            "/../index.html",
            "/%2Findex.html",
            "/index.htm",
            "/reviews/7",
        ] {
            assert!(!is_document(path), "{path}");
        }
    }

    #[test]
    fn a_page_without_exactly_one_empty_element_is_left_alone() {
        assert_eq!(filled("<head></head>", &lists()), None);
        let twice = format!("{EMPTY_ELEMENT}{EMPTY_ELEMENT}");
        assert_eq!(filled(&twice, &lists()), None);
    }
}
