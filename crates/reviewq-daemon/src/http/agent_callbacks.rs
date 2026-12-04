//! Every registered agent's routes, mounted once under `/api/v1`. The service checks a route's
//! access and body limit before its handler runs, writes `Success` around the handler's JSON
//! text with the event cursor read after it returns, and writes an error as the one failure
//! reply. It names no agent.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::HeaderMap;
use axum::routing::{MethodFilter, MethodRouter, on};
use axum::{Json, Router};
use reviewq_core::error::{ProblemKind, ProviderProblem};
use reviewq_core::providers::agents::routes::{
    Method, Route, RouteAccess, RouteHandler, RouteRequest,
};
use reviewq_core::{Core, Error};
use reviewq_protocol::control::ControlRoute;
use reviewq_protocol::reply::Success;
use serde_json::value::RawValue;
use tokio::time::Instant;

use super::ApiState;
use super::auth::{Bridge, Verified};
use super::error::ApiError;
use super::extract::ApiBytes;
use super::reply::success;

/// The body every route accepts at most, unless its own limit is larger.
const DEFAULT_BODY_LIMIT: usize = 64 * 1024;

/// Each registered agent's routes, in the registry's order, and the declarations of those the
/// signed control check admits. Fails, naming the agent, when a path is declared twice.
pub(super) fn routes(core: &Core) -> Result<(Router<Arc<ApiState>>, Vec<ControlRoute>), Error> {
    let mut paths = HashSet::new();
    let mut router = Router::new();
    let mut controlled = Vec::new();
    for agent in core.providers()?.agents().iter() {
        for route in agent.provider.routes() {
            if !paths.insert(route.path) {
                return Err(Error::Provider(ProviderProblem {
                    provider: agent.id.clone(),
                    kind: ProblemKind::Unusable,
                    message: Cow::Borrowed("The agent declares a route another agent declares."),
                    retry_after: None,
                }));
            }
            if let RouteAccess::Control { reply_limit } = route.access {
                controlled.push(ControlRoute {
                    method: route.method.as_str(),
                    path: route.path,
                    body_limit: route.body_limit,
                    reply_limit,
                });
            }
            router = router.route(route.path, mount(route));
        }
    }
    Ok((router, controlled))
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
                answer(
                    entry,
                    bridge.arrived,
                    headers,
                    body,
                    body_limit,
                    handler.clone(),
                )
            },
        ),
        RouteAccess::Control { .. } => on(
            filter,
            move |State(entry): State<Arc<ApiState>>,
                  _: Verified,
                  headers: HeaderMap,
                  ApiBytes(body): ApiBytes| {
                answer(
                    entry,
                    Instant::now(),
                    headers,
                    body,
                    body_limit,
                    handler.clone(),
                )
            },
        ),
    };
    mounted.layer(DefaultBodyLimit::max(body_limit.max(DEFAULT_BODY_LIMIT)))
}

/// A route its access check admitted, the request having arrived at `arrived`: the request's
/// body is refused past `limit` before `handler` runs. The signing layer signs the reply of
/// a control route.
async fn answer(
    entry: Arc<ApiState>,
    arrived: Instant,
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
            arrived,
        })
        .await?;
    Ok(Json(success(data, entry.committed()?)?))
}
