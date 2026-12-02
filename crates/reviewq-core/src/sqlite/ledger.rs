//! The findings ledger's SQLite storage: each `LedgerStore` call is one short transaction or
//! one read, and attributes its caller inside it.

mod caller;
mod calls;
mod pages;
pub(crate) mod passes;
mod publish;
mod records;
mod rows;
mod settle;
mod snapshot;

use crate::Error;
use crate::ledger::{
    CallBinding, ClosingRead, FailureRecord, GateAnswer, GateRequest, HoldReceipt, HookSession,
    HostSession, LedgerPage, LedgerRead, LedgerSnapshot, LedgerStore, PublishCommit,
    PublishOutcome, ReadBack, RecordWrite, Recorded, SettleCandidate, WriteRefusal,
};
use futures_util::future::BoxFuture;
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{ReceiptId, RunId};
use rusqlite::{Connection, OptionalExtension};

pub(crate) use rows::locations;

use crate::Core;

impl LedgerStore for Core {
    fn write_record(
        &self,
        binding: CallBinding,
        write: RecordWrite,
    ) -> BoxFuture<'_, Result<Result<Recorded, WriteRefusal>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| records::write(tx, &binding, write))
                .await
        })
    }

    fn read_ledger(
        &self,
        session: HostSession,
        read: LedgerRead,
    ) -> BoxFuture<'_, Result<LedgerPage, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| pages::read(db, &session, read))
                .await
        })
    }

    fn hold_pass(
        &self,
        binding: CallBinding,
        question: String,
    ) -> BoxFuture<'_, Result<Option<HoldReceipt>, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| passes::hold(tx, &binding, &question))
                .await
        })
    }

    fn answer_gate(&self, request: GateRequest) -> BoxFuture<'_, Result<GateAnswer, Error>> {
        Box::pin(async move {
            let probe = request.clone();
            let released = self
                .store()
                .read(move |db| passes::released(db, &probe))
                .await?;
            if let Some(answer) = released {
                return Ok(answer);
            }
            self.store()
                .write(move |tx| passes::answer(tx, &request))
                .await
        })
    }

    fn closing_snapshot(&self, binding: CallBinding) -> BoxFuture<'_, Result<ClosingRead, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| snapshot::closing(db, &binding))
                .await
        })
    }

    fn update_snapshot(&self, run: RunId) -> BoxFuture<'_, Result<LedgerSnapshot, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| snapshot::update(db, &run))
                .await
        })
    }

    fn commit_publish(
        &self,
        commit: PublishCommit,
    ) -> BoxFuture<'_, Result<PublishOutcome, Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| publish::commit(tx, commit))
                .await
        })
    }

    fn index_version(&self, run: RunId, receipt: ReceiptId) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move { publish::index(self, run, receipt).await })
    }

    fn runs_to_settle(&self) -> BoxFuture<'_, Result<Vec<SettleCandidate>, Error>> {
        Box::pin(async move { self.store().read(|db| settle::candidates(db)).await })
    }

    fn record_failure(&self, failure: FailureRecord) -> BoxFuture<'_, Result<(), Error>> {
        Box::pin(async move {
            self.store()
                .write(move |tx| settle::record_failure(tx, &failure))
                .await
        })
    }

    fn read_back(&self, session: HookSession) -> BoxFuture<'_, Result<Option<ReadBack>, Error>> {
        Box::pin(async move {
            self.store()
                .read(move |db| passes::read_back(db, &session))
                .await
        })
    }

    fn codex_stop_hook_reported(&self) -> BoxFuture<'_, Result<bool, Error>> {
        Box::pin(async move { self.store().read(|db| passes::stop_hook_reported(db)).await })
    }
}

/// The run's ledger sequence: 0 before its first accepted change.
fn sequence(db: &Connection, run: &str) -> Result<Revision, Error> {
    let value: Option<i64> = db
        .prepare_cached("SELECT sequence FROM ledger_runs WHERE run_id=?1")?
        .query_row([run], |row| row.get(0))
        .optional()?;
    Revision::try_from(value.unwrap_or(0)).map_err(|_| Error::Internal)
}

/// The one count `sql` selects for `run`.
fn count(db: &Connection, sql: &str, run: &str) -> Result<u32, Error> {
    let value: i64 = db.prepare_cached(sql)?.query_row([run], |row| row.get(0))?;
    u32::try_from(value).map_err(|_| Error::Internal)
}

/// Records of the run with a change no published version shows yet.
fn unpublished(db: &Connection, run: &str) -> Result<u32, Error> {
    count(
        db,
        "SELECT (SELECT count(*) FROM ledger_findings f WHERE f.run_id=l.run_id AND f.sequence>l.published_sequence)
              + (SELECT count(*) FROM ledger_notes n WHERE n.run_id=l.run_id AND n.sequence>l.published_sequence)
         FROM (SELECT ?1 AS run_id) x LEFT JOIN ledger_runs l USING(run_id)",
        run,
    )
}

/// The run's active findings.
fn active_findings(db: &Connection, run: &str) -> Result<u32, Error> {
    count(
        db,
        "SELECT count(*) FROM ledger_findings WHERE run_id=?1 AND active=1",
        run,
    )
}

#[cfg(test)]
mod tests;
