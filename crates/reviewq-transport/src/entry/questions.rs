use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_core::Error;
use reviewq_core::sessions::Submission;
use reviewq_protocol::api::sessions::questions as dto;
use serde::Deserialize;

use super::error::{ApiBytes, ApiPath as Path, ApiQuery as Query};
use super::pages::{parse, success};
use super::{ApiError, Entry};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Address {
    request_id: Option<String>,
}

pub(super) async fn list(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
    Query(query): Query<Address>,
) -> Result<Json<dto::FormsResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, false)?;
    let forms = entry
        .core
        .sessions()
        .questions(
            actor,
            parse(&run)?,
            parse(&session)?,
            query.request_id,
            &entry.transcripts,
            entry.sends_allowed,
        )
        .await?;
    Ok(Json(success(forms.value, forms.cursor)?))
}

pub(super) async fn answer(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session, request)): Path<(String, String, String)>,
    ApiBytes(bytes): ApiBytes,
) -> Result<Json<dto::AnswerResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let input = serde_json::from_slice::<dto::Answer>(&bytes).map_err(|_| Error::InvalidRequest)?;
    let (run, session) = (parse(&run)?, parse(&session)?);
    let submission = Submission {
        request,
        id: parse(input.submission_id.as_str())?,
        answers: input.answers,
        address: Some((
            parse(input.turn_id.as_str())?,
            parse(input.item_id.as_str())?,
        )),
    };
    let form = entry
        .core
        .sessions()
        .answer_question(
            actor,
            run,
            session,
            submission,
            &entry.transcripts,
            entry.sends_allowed,
        )
        .await?;
    Ok(Json(success(form.value, form.cursor)?))
}
