//! `commit_publish`: one immediate transaction, conditional on the snapshot's guard, that
//! stores a composed version or a closing call answered with the current version; and the
//! display index after it.

use reviewq_protocol::api::followups::ResultKind;
use reviewq_protocol::api::notifications::NotificationSource;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{FindingId, ReceiptId, ReportHash, RunId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::reviewing::results::SubmitReceipt;
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::passes::{self, RUN_TARGET};
use super::records::sequence;
use super::snapshot::for_project;
use super::tool_calls::{self, submit_json};
use super::{Composed, ReportEdits, Reports};
use crate::Core;
use crate::Error;
use crate::followups::{FrozenManifest, assessment_errors, complete_batch, edit_errors, frozen};
use crate::notifications::Observation;
use crate::notifications::{publish, record_notification, withdraw};
use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::provider::ToolCaller;
use crate::queue;
use crate::reports::RevisionEvidence;
use crate::reports::{ReportNotice, SnapshotGuard};
use crate::rows::parse;
use crate::sessions::recovery::complete_recovery;
use reviewq_protocol::api::reports::{Coverage, DiscussionAssessment, Verdict, VersionKind};
use reviewq_protocol::ids::GitSha;
use reviewq_protocol::tools::field_errors::FieldError;

/// One publish, committed conditionally on its guard.
#[derive(Debug)]
pub struct PublishCommit {
    /// The snapshot's guard, unchanged.
    pub guard: SnapshotGuard,
    pub kind: CommitKind,
}

#[derive(Debug)]
pub enum CommitKind {
    /// `submit_review`.
    Closing(Box<ClosingCommit>),
    /// An update owed with no pass open. It completes no batch.
    Update(Box<NewVersion>),
}

/// What a closing call commits.
#[derive(Debug)]
pub struct ClosingCommit {
    pub call: ToolCaller,
    /// The call's acknowledgement, which a repeat of the call replays: it names the version
    /// committed, or the current one when `version` is `None`.
    pub ack: SubmitReceipt,
    /// Only in a selected-thread pass.
    pub assessments: Vec<DiscussionAssessment>,
    /// `None` for a selected-thread pass in which no record changed and the verdict equals the
    /// current version's, whose batch then completes `unchanged` against the current version,
    /// and for a call answered with the current version without a pass. The app decides both.
    pub version: Option<NewVersion>,
}

/// A composed version and its rows.
#[derive(Debug)]
pub struct NewVersion {
    /// The receipt the version is stored under.
    pub receipt: ReceiptId,
    pub facts: VersionFacts,
    pub composed: Composed,
    /// One entry per outcome recorded on this version, with its checked revision resolved.
    pub changes: ReportEdits,
}

/// The version's own fields, decided by the app.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VersionFacts {
    pub kind: VersionKind,
    pub verdict: Verdict,
    pub reviewed: RevisionEvidence,
    pub coverage: Coverage,
    pub coverage_source_sha: Option<GitSha>,
    pub coverage_target_sha: Option<GitSha>,
    /// Advanced only by a full review; otherwise the parent's.
    pub full_mr_reviewed_sha: Option<GitSha>,
    /// The cover's `Checked at` time, in Unix milliseconds, stored with the version: the
    /// parent's for an update whose closing call states no new revision, otherwise the
    /// snapshot's `read_at_ms`.
    pub checked_at_ms: i64,
    /// The version takes its own attention identity and raises its notification. An update
    /// whose active findings, blocking values and verdict equal its parent's keeps the
    /// parent's.
    pub new_attention: bool,
}

/// How a publish commit ended, by the rules `Reports::commit_publish` states; a refused
/// commit is `Err(Error::Conflict)` instead.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublishOutcome {
    /// The version was stored under this receipt.
    Published(ReceiptId),
    /// The batch completed `unchanged`; no version was added.
    Unchanged,
    /// A record or disposition changed after the snapshot, another version took the head, or
    /// a pass opened before an update committed. Nothing was written; read a new snapshot and
    /// decide again.
    Stale,
    /// The assessments do not match the frozen batch. Nothing was written.
    Invalid(Vec<FieldError>),
}

