use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::transcripts::search::{
    TranscriptSearchDestinationResponse, TranscriptSearchResponse,
};
use reviewq_protocol::ids::{RunId, SessionKey};
use serde::Deserialize;

use super::Entry;
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SearchQuery {
    q: String,
    cursor: Option<String>,
    #[serde(default)]
    reverse: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocateQuery {
    hit: String,
}

pub(super) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<SearchQuery>,
) -> Result<Json<TranscriptSearchResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let (page, watermark) = entry
        .core
        .transcripts()
        .search(
            &entry.transcripts,
            actor,
            (parse(&run)?, parse(&session)?),
            &input.q,
            input.cursor.as_deref(),
            input.reverse,
        )
        .await?;
    Ok(Json(success(page, watermark)?))
}

pub(super) async fn locate(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<LocateQuery>,
) -> Result<Json<TranscriptSearchDestinationResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let destination = entry
        .core
        .transcripts()
        .locate(&entry.transcripts, actor, (run, session), &input.hit)
        .await?;
    Ok(Json(destination))
}
