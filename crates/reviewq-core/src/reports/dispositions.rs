//! A user's disposition of a finding and the record that a user viewed a version, each
//! replayed by its submission.

use std::str::FromStr;

use reviewq_protocol::api::reports::{
    Descriptor, DispositionReceipt, DispositionRequest, Publication, ViewedReceipt, ViewedRequest,
};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{FindingId, ReceiptId, ResourceId, RunId, SubmissionId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use reviewq_utils::hash::update_framed;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

use super::versions::resource;
use crate::Error;
use crate::actor::{Actor, ActorScope};
use crate::events::{Snapshot, snapshot};
use crate::followups::mark_result_read;
use crate::receipts::{record_receipt, verify_replay};
use crate::reports::Reports;
use crate::rows::{parse, parsed_optional, text};
use crate::sessions::authorize_run;

const DISPOSITION: &str = "report_disposition";
const VIEWED: &str = "report_viewed";

/// One disposition edit of `run`, from the request body.
struct DispositionEdit {
    run: RunId,
    receipt: ReceiptId,
    expected_revision: Revision,
    finding_id: FindingId,
    submission: SubmissionId,
    blocking: Option<bool>,
    publication: Option<Publication>,
    reason: String,
}

/// One record that the user viewed a version of `run`, from the request body.
struct ViewedReport {
    run: RunId,
    receipt: ReceiptId,
    submission: SubmissionId,
    rendered_batch_id: Option<ResourceId>,
}

impl Reports<'_> {
    /// Sets the user's blocking or publication choice on a finding of the run's current
    /// version, at the disposition version the request expects. A replayed submission
    /// returns its stored result.
    pub async fn set_disposition(
        self,
        actor: Actor,
        run: RunId,
        request: DispositionRequest,
    ) -> Result<Snapshot<DispositionReceipt>, Error> {
        let patch = request.disposition;
        let edit = DispositionEdit {
            run,
            receipt: field(request.receipt_id.as_str())?,
            expected_revision: request
                .expected_version
                .get()
                .try_into()
                .map_err(|_| Error::InvalidRequest)?,
            finding_id: request.finding_id,
            submission: field(request.submission_id.as_str())?,
            blocking: patch.blocking,
            publication: patch.publication,
            reason: patch.reason,
        };
        if edit.reason.trim().is_empty()
            || edit.reason.len() > 384
            || (edit.blocking.is_none() && edit.publication.is_none())
        {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .write(move |tx| disposition(tx, actor, edit))
            .await
    }

    /// Records that the user viewed a version of the run, and read the follow-up result the
    /// request names. A replayed submission returns its stored result.
    pub async fn mark_viewed(
        self,
        actor: Actor,
        run: RunId,
        request: ViewedRequest,
    ) -> Result<Snapshot<ViewedReceipt>, Error> {
        let view = ViewedReport {
            run,
            receipt: field(request.receipt_id.as_str())?,
            submission: field(request.submission_id.as_str())?,
            rendered_batch_id: request.rendered_batch_id,
        };
        self.core
            .store()
            .write(move |tx| viewed(tx, actor, view))
            .await
    }
}

fn authorize(db: &Connection, actor: &Actor, run: &RunId) -> Result<(), Error> {
    if matches!(actor.scope(), ActorScope::AgentSession(_)) {
        return Err(Error::Forbidden);
    }
    authorize_run(db, actor, run)
}

fn disposition(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    edit: DispositionEdit,
) -> Result<Snapshot<DispositionReceipt>, Error> {
    let db = &**tx;
    authorize(db, &actor, &edit.run)?;
    let finding = edit.finding_id;
    let digest = disposition_digest(&edit);
    let key = actor.key();
    if verify_replay(db, &key, DISPOSITION, &edit.submission, &digest)? {
        let revision = db.query_row(
            "SELECT disposition_version FROM report_mutation_receipts
             WHERE actor_key=?1 AND operation=?2 AND submission_id=?3",
            params![key.as_slice(), DISPOSITION, edit.submission.as_str()],
            |row| row.get::<_, i64>(0),
        )?;
        return report_disposition(db, &edit.run, edit.receipt, finding, revision);
    }
    let head: Option<(String, i64)> = db
        .query_row(
            "SELECT receipt_id, disposition_version FROM report_heads WHERE run_id=?1",
            [edit.run.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((receipt, revision)) = head else {
        return Err(Error::NotFound);
    };
    if receipt != edit.receipt.as_str() || revision != edit.expected_revision.as_sqlite_integer() {
        return Err(Error::StaleRevision);
    }
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM report_findings WHERE run_id=?1 AND receipt_id=?2 AND finding=?3)",
        params![edit.run.as_str(), edit.receipt.as_str(), finding.number()], |row| row.get(0),
    )?;
    if !exists {
        return Err(Error::NotFound);
    }
    let previous: Option<(Option<bool>, Option<String>)> = db
        .query_row(
            "SELECT blocking, publication FROM finding_dispositions
         WHERE run_id=?1 AND finding=?2 AND disposition_version<=?3
         ORDER BY disposition_version DESC LIMIT 1",
            params![edit.run.as_str(), finding.number(), revision],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (prior_blocking, prior_publication) = previous.unwrap_or_default();
    let next = revision.checked_add(1).ok_or(Error::Internal)?;
    db.execute(
        "INSERT INTO finding_dispositions(run_id, disposition_version, receipt_id, finding,
             blocking, publication, reason, removed) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 0)",
        params![
            edit.run.as_str(),
            next,
            edit.receipt.as_str(),
            finding.number(),
            edit.blocking.or(prior_blocking),
            edit.publication
                .map(|p| p.to_string())
                .or(prior_publication),
            edit.reason
        ],
    )?;
    db.execute(
        "UPDATE report_heads SET disposition_version=?2 WHERE run_id=?1",
        params![edit.run.as_str(), next],
    )?;
    record_receipt(tx, &actor, DISPOSITION, &edit.submission, &digest)?;
    db.execute(
        "INSERT INTO report_mutation_receipts(actor_key, operation, submission_id, run_id, receipt_id,
             disposition_version, finding) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![key.as_slice(), DISPOSITION, edit.submission.as_str(), edit.run.as_str(),
            edit.receipt.as_str(), next, finding.number()],
    )?;
    crate::events::record(tx, &[ResourceKey::Report(Some(edit.run.clone()))])?;
    report_disposition(tx, &edit.run, edit.receipt, finding, next)
}