impl Reports<'_> {
    /// Commits a publish after rechecking its guard. A closing call whose call ID is already
    /// stored is `Stale`, so the next snapshot replays its acknowledgement. Otherwise the first
    /// rule that applies decides, and each but the last writes nothing:
    ///
    /// 1. A changed draft sequence, disposition revision, head or last closing call is
    ///    `Stale`, even when the pass or batch changed too, so a closing call that lost a race
    ///    recomposes instead of being refused.
    /// 2. For an update, a pass opened after the snapshot is `Stale`: the next snapshot shows
    ///    the pass, and settling then publishes nothing.
    /// 3. A changed authority, or for a closing call a changed pass or frozen batch, is
    ///    `Err(Conflict)`. The closing caller records `closing_refused`.
    /// 4. Assessments that do not cover the frozen batch are `Invalid`.
    /// 5. Otherwise, in one transaction: stores the text in `CHUNK_BYTES` chunks, appends the
    ///    version with its finding, section and outcome rows, moves the head, binds the
    ///    disposition revisions, closes the pass, completes the batch, resolves earlier
    ///    failures, stores the closing acknowledgement for replay, inserts the notification
    ///    and emits the change events. That is `Published`, or `Unchanged` for a closing
    ///    commit without a version.
    pub(crate) async fn commit_publish(
        self,
        commit: PublishCommit,
    ) -> Result<PublishOutcome, Error> {
        self.core
            .store()
            .write(move |tx| self::commit(tx, commit))
            .await
    }

    /// Builds the reader's display index for a version that just committed. A failure
    /// leaves the version readable, so callers may ignore it.
    pub(crate) async fn index_version(self, run: RunId, receipt: ReceiptId) -> Result<(), Error> {
        index(self.core, run, receipt).await
    }
}

