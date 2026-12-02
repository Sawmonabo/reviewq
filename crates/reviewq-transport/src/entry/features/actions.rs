mod native;

pub(super) use native::{MAX_DECLARE_BODY_BYTES, declare, reconcile};

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::actions as dto;
use reviewq_protocol::reply::Success;

use crate::entry::error::ApiPath as Path;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

pub(super) async fn current(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path(run): Path<String>,
) -> Result<Json<Success<Option<dto::PublicationAction>>>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let stored = entry.core.actions().current(actor, parse(&run)?).await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
