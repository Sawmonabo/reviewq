//! The stored result of each accepted reviewing tool call, keyed by provider, agent session and call
//! ID, so a repeat of the call returns it unchanged.

use reviewq_protocol::api::followups::NextAction;
use reviewq_protocol::api::reports::{DiscussionAssessment, PassKind};
use reviewq_protocol::ids::numbers::Revision;
use reviewq_protocol::ids::{AgentSessionId, DiscussionId, FindingId, RunId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::reviewing::results::SubmitReceipt;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::record_rows::{finding_id, from_json, note_key, note_title};
use crate::Error;
use crate::providers::agents::provider::ToolCaller;
use crate::reports::{HoldReceipt, NoteKey, RecordReceipt};
use crate::rows::{parse, stored};
use crate::sessions::identity::HostProvider;

/// The runs that accepted a tool call from `session`, a session of `provider`: at most two.
pub fn runs_called_from(
    db: &Connection,
    provider: HostProvider,
    session: &AgentSessionId,
) -> Result<Vec<RunId>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT DISTINCT run_id FROM report_tool_calls WHERE provider=?1 AND agent_session_id=?2
         LIMIT 2",
    )?;
    let rows = statement.query_map(params![provider.as_str(), session.as_str()], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|run| parse(&run?)).collect()
}

/// The result stored for `caller`'s call, or `None` for a new call. `IdempotencyConflict`
/// when the same call made another kind of call or named another record.
pub(crate) fn replay(
    db: &Connection,
    caller: &ToolCaller,
    tool: Tool,
    target: &str,
) -> Result<Option<(Value, Revision)>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT run_id, tool, target, result, sequence FROM report_tool_calls
         WHERE provider=?1 AND agent_session_id=?2 AND call_id=?3",
    )?;
    let stored = statement
        .query_row(
            params![
                caller.provider().as_str(),
                caller.agent_session().as_str(),
                caller.call_id
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            },
        )
        .optional()?;
    let Some((run, stored_tool, stored_target, result, sequence)) = stored else {
        return Ok(None);
    };
    if run != caller.lead.run_id().as_str()
        || stored_tool != tool.as_str()
        || stored_target != target
    {
        return Err(Error::IdempotencyConflict);
    }
    let sequence = Revision::try_from(sequence).map_err(|_| Error::Internal)?;
    Ok(Some((from_json(&result)?, sequence)))
}

/// The target of a `save_finding` create, which names no record; its result holds the ID.
pub(crate) const NEW_FINDING: &str = "finding:new";

pub(crate) fn finding_target(id: FindingId) -> String {
    format!("finding:{id}")
}

pub(crate) fn note_target(key: &NoteKey) -> String {
    format!("note:{}:{}", key.section(), note_title(key))
}

/// The ordinal of the last accepted tool call of the run `run`, an SQL expression, or 0
/// before its first.
pub(crate) fn last_ordinal(run: &str) -> String {
    format!("coalesce((SELECT max(o.ordinal) FROM report_tool_calls o WHERE o.run_id={run}), 0)")
}

/// Stores the result of `caller`'s accepted call at the run's draft sequence, as the run's
/// next call in order.
pub(crate) fn store(
    db: &Connection,
    caller: &ToolCaller,
    tool: Tool,
    target: &str,
    sequence: Revision,
    result: &Value,
) -> Result<(), Error> {
    db.prepare_cached(&format!(
        "INSERT INTO report_tool_calls(provider, agent_session_id, call_id, run_id, tool, target,
           agent_turn_id, sequence, ordinal, result)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, {} + 1, ?9)",
        last_ordinal("?4")
    ))?
    .execute(params![
        caller.provider().as_str(),
        caller.agent_session().as_str(),
        caller.call_id,
        caller.lead.run_id().as_str(),
        tool.as_str(),
        target,
        caller.turn.as_ref().map(|turn| turn.as_str()),
        sequence.as_sqlite_integer(),
        result.to_string(),
    ])?;
    Ok(())
}