pub(crate) fn commit(
    tx: &mut WriteTransaction<'_>,
    commit: PublishCommit,
) -> Result<PublishOutcome, Error> {
    let PublishCommit { guard, kind } = commit;
    let db = &**tx;
    let run = guard.lead.run_id().as_str();
    // A closing call already stored, by a concurrent request with its call ID: the next
    // snapshot replays its acknowledgement.
    if let CommitKind::Closing(closing) = &kind
        && tool_calls::replay(db, &closing.call, Tool::SubmitReview, RUN_TARGET)?.is_some()
    {
        return Ok(PublishOutcome::Stale);
    }
    // 1. A record, a disposition, the head or the lead's last closing call moved.
    let head: Option<(String, i64)> = db
        .prepare_cached("SELECT receipt_id, disposition_version FROM report_heads WHERE run_id=?1")?
        .query_row([run], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let disposition = head.as_ref().map_or(0, |head| head.1);
    if sequence(db, run)? != guard.sequence
        || disposition != guard.disposition_revision.as_sqlite_integer()
        || head.as_ref().map(|head| head.0.as_str()) != guard.head.as_ref().map(ReceiptId::as_str)
        || tool_calls::last_closing(db, run)?.map_or(0, |(_, _, ordinal)| ordinal) != guard.closing
    {
        return Ok(PublishOutcome::Stale);
    }
    let pass = passes::current(db, run)?;
    let pass_id = pass.as_ref().map(|row| row.id);
    // 2. A pass opened after an update's snapshot.
    if matches!(kind, CommitKind::Update(_)) && pass_id != guard.pass {
        return Ok(PublishOutcome::Stale);
    }
    // 3. The authority, or a closing call's pass or batch changed.
    let authority = for_project(db, &queue::identity(db, guard.lead.review_id())?)?;
    if authority.as_ref() != Some(&guard.authority) {
        return Err(Error::Conflict);
    }
    let closing = match kind {
        CommitKind::Update(version) => return update(tx, &guard, *version),
        CommitKind::Closing(closing) => closing,
    };
    if pass_id != guard.pass
        || pass.as_ref().and_then(|row| row.batch.as_ref()) != guard.batch.as_ref()
    {
        return Err(Error::Conflict);
    }
    // 4. The assessments must cover the frozen batch.
    let manifest = guard
        .batch
        .as_deref()
        .map(|batch| frozen(db, batch))
        .transpose()?;
    if let Some(manifest) = &manifest {
        let mut errors = assessment_errors(manifest, &closing.assessments);
        if let Some(version) = &closing.version {
            errors.extend(edit_errors(
                db,
                run,
                manifest,
                &version.changes,
                &closing.assessments,
            )?);
        }
        if !errors.is_empty() {
            return Ok(PublishOutcome::Invalid(errors));
        }
    }
    // 5. Store it.
    close(tx, &guard, *closing, manifest.as_ref())
}

fn update(
    tx: &mut WriteTransaction<'_>,
    guard: &SnapshotGuard,
    version: NewVersion,
) -> Result<PublishOutcome, Error> {
    let time = unix_millis().ok_or(Error::Internal)?;
    store_version(tx, guard, &version, time)?;
    finish(
        tx,
        &guard.lead,
        version.receipt.as_str(),
        time,
        version.facts.new_attention.then_some(ReportNotice::Ready),
    )?;
    Ok(PublishOutcome::Published(version.receipt))
}

fn close(
    tx: &mut WriteTransaction<'_>,
    guard: &SnapshotGuard,
    closing: ClosingCommit,
    manifest: Option<&FrozenManifest>,
) -> Result<PublishOutcome, Error> {
    let ClosingCommit {
        call,
        ack,
        assessments,
        version,
    } = closing;
    let time = unix_millis().ok_or(Error::Internal)?;
    let (receipt, ready, outcome) = match &version {
        Some(version) => {
            store_version(tx, guard, version, time)?;
            let ready = version.facts.new_attention.then_some(ReportNotice::Ready);
            let receipt = version.receipt.clone();
            (receipt.clone(), ready, PublishOutcome::Published(receipt))
        }
        None => {
            let receipt = guard.head.clone().ok_or(Error::Conflict)?;
            let ready =
                manifest.map(|manifest| ReportNotice::FollowupReady(manifest.batch_id.clone()));
            (receipt, ready, PublishOutcome::Unchanged)
        }
    };
    if let Some(pass) = guard.pass {
        passes::close_for_publish(tx, pass)?;
    }
    tool_calls::store(
        tx,
        &call,
        Tool::SubmitReview,
        RUN_TARGET,
        guard.sequence,
        &submit_json(&ack, &assessments),
    )?;
    if let Some(manifest) = manifest {
        let kind = if version.is_some() {
            ResultKind::Final
        } else {
            ResultKind::Unchanged
        };
        complete_batch(
            tx,
            &guard.lead,
            kind,
            &assessments,
            manifest,
            receipt.as_str(),
            time,
        )?;
    }
    if let Some(turn) = &call.turn {
        complete_recovery(tx, &guard.lead, turn)?;
    }
    finish(tx, &guard.lead, receipt.as_str(), time, ready)?;
    Ok(outcome)
}

/// Writes the text, appends the version with its rows, moves the head, binds the disposition
/// revisions and marks the guarded sequence published.
fn store_version(
    db: &Connection,
    guard: &SnapshotGuard,
    version: &NewVersion,
    time: i64,
) -> Result<(), Error> {
    let run = guard.lead.run_id().as_str();
    let receipt = &version.receipt;
    let artifact = Uuid::new_v4().to_string();
    let composed = &version.composed;
    super::artifacts::write(
        db,
        &artifact,
        &composed.text,
        &composed.sha256,
        &composed.stats,
    )?;
    let facts = &version.facts;
    let parent_attention: Option<String> = match &guard.head {
        Some(head) => db
            .prepare_cached(
                "SELECT attention_receipt_id FROM report_versions WHERE run_id=?1 AND receipt_id=?2",
            )?
            .query_row(params![run, head.as_str()], |row| row.get(0))
            .optional()?,
        None => None,
    };
    let attention = match parent_attention {
        Some(parent) if !facts.new_attention => parent,
        _ => receipt.as_str().to_owned(),
    };
    let reviewed_sha = facts.reviewed.exact().map(|sha| sha.as_str());
    let revision_reason = match &facts.reviewed {
        RevisionEvidence::Unknown(reason) => Some(reason.as_str()),
        RevisionEvidence::Exact(_) => None,
    };
    let disposition = guard.disposition_revision.as_sqlite_integer();
    db.prepare_cached(
        "INSERT INTO report_versions(run_id, receipt_id, artifact_id, kind, draft_sequence,
           parent_receipt_id, attention_receipt_id, reviewed_sha, revision_reason,
           full_mr_reviewed_sha, coverage, coverage_source_sha, coverage_target_sha, verdict,
           published_at_ms, checked_at_ms, starting_disposition_version)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
    )?
    .execute(params![
        run,
        receipt.as_str(),
        artifact,
        facts.kind.as_str(),
        guard.sequence.as_sqlite_integer(),
        guard.head.as_ref().map(ReceiptId::as_str),
        attention,
        reviewed_sha,
        revision_reason,
        facts.full_mr_reviewed_sha.as_ref().map(|sha| sha.as_str()),
        facts.coverage.to_string(),
        facts.coverage_source_sha.as_ref().map(|sha| sha.as_str()),
        facts.coverage_target_sha.as_ref().map(|sha| sha.as_str()),
        facts.verdict.to_string(),
        time,
        facts.checked_at_ms,
        disposition,
    ])?;
    rows(db, run, receipt.as_str(), version)?;
    if let Some(head) = &guard.head {
        db.prepare_cached(
            "UPDATE report_versions SET closing_disposition_version=?3 WHERE run_id=?1 AND receipt_id=?2",
        )?
        .execute(params![run, head.as_str(), disposition])?;
    }
    db.prepare_cached(
        "INSERT INTO report_heads(run_id, receipt_id, disposition_version) VALUES(?1, ?2, ?3)
         ON CONFLICT(run_id) DO UPDATE SET receipt_id=excluded.receipt_id,
           disposition_version=excluded.disposition_version",
    )?
    .execute(params![run, receipt.as_str(), disposition])?;
    db.prepare_cached(
        "INSERT INTO report_drafts(run_id, sequence, published_sequence) VALUES(?1, ?2, ?2)
         ON CONFLICT(run_id) DO UPDATE SET published_sequence=excluded.published_sequence",
    )?
    .execute(params![run, guard.sequence.as_sqlite_integer()])?;
    Ok(())
}

