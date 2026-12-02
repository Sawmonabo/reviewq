use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::transcripts::ContentRequest;
use reviewq_protocol::api::transcripts::TranscriptContentResponse;
use serde::Deserialize;

use super::Entry;
use crate::entry::diagrams::{self, Owner};
use crate::entry::error::{ApiError, ApiPath as Path, ApiQuery as Query};
use crate::entry::pages::parse;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::entry) struct ContentQuery {
    #[serde(rename = "ref")]
    reference: String,
    cursor: Option<String>,
}

impl From<ContentQuery> for ContentRequest {
    fn from(query: ContentQuery) -> Self {
        Self {
            reference: query.reference,
            cursor: query.cursor,
        }
    }
}

pub(in crate::entry) async fn content(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(input): Query<ContentQuery>,
) -> Result<Json<TranscriptContentResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let source = input.reference.clone();
    let mut result = entry
        .core
        .transcripts()
        .content(
            &entry.transcripts,
            actor.clone(),
            parse(&run)?,
            parse(&session)?,
            input.into(),
            64 * 1024,
        )
        .await?;
    if result.data.complete && result.data.offset.get() == 0 && !result.data.reset {
        result.data.display = diagrams::observe(
            &entry,
            &actor,
            Owner::Native {
                run,
                session,
                source,
                window: None,
            },
            result.data.text.as_str(),
            diagrams::client_font(&headers).as_ref(),
        );
    }
    Ok(Json(result))
}
