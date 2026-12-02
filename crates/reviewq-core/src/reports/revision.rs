//! Outcomes an authored revision records for findings of the parent version.

use reviewq_protocol::api::reports::FindingConclusion;
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::ids::numbers::RecordRevision;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FindingEdit {
    pub finding_id: String,
    /// The revision of the finding's record the outcome was taken from.
    pub record_revision: RecordRevision,
    pub conclusion: FindingConclusion,
    pub reason: String,
    /// The exact reviewed revision, or `None` when the revision is unknown.
    pub checked_sha: Option<GitSha>,
    pub discussion_ids: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReportEdits {
    pub findings: Vec<FindingEdit>,
}

impl ReportEdits {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }
}