fn disposition_digest(edit: &DispositionEdit) -> [u8; 32] {
    let mut digest = Sha256::new();
    for field in [
        edit.run.as_str(),
        edit.receipt.as_str(),
        &edit.finding_id.to_string(),
        &edit.reason,
    ] {
        update_framed(&mut digest, field.as_bytes());
    }
    digest.update(edit.expected_revision.get().to_be_bytes());
    digest.update([match edit.blocking {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }]);
    if let Some(publication) = edit.publication {
        update_framed(&mut digest, publication.to_string().as_bytes());
    }
    digest.finalize().into()
}

fn report_disposition(
    db: &Connection,
    run: &RunId,
    receipt: ReceiptId,
    id: FindingId,
    revision: i64,
) -> Result<Snapshot<DispositionReceipt>, Error> {
    let receipt_id = resource(&receipt)?;
    let mut statement = db.prepare_cached(
        "SELECT blocking, publication, reason FROM finding_dispositions
         WHERE run_id=?1 AND disposition_version=?2 AND finding=?3",
    )?;
    let mut rows = statement.query(params![run.as_str(), revision, id.number()])?;
    let row = rows.next()?.ok_or(Error::Internal)?;
    snapshot(
        db,
        DispositionReceipt {
            receipt_id,
            user_disposition_version: Revision::try_from(revision).map_err(|_| Error::Internal)?,
            finding: Descriptor::Disposition {
                finding_id: id.to_string(),
                blocking: row.get(0)?,
                publication: parsed_optional::<Publication>(row, 1)?,
                reason: row.get(2)?,
            },
        },
    )
}

