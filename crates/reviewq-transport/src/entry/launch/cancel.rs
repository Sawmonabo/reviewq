//! Cancelling a dashboard launch that still waits in line, before anything of it reached the
//! host.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use reviewq_app::access::AppError;
use reviewq_domain::identity::{ReviewId, SubmissionId};
use reviewq_protocol::launch as dto;
use reviewq_protocol::{ReviewIdDto, SubmissionIdDto};

use crate::entry::error::ApiPath as Path;
use crate::entry::pages::{parse, success};
use crate::entry::{ApiError, Entry};

/// Withdraws the launch `submission` of `review` while it waits for a slot, or waits out a
/// passing failure: it leaves the line and the saved line, and a later start of the same
/// submission is refused. One that holds a slot, was claimed or ended is `conflict`, which its
/// receipt explains; one never seen is `not_found`.
pub(in crate::entry) async fn cancel(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((review, submission)): Path<(String, String)>,
) -> Result<Json<dto::CancelResponse>, ApiError> {
    let actor = entry.auth.browser_actor(&headers, true)?;
    let (review, submission): (ReviewId, SubmissionId) = (parse(&review)?, parse(&submission)?);
    entry
        .launches
        .withdraw(entry.store.as_ref(), &actor, &review, &submission)
        .await?;
    let cancelled = dto::Cancelled {
        review_id: ReviewIdDto::new(review.as_str()).ok_or(AppError::Internal)?,
        submission_id: SubmissionIdDto::new(submission.as_str()).ok_or(AppError::Internal)?,
    };
    Ok(Json(success(cancelled, *entry.commits.borrow())?))
}
