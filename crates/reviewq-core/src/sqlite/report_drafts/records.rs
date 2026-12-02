//! `write_record`: one immediate transaction that replays a known call, applies the duplicate
//! rules, the expected revision and the per-run limits, then writes the record, its change row,
//! the run's draft sequence, a pass when one opens, the lead's activity when its own call
//! makes a stored idle state stale, and the call's result.

use reviewq_protocol::api::reports::CallerRole;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::{RecordRevision, Revision};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::Connection;

use super::{passes, unpublished};
use crate::Error;
use crate::hosts::identity::HostProvider;
use crate::providers::agents::provider::{CallerLookup, ToolCaller};
use crate::queue;
use crate::reports::rules::record_opens_pass;
use crate::reports::tool_calls::{self, NEW_FINDING, finding_target, note_target};
use crate::reports::{
    Author, FindingRecord, NoteKey, RecordReceipt, RecordWrite, Recorded, WriteRefusal, findings,
    refusals, sections,
};

/// A write that passed every rule: the record to store, or the stored one when the write
/// equals it.
pub(crate) enum Planned {
    Finding {
        record: Box<FindingRecord>,
        /// The outcome is new with this write, so its sequence is this change's.
        assessed: bool,
        changed: bool,
    },
    Note {
        key: NoteKey,
        revision: RecordRevision,
        body: String,
        changed: bool,
    },
}

pub(super) fn write(
    tx: &mut WriteTransaction<'_>,
    provider: HostProvider,
    lookup: &CallerLookup,
    write: RecordWrite,
) -> Result<Result<Recorded, WriteRefusal>, Error> {
    let db = &**tx;
    let tool = write.tool();
    let caller = refusals::caller(db, provider, lookup, tool)?;
    let run = caller.lead.run_id().clone();
    let target = match &write {
        RecordWrite::CreateFinding(_) => NEW_FINDING.to_owned(),
        RecordWrite::ChangeFinding { id, .. } => finding_target(*id),
        RecordWrite::SetFindingOutcome(assessment) => finding_target(assessment.id),
        RecordWrite::WriteNote(note) => note_target(&note.key),
    };
    if let Some((stored, _)) = tool_calls::replay(db, &caller, tool, &target)? {
        let receipt = tool_calls::receipt_from(&stored)?;
        return Ok(Ok(Recorded { run, receipt }));
    }
    let planned = match write {
        RecordWrite::CreateFinding(fields) => findings::create(db, &caller, *fields)?,
        RecordWrite::ChangeFinding {
            id,
            expected_revision,
            patch,
        } => findings::change(db, run.as_str(), id, expected_revision, *patch)?,
        RecordWrite::SetFindingOutcome(assessment) => {
            findings::assess(db, run.as_str(), assessment)?
        }
        RecordWrite::WriteNote(note) => sections::write_note(db, run.as_str(), note)?,
    };
    let planned = match planned {
        Ok(planned) => planned,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let time = unix_millis().ok_or(Error::Internal)?;
    let mut activity_changed = false;
    if caller.role() == CallerRole::Lead {
        passes::lead_seen(db, run.as_str(), caller.turn.as_ref(), time)?;
        activity_changed = passes::lead_calling(db, run.as_str())?;
    }
    let changed = match &planned {
        Planned::Finding { changed, .. } | Planned::Note { changed, .. } => *changed,
    };
    let sequence = if changed {
        let sequence = advance(db, run.as_str())?;
        match &planned {
            Planned::Finding {
                record, assessed, ..
            } => findings::record_finding(db, &caller, sequence, record, *assessed)?,
            Planned::Note {
                key,
                revision,
                body,
                ..
            } => sections::put_note(db, &caller, sequence, key, *revision, body)?,
        }
        open_pass(db, &caller, sequence, time)?;
        sequence
    } else {
        super::sequence(db, run.as_str())?
    };
    let unpublished = unpublished(db, run.as_str())?;
    let receipt = match planned {
        Planned::Finding { record, .. } => RecordReceipt::Finding {
            id: record.id,
            revision: record.revision,
            unpublished,
        },
        Planned::Note { key, revision, .. } => RecordReceipt::Note {
            key,
            revision,
            unpublished,
        },
    };
    let result = tool_calls::receipt_json(&receipt);
    tool_calls::store(db, &caller, tool, &target, sequence, &result)?;
    if activity_changed {
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[ResourceKey::Queue, ResourceKey::Run(Some(run.clone()))],
        )?;
    }
    Ok(Ok(Recorded { run, receipt }))
}

/// Advances the run's draft sequence and returns the new value.
fn advance(db: &Connection, run: &str) -> Result<Revision, Error> {
    let value: i64 = db
        .prepare_cached(
            "INSERT INTO report_drafts(run_id, sequence) VALUES(?1, 1)
             ON CONFLICT(run_id) DO UPDATE SET sequence=sequence+1 RETURNING sequence",
        )?
        .query_row([run], |row| row.get(0))?;
    Revision::try_from(value).map_err(|_| Error::Internal)
}

/// The change row's call identity: provider, native session, turn, call and author.
pub(crate) fn author(caller: &ToolCaller) -> Option<String> {
    match Author::of(caller) {
        Author::Lead => None,
        Author::Subagent(agent) => Some(agent),
    }
}

/// Opens a full-review pass for a record saved on a run with no version and no open pass.
fn open_pass(
    db: &Connection,
    caller: &ToolCaller,
    sequence: Revision,
    time: i64,
) -> Result<(), Error> {
    let run = caller.lead.run_id().as_str();
    let has_version: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM report_heads WHERE run_id=?1)")?
        .query_row([run], |row| row.get(0))?;
    let pass_open = passes::current_id(db, run)?.is_some();
    if record_opens_pass(has_version, pass_open) {
        let before = sequence.get().saturating_sub(1);
        passes::open_for_record(db, run, before, time)?;
    }
    Ok(())
}