fn viewed(
    tx: &mut WriteTransaction<'_>,
    actor: Actor,
    view: ViewedReport,
) -> Result<Snapshot<ViewedReceipt>, Error> {
    let db = &**tx;
    authorize(db, &actor, &view.run)?;
    let mut hash = Sha256::new();
    for field in [
        view.run.as_str(),
        view.receipt.as_str(),
        view.rendered_batch_id
            .as_ref()
            .map_or("", ResourceId::as_str),
    ] {
        update_framed(&mut hash, field.as_bytes());
    }
    let digest = hash.finalize().into();
    let key = actor.key();
    if verify_replay(db, &key, VIEWED, &view.submission, &digest)? {
        return replay_viewed(db, &key, &view);
    }
    super::versions::version(db, &view.run, &view.receipt)?;
    let previous = db.query_row(
        "SELECT v.receipt_id FROM report_reads m JOIN report_versions v USING(run_id, receipt_id)
         WHERE m.viewer_key=?1 AND m.run_id=?2 ORDER BY v.published_at_ms DESC, v.receipt_id DESC LIMIT 1",
        params![key.as_slice(), view.run.as_str()], |row| row.get::<_, String>(0),
    ).optional()?;
    let time = unix_millis().ok_or(Error::Internal)?;
    let mut keys = Vec::new();
    if let Some(batch) = &view.rendered_batch_id {
        let review = db.query_row(
            "SELECT review_id FROM followup_results WHERE run_id=?1 AND receipt_id=?2 AND batch_id=?3",
            params![view.run.as_str(), view.receipt.as_str(), batch.as_str()], |row| row.get::<_, String>(0),
        ).optional()?.ok_or(Error::NotFound)?;
        if mark_result_read(db, &key, &review, batch.as_str(), time)? {
            keys.push(ResourceKey::Followup(Some(parse(&review)?)));
        }
    }
    let changed = db.execute(
        "INSERT INTO report_reads(viewer_key, run_id, receipt_id)
         VALUES(?1, ?2, ?3) ON CONFLICT DO NOTHING",
        params![key.as_slice(), view.run.as_str(), view.receipt.as_str()],
    )?;
    if changed != 0 {
        keys.push(ResourceKey::Report(Some(view.run.clone())));
    }
    record_receipt(tx, &actor, VIEWED, &view.submission, &digest)?;
    db.execute(
        "INSERT INTO report_mutation_receipts(actor_key, operation, submission_id, run_id, receipt_id,
             previous_receipt_id, rendered_batch_id) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![key.as_slice(), VIEWED, view.submission.as_str(), view.run.as_str(),
            view.receipt.as_str(), previous, view.rendered_batch_id.as_ref().map(ResourceId::as_str)],
    )?;
    if !keys.is_empty() {
        crate::events::record(tx, &keys)?;
    }
    snapshot(
        tx,
        ViewedReceipt {
            receipt_id: resource(&view.receipt)?,
            previous_receipt_id: previous.as_deref().map(parse).transpose()?,
            rendered_batch_id: view.rendered_batch_id,
        },
    )
}

fn replay_viewed(
    db: &Connection,
    key: &[u8; 32],
    view: &ViewedReport,
) -> Result<Snapshot<ViewedReceipt>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT receipt_id, previous_receipt_id, rendered_batch_id FROM report_mutation_receipts
         WHERE actor_key=?1 AND operation=?2 AND submission_id=?3",
    )?;
    let mut rows = statement.query(params![key.as_slice(), VIEWED, view.submission.as_str()])?;
    let row: &Row<'_> = rows.next()?.ok_or(Error::Internal)?;
    snapshot(
        db,
        ViewedReceipt {
            receipt_id: parse(text(row, 0)?)?,
            previous_receipt_id: parsed_optional(row, 1)?,
            rendered_batch_id: parsed_optional(row, 2)?,
        },
    )
}

/// A request body's ID, which `InvalidRequest` refuses when it does not parse.
fn field<T: FromStr>(value: &str) -> Result<T, Error> {
    value.parse().map_err(|_| Error::InvalidRequest)
}
