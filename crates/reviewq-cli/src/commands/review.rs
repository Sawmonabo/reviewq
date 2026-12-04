//! `reviewq review`: records a local decision at the exact listed merge-request head.

use std::path::Path;

use clap::ValueEnum;
use reviewq_protocol::api::decisions as dto;
use reviewq_protocol::control::REVIEW;
use reviewq_protocol::ids::{GitSha, SubmissionId};
use reviewq_utils::text::with_full_stop;

use crate::client;

type Failure = Box<dyn std::error::Error + Send + Sync>;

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
    let body = serde_json::to_vec(&dto::TerminalDecision {
        target,
        source_sha: GitSha::new(sha.as_str()).map_err(|_| "Invalid Git SHA.")?,
        disposition: disposition.into(),
        submission_id: SubmissionId::new(submission.as_str())
            .map_err(|_| "Invalid submission ID.")?,
    })?;
    client::request(data_dir, REVIEW, [body])
        .await
        .map_err(|error| {
            format!(
                "{} Decision submission ID {submission}.",
                with_full_stop(&error.to_string())
            )
            .into()
        })
}
