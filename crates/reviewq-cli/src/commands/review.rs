//! `reviewq review`: records a local decision at the exact listed merge-request head.

use std::path::Path;

use clap::ValueEnum;
use reviewq_protocol::api::decisions as dto;
use reviewq_protocol::api::queue::LookupState;
use reviewq_protocol::control::REVIEW;
use reviewq_protocol::ids::{GitSha, PageCursor, SubmissionId};
use reviewq_protocol::reply::Success;
use reviewq_utils::text::with_full_stop;
use serde::Deserialize;

use crate::client;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// What the control route's reply says of a lookup of the target ticket that has not finished.
#[derive(Deserialize)]
struct Answer {
    state: Option<LookupState>,
    cursor: Option<PageCursor>,
}

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub(crate) enum Disposition {
    Reviewed,
    WaitingAuthor,
    NeedsReview,
}

impl From<Disposition> for dto::Disposition {
    fn from(value: Disposition) -> Self {
        match value {
            Disposition::Reviewed => Self::Reviewed,
            Disposition::WaitingAuthor => Self::WaitingAuthor,
            Disposition::NeedsReview => Self::NeedsReview,
        }
    }
}

pub(crate) async fn review(
    data_dir: &Path,
    target: String,
    sha: GitSha,
    disposition: Disposition,
    submission: Option<SubmissionId>,
) -> Result<(), Failure> {
    let submission = match submission {
        Some(value) => value,
        None => uuid::Uuid::new_v4().to_string().parse()?,
    };
    let mut request = dto::TerminalDecision {
        target,
        source_sha: GitSha::new(sha.as_str()).map_err(|_| "Invalid Git SHA.")?,
        disposition: disposition.into(),
        submission_id: SubmissionId::new(submission.as_str())
            .map_err(|_| "Invalid submission ID.")?,
        cursor: None,
    };
    loop {
        let body = serde_json::to_vec(&request)?;
        let reply = client::reply(data_dir, REVIEW, &body)
            .await
            .map_err(|error| {
                format!(
                    "{} Decision submission ID {submission}.",
                    with_full_stop(&error.to_string())
                )
            })?;
        // A lookup of the target ticket that has not finished goes on from its cursor.
        match serde_json::from_slice::<Success<Answer>>(&reply) {
            Ok(Success {
                data:
                    Answer {
                        state: Some(LookupState::Unfinished),
                        cursor: Some(cursor),
                    },
                ..
            }) => request.cursor = Some(cursor),
            _ => {
                println!("{}", String::from_utf8(reply)?);
                return Ok(());
            }
        }
    }
}
