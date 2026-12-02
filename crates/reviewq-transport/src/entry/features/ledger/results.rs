//! The app's ledger results mapped field by field to the tools' result DTOs.

use reviewq_app::access::AppError;
use reviewq_app::ledger::passes::owed;
use reviewq_app::ledger::{
    Author, FindingLine, FindingRecord, HoldReceipt, LedgerEntries, LedgerPage, NoteKey, NoteLine,
    NoteRecord, OpenPass, RecordReceipt, SubmitReceipt, default_category,
};
use reviewq_protocol::api::reports as report_dto;
use reviewq_protocol::api::reports::{NoteSection, PassKind, PassState};
use reviewq_protocol::ids::provider::NoteId;
use reviewq_protocol::ids::{DiscussionId, ResourceId};
use reviewq_protocol::tools::reviewing::results::{
    FindingReceipt, HeldReceipt, LedgerPass, LedgerRecords, LedgerSummary, NoteReceipt,
    RecordedOutcome,
};

use super::{LedgerResult, cursor};
use crate::entry::ServiceEndpoint;
use crate::entry::features::followups::project_result_kind;
use crate::entry::features::reports::{project_basis, project_location};

/// The result of an accepted, equal or replayed record write.
pub(super) fn receipt(receipt: RecordReceipt) -> Result<LedgerResult, AppError> {
    Ok(match receipt {
        RecordReceipt::Finding {
            id,
            revision,
            unpublished,
        } => LedgerResult::Finding(FindingReceipt {
            id,
            revision: revision.get(),
            unpublished: u64::from(unpublished),
        }),
        RecordReceipt::Note {
            key,
            revision,
            unpublished,
        } => {
            let (section, title) = note_key(key);
            LedgerResult::Note(NoteReceipt {
                section,
                title,
                revision: revision.get(),
                unpublished: u64::from(unpublished),
            })
        }
    })
}

/// One `read_draft` page: the short list with the current version and the open pass, or
/// whole records. A further page carries a signed cursor.
pub(super) fn page(
    endpoint: &ServiceEndpoint,
    page: LedgerPage,
) -> Result<reviewq_protocol::tools::reviewing::results::LedgerPage, AppError> {
    let cursor = page
        .next
        .map(|next| cursor::encode(endpoint, next))
        .transpose()?;
    Ok(match page.entries {
        LedgerEntries::Short { findings, notes } => {
            reviewq_protocol::tools::reviewing::results::LedgerPage::Summary(LedgerSummary {
                receipt_id: page
                    .receipt
                    .map(|receipt| resource(receipt.as_str()))
                    .transpose()?,
                pass: page.pass.map(pass).transpose()?,
                findings: findings
                    .into_iter()
                    .map(finding_line)
                    .collect::<Result<_, _>>()?,
                sections: notes.into_iter().map(note_line).collect(),
                cursor,
            })
        }
        LedgerEntries::Full { findings, notes } => {
            reviewq_protocol::tools::reviewing::results::LedgerPage::Records(LedgerRecords {
                findings: findings
                    .into_iter()
                    .map(finding_record)
                    .collect::<Result<_, _>>()?,
                sections: notes.into_iter().map(note_record).collect(),
                cursor,
            })
        }
    })
}

/// `submit_review`'s acknowledgement.
pub(super) fn submit(
    receipt: SubmitReceipt,
) -> Result<reviewq_protocol::tools::reviewing::results::SubmitReceipt, AppError> {
    let summary = receipt.summary;
    Ok(reviewq_protocol::tools::reviewing::results::SubmitReceipt {
        receipt_id: resource(receipt.receipt.as_str())?,
        sha256: receipt.sha256.clone(),
        result: project_result_kind(summary.result),
        new: summary.new,
        updated: summary.updated,
        retired: summary.retired,
        carried: u64::from(summary.carried),
        by_subagents: summary.by_subagents,
    })
}

/// `wait_for_user`'s acknowledgement.
pub(super) fn held(receipt: HoldReceipt) -> HeldReceipt {
    HeldReceipt {
        pass: pass_kind(receipt.pass),
        unpublished: u64::from(receipt.unpublished),
    }
}

