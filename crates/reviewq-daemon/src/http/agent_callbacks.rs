//! Every registered agent's routes, mounted once under `/api/v1`. The service checks a route's
//! access and body limit before its handler runs, writes `Success` around the handler's JSON
//! text with the event cursor read after it returns, and writes an error as the one failure
//! reply. It names no agent.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{MethodFilter, MethodRouter, on};
use axum::{Json, Router};
use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_core::providers::agents::routes::{
    Method, Route, RouteAccess, RouteHandler, RouteRequest,
};
use reviewq_core::{Core, Error};
use reviewq_protocol::reply::Success;
use serde_json::value::RawValue;
use tokio::time::Instant;

use super::ApiState;
use super::auth::{Bridge, signed};
use super::error::ApiError;
use super::extract::ApiBytes;
use super::reply::success;

/// The body every route accepts at most, unless its own limit is larger.
const DEFAULT_BODY_LIMIT: usize = 64 * 1024;

/// Each registered agent's routes, in the registry's order. Fails, naming the agent, when a
/// path is declared twice.
pub(super) fn routes(core: &Core) -> Result<Router<Arc<ApiState>>, Error> {
    let mut paths = HashSet::new();
    let mut router = Router::new();
    for agent in core.providers()?.agents().iter() {
        for route in agent.provider.routes() {
            if !paths.insert(route.path) {
                return Err(Error::Provider(ProviderProblem {
                    provider: agent.provider.descriptor().id,
                    kind: ProblemKind::Unusable,
                    message: Cow::Borrowed("The agent declares a route another agent declares."),
                    retry_after: None,
                }));
            }
            router = router.route(route.path, mount(route));
        }
    }
    Ok(router)
}

/// One route, with its access check, its body limits and its reply.
fn mount(route: Route) -> MethodRouter<Arc<ApiState>> {
    let Route {
        method,
        body_limit,
        access,
        handler,
        ..
    } = route;
    let filter = match method {
        Method::Get => MethodFilter::GET,
        Method::Post => MethodFilter::POST,
    };
    let mounted = match access {
        RouteAccess::Bridge => on(
            filter,
            move |State(entry): State<Arc<ApiState>>,
                  bridge: Bridge,
                  headers: HeaderMap,
                  ApiBytes(body): ApiBytes| {
                bridged(entry, bridge, headers, body, body_limit, handler.clone())
            },
        ),
        RouteAccess::Control => on(
            filter,
            move |State(entry): State<Arc<ApiState>>,
                  OriginalUri(uri): OriginalUri,
                  headers: HeaderMap,
                  ApiBytes(body): ApiBytes| {
                let handler = handler.clone();
                async move {
                    let target = uri.path_and_query().ok_or(Error::InvalidRequest)?.as_str();
                    controlled(&entry, target, method, headers, body, body_limit, handler).await
                }
            },
        ),
    };
    mounted.layer(DefaultBodyLimit::max(body_limit.max(DEFAULT_BODY_LIMIT)))
}

/// A route the bridge credential admits: the request's body is refused past `limit` before
/// `handler` runs.
async fn bridged(
    entry: Arc<ApiState>,
    bridge: Bridge,
    headers: HeaderMap,
    body: Bytes,
    limit: usize,
    handler: Arc<dyn RouteHandler>,
) -> Result<Json<Success<Box<RawValue>>>, ApiError> {
    if body.len() > limit {
        return Err(Error::InvalidRequest.into());
    }
    let data = handler
        .handle(RouteRequest {
            headers,
            body,
            arrived: bridge.arrived,
        })
        .await?;
    Ok(Json(success(data, entry.committed()?)?))
}

/// A route the signed control check admits, over its own method, the path and query `target`
/// and the body; the reply is signed whatever it is.
async fn controlled(
    entry: &ApiState,
    target: &str,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
    limit: usize,
    handler: Arc<dyn RouteHandler>,
) -> Result<Response, ApiError> {
    let arrived = Instant::now();
    let proof = entry
        .auth
        .control(method.as_str(), target, &headers, &body)?;
    let result = async {
        if body.len() > limit {
            return Err(Error::InvalidRequest);
        }
        let data = handler
            .handle(RouteRequest {
                headers,
                body,
                arrived,
            })
            .await?;
        success(data, entry.committed()?)
    }
    .await;
    signed(entry, &proof, StatusCode::OK, result)
}