/// Resolves the run's failures and withdraws their notifications and those of earlier runs'
/// failures, raises the ready notification and emits the change events.
fn finish(
    tx: &mut WriteTransaction<'_>,
    lead: &LeadTarget,
    receipt: &str,
    time: i64,
    ready: Option<ReportNotice>,
) -> Result<(), Error> {
    let run = lead.run_id().as_str();
    let mut alerts = super::delivery_failures::resolve(tx, run)?;
    alerts.extend(super::delivery_failures::unresolved_alerts(
        tx,
        lead.review_id(),
        Some(run),
    )?);
    let mut changed = withdraw(tx, alerts)?;
    let notification = match ready {
        Some(ready) => {
            let occurrence = ready.occurrence(receipt);
            record_notification(
                tx,
                Observation {
                    source: NotificationSource::Report,
                    provider: None,
                    occurrence_id: occurrence.clone(),
                    kind: ready.kind(),
                    review: lead.review_id().clone(),
                    run: Some(lead.run_id().clone()),
                    session: Some(lead.session_key().clone()),
                    event_ref: Some(occurrence),
                    label: ready.label().to_owned(),
                    occurred_at_ms: time,
                    desktop_episode: None,
                },
            )?
        }
        None => None,
    };
    changed.extend(notification);
    publish(tx, &changed)?;
    queue::advance(tx)?;
    crate::events::record(
        tx,
        &[
            ResourceKey::Queue,
            ResourceKey::Review(Some(lead.review_id().clone())),
            ResourceKey::Run(Some(lead.run_id().clone())),
            ResourceKey::Report(Some(lead.run_id().clone())),
        ],
    )?;
    Ok(())
}

/// Builds the display index of a version that just committed.
pub(crate) async fn index(store: &Core, run: RunId, receipt: ReceiptId) -> Result<(), Error> {
    store.cache_report_display(run, receipt).await
}

/// The version's finding, section and outcome rows. Each names the draft change row it was
/// read from: a card the record at the guarded sequence, an outcome the record it was taken from.
fn rows(db: &Connection, run: &str, receipt: &str, version: &NewVersion) -> Result<(), Error> {
    let text = &version.composed.text;
    let evidence = |range: &std::ops::Range<usize>| -> Result<String, Error> {
        let slice = text.get(range.clone()).ok_or(Error::Internal)?;
        Ok(
            ReportHash::from_sha256(Sha256::digest(slice.as_bytes()).into())
                .as_str()
                .to_owned(),
        )
    };
    let mut record = db.prepare_cached(
        "SELECT c.revision
         FROM report_draft_findings f JOIN report_draft_changes c ON c.run_id=f.run_id AND c.sequence=f.sequence
         WHERE f.run_id=?1 AND f.finding=?2 AND f.state='active'",
    )?;
    let mut finding = db.prepare_cached(
        "INSERT INTO report_findings(run_id, receipt_id, finding, record_revision, scalar_offset,
           scalar_length, evidence_sha256)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    for card in &version.composed.cards {
        let revision: i64 = record
            .query_row(params![run, card.id.number()], |row| row.get(0))
            .optional()?
            .ok_or(Error::Internal)?;
        finding.execute(params![
            run,
            receipt,
            card.id.number(),
            revision,
            card.span.scalar_offset as i64,
            card.span.scalar_length as i64,
            evidence(&card.span.bytes)?,
        ])?;
    }
    let mut section = db.prepare_cached(
        "INSERT INTO report_sections(run_id, receipt_id, scalar_offset, scalar_length, title, evidence_sha256)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
    )?;
    for span in &version.composed.sections {
        section.execute(params![
            run,
            receipt,
            span.span.scalar_offset as i64,
            span.span.scalar_length as i64,
            span.title,
            evidence(&span.span.bytes)?,
        ])?;
    }
    let mut change = db.prepare_cached(
        "INSERT INTO report_changes(run_id, receipt_id, finding, record_revision, checked_sha)
         VALUES(?1, ?2, ?3, ?4, ?5)",
    )?;
    for edit in &version.changes.findings {
        let id: FindingId = parse(&edit.finding_id)?;
        change.execute(params![
            run,
            receipt,
            id.number(),
            edit.record_revision.as_sqlite_integer(),
            edit.checked_sha.as_ref().map(|sha| sha.as_str()),
        ])?;
    }
    Ok(())
}
