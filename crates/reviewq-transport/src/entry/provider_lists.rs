//! The two ways the browser is told about every provider: inside the app document, which every
//! tab reads first, and `GET /api/v1/providers`, which the development server reads to fill its
//! own copy of the document.

use std::path::{Component, Path};
use std::sync::Arc;

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, any_service, get};
use percent_encoding::percent_decode_str;
use reviewq_core::Core;
use reviewq_protocol::providers::ProviderLists;
use reviewq_protocol::reply::Success;
use tower_http::services::ServeDir;

use super::pages::success;
use super::{ApiError, Entry};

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

/// `GET /api/v1/providers`: the lists, for the development server. No sign-in: the lists are
/// in every served page, and the development server reads them from its own process.
pub(super) async fn lists(
    State(entry): State<Arc<Entry>>,
) -> Result<Json<Success<ProviderLists>>, ApiError> {
    let lists = entry.core.providers()?.provider_lists().clone();
    Ok(Json(success(lists, entry.committed()?)?))
}

/// The web folder's files, with the app document in place of its `index.html`: the page with
/// the provider lists in its one empty element. A path that names the folder or that file, in
/// any spelling the file service accepts, answers `200` with the document; a path the folder
/// does not hold answers `404` with the same document; every other file is sent as it is.
pub(super) fn web_folder(web: &Path, core: &Core) -> MethodRouter {
    let page = Page {
        file: web.join("index.html").into(),
        core: core.clone(),
    };
    let missing = get(serve).with_state(page.clone());
    any_service(ServeDir::new(web).not_found_service(missing))
        .layer(middleware::from_fn_with_state(page, document_first))
}

/// Answers a read of the document itself, so the file service never sends `index.html` as the
/// build wrote it.
async fn document_first(State(page): State<Page>, request: Request, next: Next) -> Response {
    if matches!(*request.method(), Method::GET | Method::HEAD) && is_document(request.uri().path())
    {
        return serve(State(page)).await;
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
async fn serve(State(page): State<Page>) -> Response {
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
