use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_protocol::api::reports::ReportReference;
use reviewq_protocol::api::reports::table::ReportTableResponse;
use reviewq_protocol::ids::RunId;
use serde::Deserialize;

use crate::entry::error::{ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in crate::entry) struct TableQuery {
    sha256: String,
    #[serde(default)]
    byte_offset: u64,
}

pub(in crate::entry) async fn read(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, receipt)): Path<(String, String)>,
    Query(query): Query<TableQuery>,
) -> Result<Json<ReportTableResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let run: RunId = parse(&run)?;
    let reference = ReportReference {
        receipt_id: parse(&receipt)?,
        sha256: parse(&query.sha256)?,
    };
    let stored = entry
        .core
        .reports()
        .read_table(actor, run, reference, query.byte_offset)
        .await?;
    Ok(Json(success(stored.value, stored.cursor)?))
}
