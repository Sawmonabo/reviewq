//! The frozen manifest of an executing follow-up batch, and the checks a published version's
//! assessments pass before the batch completes.

use std::collections::{BTreeMap, BTreeSet};

use reviewq_protocol::api::reports::{DiscussionAssessment, FindingConclusion};
use reviewq_protocol::ids::FindingId;
use reviewq_protocol::tools::field_errors::FieldError;
use rusqlite::{Connection, params};

use crate::Error;
use crate::reports::findings::retires_finding;
use crate::reports::{FindingEdit, ReportEdits};
use crate::sqlite::followups::work::FrozenManifest;

/// The finding IDs one "Include" error names before counting the rest.
const MAX_NAMED_IDS: usize = 20;

/// The private manifest frozen when the batch started.
pub(crate) fn frozen(db: &Connection, batch: &str) -> Result<FrozenManifest, Error> {
    let source: String = db.query_row(
        "SELECT private_manifest FROM followup_batches WHERE batch_id=?1",
        [batch],
        |row| row.get(0),
    )?;
    serde_json::from_str(&source).map_err(|_| Error::Internal)
}

/// Marks a batch's result read by one viewer, at `time` the first time. Whether this was the
/// first time.
pub(crate) fn mark_result_read(
    db: &Connection,
    viewer: &[u8; 32],
    review: &str,
    batch: &str,
    time: i64,
) -> Result<bool, Error> {
    let changed = db
        .prepare_cached(
            "INSERT INTO followup_result_reads(viewer_key, review_id, batch_id, viewed_at_ms)
             VALUES(?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
        )?
        .execute(params![viewer.as_slice(), review, batch, time])?;
    Ok(changed != 0)
}

/// The finding IDs each batch discussion tracks, across its observations.
fn tracked(manifest: &FrozenManifest) -> BTreeMap<&str, BTreeSet<&str>> {
    let mut tracked = BTreeMap::<&str, BTreeSet<&str>>::new();
    for item in &manifest.observations {
        tracked
            .entry(&item.discussion_id)
            .or_default()
            .extend(item.finding_ids.iter().map(String::as_str));
    }
    tracked
}

/// One assessment per batch discussion, each covering the finding IDs its discussion tracks.
pub(crate) fn assessment_errors(
    manifest: &FrozenManifest,
    declared: &[DiscussionAssessment],
) -> Vec<FieldError> {
    let expected = tracked(manifest);
    let mut assessed = BTreeSet::new();
    let mut errors = Vec::new();
    for (index, assessment) in declared.iter().enumerate() {
        let discussion = assessment.discussion_id.as_str();
        let path = format!("/assessments/{index}");
        let Some(ids) = expected.get(discussion) else {
            errors.push(FieldError::new(
                format!("{path}/discussionId"),
                format!("{discussion} is not a discussion of the selected-thread batch."),
            ));
            continue;
        };
        if !assessed.insert(discussion) {
            errors.push(FieldError::new(
                format!("{path}/discussionId"),
                "ID is already used in this collection.",
            ));
            continue;
        }
        // A finding ID has one spelling, so comparing parsed IDs compares the text.
        let missing: Vec<&str> = ids
            .iter()
            .copied()
            .filter(|id| {
                !id.parse::<FindingId>()
                    .is_ok_and(|id| assessment.finding_ids.contains(&id))
            })
            .collect();
        if !missing.is_empty() {
            // Name a bounded number of IDs so one error stays small.
            let more = missing.len().saturating_sub(MAX_NAMED_IDS);
            let mut named = missing[..missing.len().min(MAX_NAMED_IDS)].join(", ");
            if more > 0 {
                named.push_str(&format!(" and {more} more"));
            }
            errors.push(FieldError::new(
                format!("{path}/findingIds"),
                format!("Include {named} for discussion {discussion}."),
            ));
        }
    }
    for discussion in expected.keys() {
        if !assessed.contains(discussion) {
            errors.push(FieldError::new(
                "/assessments",
                format!("Add an assessment for discussion {discussion}."),
            ));
        }
    }
    errors
}

/// Each outcome's discussion links name batch discussions that track its finding, and each
/// linked discussion's assessment covers the finding. An outcome without links is linked to
/// every batch discussion that tracks its finding. Each assessment must also agree with the
/// findings this version retires; see [`conclusion_errors`].
pub(crate) fn edit_errors(
    db: &Connection,
    run: &str,
    manifest: &FrozenManifest,
    edits: &ReportEdits,
    assessments: &[DiscussionAssessment],
) -> Result<Vec<FieldError>, Error> {
    let tracked = tracked(manifest);
    let tracks = |discussion: &str, finding: &str| {
        tracked
            .get(discussion)
            .is_some_and(|ids| ids.contains(finding))
    };
    let mut existing = db.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM report_findings WHERE run_id=?1 AND receipt_id=?2 AND finding=?3)",
    )?;
    let mut errors = Vec::new();
    let mut findings = BTreeSet::new();
    for edit in &edits.findings {
        let finding = edit.finding_id.as_str();
        // A label that is not a finding ID names no published finding.
        let id = finding.parse::<FindingId>().ok();
        let known = match id {
            Some(id) => existing.query_row(
                params![run, manifest.report_receipt_id, id.number()],
                |row| row.get(0),
            )?,
            None => false,
        };
        if known {
            findings.insert(finding);
        }
        for discussion in linked(&tracked, edit) {
            let covered = assessments.iter().any(|assessment| {
                assessment.discussion_id.as_str() == discussion
                    && id.is_some_and(|id| assessment.finding_ids.contains(&id))
            });
            let message = if !tracked.contains_key(discussion) {
                format!(
                    "The outcome of {finding} links {discussion}, which is not a discussion of the selected-thread batch. Assess {finding} again without it."
                )
            } else if known && !tracks(discussion, finding) {
                format!(
                    "The outcome of {finding} links discussion {discussion}, which does not track {finding}. Assess {finding} again without it."
                )
            } else if !covered {
                format!(
                    "The assessment of discussion {discussion} must list {finding} in findingIds."
                )
            } else {
                continue;
            };
            errors.push(FieldError::new("/assessments", message));
        }
    }
    errors.extend(conclusion_errors(&tracked, edits, &findings, assessments));
    Ok(errors)
}