fn pass(pass: OpenPass) -> Result<LedgerPass, AppError> {
    Ok(LedgerPass {
        kind: pass_kind(pass.kind),
        waiting: pass.state == PassState::Waiting,
        owes: owed(&pass),
        discussion_ids: pass
            .batch
            .map(|batch| batch.discussion_ids)
            .unwrap_or_default()
            .into_iter()
            .map(|id| DiscussionId::new(&id).map_err(|_| AppError::Internal))
            .collect::<Result<_, _>>()?,
    })
}

fn finding_line(
    line: FindingLine,
) -> Result<reviewq_protocol::tools::reviewing::results::FindingLine, AppError> {
    Ok(reviewq_protocol::tools::reviewing::results::FindingLine {
        id: line.id,
        revision: line.revision.get(),
        severity: line.severity,
        blocking: line.blocking,
        title: line.title,
        author: author(line.author),
    })
}

fn note_line(line: NoteLine) -> reviewq_protocol::tools::reviewing::results::NoteLine {
    let (section, title) = note_key(line.key);
    reviewq_protocol::tools::reviewing::results::NoteLine {
        section,
        title,
        revision: line.revision.get(),
        length: u64::from(line.characters),
    }
}

fn finding_record(
    record: FindingRecord,
) -> Result<reviewq_protocol::tools::reviewing::results::FindingRecord, AppError> {
    let active = record.is_active();
    let fields = record.fields;
    let body = fields.body;
    Ok(reviewq_protocol::tools::reviewing::results::FindingRecord {
        id: record.id,
        revision: record.revision.get(),
        active,
        author: author(record.author),
        title: fields.title,
        severity: fields.severity,
        blocking: fields.blocking,
        kind: fields.kind,
        category: fields
            .category
            .unwrap_or_else(|| default_category(fields.kind).to_owned()),
        locations: body.locations.into_iter().map(project_location).collect(),
        issue: body.issue,
        consequence: body.consequence,
        evidence: project_basis(body.evidence),
        proposed_comment: body.proposed_comment,
        reply_to_note: body
            .reply_to_note
            .map(|note| NoteId::new(&note).map_err(|_| AppError::Internal))
            .transpose()?,
        details: body.details,
        outcome: record
            .outcome
            .map(|outcome| {
                Ok::<_, AppError>(RecordedOutcome {
                    outcome: outcome.conclusion,
                    reason: outcome.reason,
                    discussion_ids: outcome
                        .discussion_ids
                        .into_iter()
                        .map(|id| DiscussionId::new(&id).map_err(|_| AppError::Internal))
                        .collect::<Result<_, _>>()?,
                    checked_sha: outcome.checked_sha,
                })
            })
            .transpose()?,
    })
}

fn note_record(record: NoteRecord) -> reviewq_protocol::tools::reviewing::results::NoteRecord {
    let (section, title) = note_key(record.key);
    reviewq_protocol::tools::reviewing::results::NoteRecord {
        section,
        title,
        revision: record.revision.get(),
        body: record.body,
    }
}

/// `lead`, or the subagent's ID.
fn author(author: Author) -> String {
    match author {
        Author::Lead => "lead".to_owned(),
        Author::Subagent(agent) => agent,
    }
}

fn note_key(key: NoteKey) -> (report_dto::NoteSection, Option<String>) {
    (note_section(key.section()), key.title().map(str::to_owned))
}

fn resource(value: &str) -> Result<ResourceId, AppError> {
    ResourceId::new(value).map_err(|_| AppError::Internal)
}

fn pass_kind(kind: PassKind) -> report_dto::PassKind {
    match kind {
        PassKind::FullReview => report_dto::PassKind::FullReview,
        PassKind::SelectedThreads => report_dto::PassKind::SelectedThreads,
    }
}

fn note_section(value: NoteSection) -> report_dto::NoteSection {
    match value {
        NoteSection::Title => report_dto::NoteSection::Title,
        NoteSection::Summary => report_dto::NoteSection::Summary,
        NoteSection::Rationale => report_dto::NoteSection::Rationale,
        NoteSection::Flow => report_dto::NoteSection::Flow,
        NoteSection::Changes => report_dto::NoteSection::Changes,
        NoteSection::Threads => report_dto::NoteSection::Threads,
        NoteSection::Questions => report_dto::NoteSection::Questions,
        NoteSection::Verification => report_dto::NoteSection::Verification,
        NoteSection::Publication => report_dto::NoteSection::Publication,
        NoteSection::Extra => report_dto::NoteSection::Extra,
    }
}