/// The lead's last accepted closing call on `run`: its stored result, the draft sequence it
/// closed at and its ordinal. Every closing call answered with success is stored, including
/// one answered with the current version.
pub(crate) fn last_closing(
    db: &Connection,
    run: &str,
) -> Result<Option<(String, i64, i64)>, Error> {
    // The name is written into the SQL, not bound, so SQLite uses `report_tool_call_closing`.
    Ok(db
        .prepare_cached(&format!(
            "SELECT result, sequence, ordinal FROM report_tool_calls
             WHERE run_id=?1 AND tool='{}' ORDER BY ordinal DESC LIMIT 1",
            Tool::SubmitReview.as_str()
        ))?
        .query_row([run], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?)
}

pub(crate) fn receipt_json(receipt: &RecordReceipt) -> Value {
    match receipt {
        RecordReceipt::Finding {
            id,
            revision,
            unpublished,
        } => json!({"id": id.number(), "revision": revision.get(), "unpublished": unpublished}),
        RecordReceipt::Note {
            key,
            revision,
            unpublished,
        } => json!({"section": key.section().to_string(), "title": note_title(key),
            "revision": revision.get(), "unpublished": unpublished}),
    }
}

pub(crate) fn receipt_from(value: &Value) -> Result<RecordReceipt, Error> {
    let revision = stored(integer(&value["revision"])?)?;
    let unpublished = count(&value["unpublished"])?;
    Ok(match value.get("id") {
        Some(id) => RecordReceipt::Finding {
            id: finding_id(integer(id)?)?,
            revision,
            unpublished,
        },
        None => RecordReceipt::Note {
            key: note_key(string(&value["section"])?, string(&value["title"])?)?,
            revision,
            unpublished,
        },
    })
}

pub(crate) fn hold_json(receipt: Option<&HoldReceipt>) -> Value {
    receipt.map_or(
        Value::Null,
        |receipt| json!({"pass": receipt.pass.as_str(), "unpublished": receipt.unpublished}),
    )
}

pub(crate) fn hold_from(value: &Value) -> Result<Option<HoldReceipt>, Error> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(HoldReceipt {
        pass: string(&value["pass"])?
            .parse::<PassKind>()
            .map_err(|_| Error::Internal)?,
        unpublished: count(&value["unpublished"])?,
    }))
}

/// A closing acknowledgement with the assessments it closed a selected-thread pass with.
pub(crate) fn submit_json(ack: &SubmitReceipt, assessments: &[DiscussionAssessment]) -> Value {
    let ids = |ids: &[FindingId]| ids.iter().map(|id| id.number()).collect::<Vec<_>>();
    json!({
        "receipt": ack.receipt_id.as_str(),
        "sha256": ack.sha256.as_str(),
        "result": ack.result.to_string(),
        "new": ids(&ack.new),
        "updated": ids(&ack.updated),
        "retired": ids(&ack.retired),
        "carried": ack.carried,
        "bySubagents": ids(&ack.by_subagents),
        "assessments": assessments.iter().map(|assessment| json!({
            "discussionId": assessment.discussion_id.as_str(),
            "conclusion": assessment.conclusion.to_string(),
            "reason": assessment.reason,
            "findingIds": assessment.finding_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "nextAction": assessment.next_action.to_string(),
        })).collect::<Vec<_>>(),
    })
}

pub(crate) fn submit_from(
    value: &Value,
) -> Result<(SubmitReceipt, Vec<DiscussionAssessment>), Error> {
    let ids = |value: &Value| -> Result<Vec<FindingId>, Error> {
        list(value)?
            .iter()
            .map(|id| finding_id(integer(id)?))
            .collect()
    };
    let ack = SubmitReceipt {
        receipt_id: parse(string(&value["receipt"])?)?,
        sha256: parse(string(&value["sha256"])?)?,
        result: parse(string(&value["result"])?)?,
        new: ids(&value["new"])?,
        updated: ids(&value["updated"])?,
        retired: ids(&value["retired"])?,
        carried: u64::from(count(&value["carried"])?),
        by_subagents: ids(&value["bySubagents"])?,
    };
    let assessments = list(&value["assessments"])?
        .iter()
        .map(|item| {
            Ok(DiscussionAssessment {
                discussion_id: parse::<DiscussionId>(string(&item["discussionId"])?)?,
                conclusion: parse(string(&item["conclusion"])?)?,
                reason: string(&item["reason"])?.to_owned(),
                finding_ids: list(&item["findingIds"])?
                    .iter()
                    .map(|id| parse(string(id)?))
                    .collect::<Result<_, Error>>()?,
                next_action: parse::<NextAction>(string(&item["nextAction"])?)?,
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok((ack, assessments))
}

fn integer(value: &Value) -> Result<i64, Error> {
    value.as_i64().ok_or(Error::Internal)
}

fn count(value: &Value) -> Result<u32, Error> {
    u32::try_from(integer(value)?).map_err(|_| Error::Internal)
}

fn string(value: &Value) -> Result<&str, Error> {
    value.as_str().ok_or(Error::Internal)
}

fn list(value: &Value) -> Result<&Vec<Value>, Error> {
    value.as_array().ok_or(Error::Internal)
}