/// The discussions an outcome concerns: its explicit links, or else every batch discussion
/// that tracks its finding.
fn linked<'a>(
    tracked: &BTreeMap<&'a str, BTreeSet<&str>>,
    edit: &'a FindingEdit,
) -> BTreeSet<&'a str> {
    if edit.discussion_ids.is_empty() {
        tracked
            .iter()
            .filter(|(_, ids)| ids.contains(edit.finding_id.as_str()))
            .map(|(discussion, _)| *discussion)
            .collect()
    } else {
        edit.discussion_ids.iter().map(String::as_str).collect()
    }
}

/// A discussion's assessment agrees with the findings this version retires: retiring when
/// the version retires every finding the discussion tracks, and retiring or
/// `partly_addressed` when it retires only some of them. Only an outcome for one of
/// `findings`, the frozen version's findings, retires one; restating the outcome of a
/// finding an earlier version retired does not. Acceptance requires the frozen version to
/// be the run's head.
fn conclusion_errors(
    tracked: &BTreeMap<&str, BTreeSet<&str>>,
    edits: &ReportEdits,
    findings: &BTreeSet<&str>,
    assessments: &[DiscussionAssessment],
) -> Vec<FieldError> {
    let retired: BTreeSet<&str> = edits
        .findings
        .iter()
        .filter(|edit| {
            retires_finding(edit.conclusion) && findings.contains(edit.finding_id.as_str())
        })
        .map(|edit| edit.finding_id.as_str())
        .collect();
    let mut errors = Vec::new();
    for (index, assessment) in assessments.iter().enumerate() {
        let discussion = assessment.discussion_id.as_str();
        let Some(ids) = tracked.get(discussion) else {
            continue;
        };
        if ids.is_disjoint(&retired) {
            continue;
        }
        let conclusion = assessment.conclusion;
        let message = if ids.is_subset(&retired) {
            if retires_finding(conclusion) {
                continue;
            }
            format!(
                "This version retires every finding discussion {discussion} tracks, so use fixed, clarified_withdrawn or superseded."
            )
        } else {
            if retires_finding(conclusion) || conclusion == FindingConclusion::PartlyAddressed {
                continue;
            }
            format!(
                "This version retires some of the findings discussion {discussion} tracks, so use partly_addressed, fixed, clarified_withdrawn or superseded."
            )
        };
        errors.push(FieldError::new(
            format!("/assessments/{index}/conclusion"),
            message,
        ));
    }
    errors
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use reviewq_protocol::api::followups::NextAction;
    use reviewq_protocol::api::reports::{DiscussionAssessment, FindingConclusion};
    use reviewq_protocol::ids::numbers::RecordRevision;
    use reviewq_protocol::ids::{DiscussionId, FindingId};

    use crate::reports::{FindingEdit, ReportEdits};

    use super::conclusion_errors;

    #[test]
    fn a_thread_retires_one_of_its_two_findings_as_partly_addressed() {
        let tracked = BTreeMap::from([("D1", BTreeSet::from(["F-01", "F-02"]))]);
        let fixed = || ReportEdits {
            findings: vec![FindingEdit {
                finding_id: "F-01".into(),
                record_revision: RecordRevision::FIRST,
                conclusion: FindingConclusion::Fixed,
                reason: "The retry is bounded.".into(),
                checked_sha: None,
                discussion_ids: Vec::new(),
            }],
        };
        let assessment = |conclusion| {
            vec![DiscussionAssessment {
                discussion_id: DiscussionId::new("D1").unwrap(),
                conclusion,
                reason: "F-01 is fixed; F-02 is still present.".into(),
                finding_ids: vec![FindingId::new(1).unwrap(), FindingId::new(2).unwrap()],
                next_action: NextAction::WaitingAuthor,
            }]
        };
        let known = BTreeSet::from(["F-01", "F-02"]);
        let partly = assessment(FindingConclusion::PartlyAddressed);
        assert!(conclusion_errors(&tracked, &fixed(), &known, &partly).is_empty());
        let present = assessment(FindingConclusion::StillPresent);
        let errors = conclusion_errors(&tracked, &fixed(), &known, &present);
        assert_eq!(
            errors
                .iter()
                .map(|error| error.path.as_str())
                .collect::<Vec<_>>(),
            ["/assessments/0/conclusion"]
        );
        let mut both = fixed();
        both.findings.push(FindingEdit {
            finding_id: "F-02".into(),
            ..both.findings[0].clone()
        });
        let partly = assessment(FindingConclusion::PartlyAddressed);
        assert_eq!(conclusion_errors(&tracked, &both, &known, &partly).len(), 1);
        // F-01 is not a finding of the frozen version, as when an earlier version retired it,
        // so restating it as fixed retires nothing and F-02 stays present.
        let mut restated = fixed();
        restated.findings.push(FindingEdit {
            finding_id: "F-02".into(),
            conclusion: FindingConclusion::StillPresent,
            ..restated.findings[0].clone()
        });
        let known = BTreeSet::from(["F-02"]);
        assert!(conclusion_errors(&tracked, &restated, &known, &present).is_empty());
    }
}
