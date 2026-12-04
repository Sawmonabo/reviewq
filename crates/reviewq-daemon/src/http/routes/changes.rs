//! The changes routes: each reads its request, asks core's changes pages and writes the reply.

use std::io::{self, BufWriter, Write};
use std::sync::Arc;

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use reviewq_core::Error;
use reviewq_core::changes::{
    ApprovalQuery, ChangeQuery, DestinationQuery, DiscussionQuery, NoteSearchQuery, PathQuery,
    SearchQuery, SourceQuery,
};
use reviewq_protocol::api::changes::notes::{
    DiscussionDestinationResponse, DiscussionSearchResponse,
};
use reviewq_protocol::api::changes::{self as dto, PatchSearchResponse};
use reviewq_protocol::ids::PatchETag;
use tokio::sync::mpsc;

use crate::http::ApiState;
use crate::http::error::ApiError;
use crate::http::extract::{ApiPath as Path, ApiQuery as Query, BrowserRead};

pub(crate) mod patch;

/// How much of a streamed reply is sent at a time.
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

/// The parts of a reply on their way to the connection.
struct Parts(mpsc::Sender<Result<Bytes, Error>>);

impl Write for Parts {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(bytes)))
            .map_err(|_| io::Error::other("The connection closed."))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) async fn revision(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
) -> Result<Json<dto::CurrentPatchRevisionResponse>, ApiError> {
    Ok(Json(entry.core.changes().revision(actor, &review).await?))
}

pub(crate) async fn files(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<ChangeQuery>,
) -> Result<Json<dto::PatchFileIndexResponse>, ApiError> {
    Ok(Json(
        entry.core.changes().files(actor, &review, query).await?,
    ))
}

pub(crate) async fn selected(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<ChangeQuery>,
) -> Result<Json<dto::SelectedPatchResponse>, ApiError> {
    Ok(Json(
        entry.core.changes().selected(actor, &review, query).await?,
    ))
}

pub(crate) async fn paths(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<PathQuery>,
) -> Result<Json<dto::PatchPathsResponse>, ApiError> {
    Ok(Json(
        entry.core.changes().paths(actor, &review, query).await?,
    ))
}

pub(crate) async fn source(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<SourceQuery>,
) -> Result<Response, ApiError> {
    let mut matches = headers.get_all(header::IF_MATCH).iter();
    let if_match = matches
        .next()
        .and_then(|value| value.to_str().ok())
        .filter(|_| matches.next().is_none())
        .and_then(|value| PatchETag::new(value).ok());
    let (bytes, etag) = entry
        .core
        .changes()
        .patch_source(actor, &review, query, if_match)
        .await?;
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(|_| Error::Internal)?,
    );
    Ok(response)
}

pub(crate) async fn search(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<PatchSearchResponse>, ApiError> {
    Ok(Json(
        entry.core.changes().search(actor, &review, query).await?,
    ))
}

pub(crate) async fn discussions(
    State(entry): State<Arc<ApiState>>,
    headers: HeaderMap,
    Path(review): Path<String>,
    Query(query): Query<DiscussionQuery>,
) -> Result<Json<dto::PatchDiscussionsResponse>, ApiError> {
    query.check()?;
    let actor = entry.auth.browser_actor(&headers, false)?;
    let with_text = headers
        .get("x-reviewq-discussion-text")
        .is_some_and(|value| value.as_bytes() == b"1");
    Ok(Json(
        entry
            .core
            .changes()
            .discussions(actor, &review, query, with_text)
            .await?,
    ))
}

pub(crate) async fn search_notes(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<NoteSearchQuery>,
) -> Result<Json<DiscussionSearchResponse>, ApiError> {
    Ok(Json(
        entry
            .core
            .changes()
            .search_notes(actor, &review, query)
            .await?,
    ))
}

pub(crate) async fn note_destination(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<DestinationQuery>,
) -> Result<Json<DiscussionDestinationResponse>, ApiError> {
    Ok(Json(
        entry
            .core
            .changes()
            .note_destination(actor, &review, query)
            .await?,
    ))
}

/// The approvals reply, written as its lists are read: the reply is never held whole.
pub(crate) async fn approvals(
    State(entry): State<Arc<ApiState>>,
    BrowserRead(actor): BrowserRead,
    Path(review): Path<String>,
    Query(query): Query<ApprovalQuery>,
) -> Result<Response, ApiError> {
    let reply = entry
        .core
        .changes()
        .approvals(actor, &review, query)
        .await?;
    let (sender, receiver) = mpsc::channel(1);
    tokio::task::spawn_blocking(move || {
        let mut writer = BufWriter::with_capacity(STREAM_CHUNK_BYTES, Parts(sender.clone()));
        if serde_json::to_writer(&mut writer, &reply).is_err() || writer.flush().is_err() {
            // The reply is cut off, so the browser sees a failed read, not a short list.
            let _ = sender.blocking_send(Err(Error::Internal));
        }
    });
    let parts = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver.recv().await.map(|part| (part, receiver))
    });
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        Body::from_stream(parts),
    )
        .into_response())
}
