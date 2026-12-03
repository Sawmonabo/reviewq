//! Message delivery: the durable states and claims of one message to a lead, the outbox's
//! order, the claim fences, reconciliation and exact receipt lookup.

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::numbers::DeliveryFence;
use reviewq_protocol::ids::{DeliveryId, InputId, ReceiptId, ReportHash, SubmissionId, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::providers::agents::identity::SessionTarget;
use crate::queue;
use crate::rows::{parse, text};
use crate::sessions::identity::{HostProvider, LeadTarget};
use crate::sessions::questions::agent_questions;
use crate::sessions::readiness;
use crate::sessions::{AsyncQuestionDispatch, MessageBody, MessagePurpose, ReportQuote, ReportRef};
use crate::{Core, Error};

pub(super) use admission::{admit, find_receipt, insert_intent, read_receipt, replay};
pub(super) use admission::{request_digest, validate_target};
pub(super) use claims::{authorize_dispatch, claim};
pub(super) use outcome::{finish, finish_claude_drop};
pub use send_loop::{
    DELIVERY_LIMIT, DispatchGuard, FollowupResume, deliver_one, receipt, send_message,
};

mod admission;
mod claims;
mod outcome;
mod send_loop;

/// How long a claim holds its delivery. Its owner records the outcome even after the service
/// cut the attempt at `DELIVERY_LIMIT`, and that write may wait `LONG` for room, so
/// the lease outlasts both and no other claim takes the delivery before the outcome lands.
const CLAIM_MS: i64 = 120_000;
const _: () = assert!(
    CLAIM_MS as u128
        > crate::sessions::DELIVERY_LIMIT.as_millis()
            + reviewq_protocol::tools::deadlines::LONG.as_millis()
);
const INPUT_OBSERVATION_MS: i64 = 8_000;
pub(super) const AWAITING_NATIVE_INPUT: &str = "awaiting_native_input";
const RECEIPT_COLUMNS: &str =
    "d.message_id, d.submission_id, r.review_id, d.run_id, d.session_key, d.state,
     d.created_at_ms, d.updated_at_ms, d.native_turn_id, d.native_input_id, coalesce(o.fence, 0),
     d.purpose, o.claim_kind, o.due_at_ms, coalesce(o.retry_count, 0),
     d.receipt_id, d.report_hash, d.current_receipt_id, o.reconcile_cursor, o.uncertain_turn_id, o.uncertain_input_id, d.operation, d.outcome_detail";
const RECEIPT_JOIN: &str = "messages d JOIN runs r ON r.run_id=d.run_id
     LEFT JOIN outbox o ON o.delivery_id=d.message_id";
/// Deliveries due in order within each session. A queued message waits behind one still being
/// sent. In a Codex session it does not wait behind an uncertain one, which is only ever read
/// back and never sent again, so what follows cannot overtake it.
pub(super) const SCHEDULE_FROM: &str = "FROM outbox o JOIN messages m ON m.message_id=o.delivery_id
    JOIN sessions s ON s.run_id=m.run_id AND s.session_key=m.session_key
    WHERE s.provider=?1 AND NOT EXISTS (
        SELECT 1 FROM messages prior JOIN outbox pending ON pending.delivery_id=prior.message_id
        WHERE prior.run_id=m.run_id AND prior.session_key=m.session_key
          AND prior.message_id<>m.message_id
          AND prior.state IN ('queued','dispatching','uncertain')
          AND ((prior.state<>'queued' AND m.state='queued'
                AND (prior.state='dispatching' OR s.provider<>'codex'))
            OR (prior.state='queued' AND m.state='queued'
                AND prior.purpose IN ('user','report_feedback') AND m.purpose NOT IN ('user','report_feedback'))
            OR ((prior.state='queued')=(m.state='queued')
              AND ((prior.purpose IN ('user','report_feedback'))=(m.purpose IN ('user','report_feedback'))
                   OR prior.state<>'queued')
              AND (prior.created_at_ms, prior.rowid) < (m.created_at_ms, m.rowid)))
    )";

/// The durable state used by the send and lookup operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryState {
    Queued,
    Dispatching,
    Started,
    Rejected,
    Uncertain,
}

/// Distinguishes safe dispatch from states requiring native reconciliation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoverableDeliveryState {
    Queued,
    Dispatching,
    Uncertain,
}

/// Exclusive position within one bounded pass over currently due intents.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DeliveryRecoveryCursor {
    pub due_at_ms: i64,
    pub delivery_id: DeliveryId,
}

/// One candidate discovered without loading its private message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoverableDelivery {
    pub cursor: DeliveryRecoveryCursor,
    pub state: RecoverableDeliveryState,
}

/// Exact immutable report identity pinned by one feedback admission.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryReport {
    pub receipt_id: ReceiptId,
    pub report_hash: ReportHash,
    pub current_receipt_id: Option<ReceiptId>,
}

/// The stored receipt. The internal delivery ID is never the client retry key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryReceipt {
    pub delivery_id: DeliveryId,
    pub submission_id: SubmissionId,
    pub target: SessionTarget,
    pub outcome: DeliveryOutcome,
    pub report_ref: Option<DeliveryReport>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// An exact native input address within the receipt's run/session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ObservedInput {
    pub turn_id: TurnId,
    pub entry_id: InputId,
}

/// The recorded result. Started always includes the input that proves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryOutcome {
    Queued,
    Dispatching,
    Started(ObservedInput),
    Rejected,
    Uncertain,
}

/// Exact accepted delivery, attempt fence and native binding checked before dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeliveryClaim {
    pub delivery_id: DeliveryId,
    pub fence: DeliveryFence,
    pub target: LeadTarget,
    pub purpose: MessagePurpose,
    pub work: DeliveryWork,
}

/// Only an exact queued claim carries input authorized for native dispatch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryWork {
    Dispatch {
        text: MessageBody,
        report_ref: Option<ReportRef>,
        workflow: Option<Box<crate::sessions::readiness::MessageReadiness>>,
        async_question: Option<Box<AsyncQuestionDispatch>>,
    },
    Reconcile {
        cursor: Option<String>,
        latest_only: bool,
    },
}

/// An outcome established by the host adapter for this exact claim.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DeliveryObservation {
    /// The host proved no native input occurred and the same delivery can retry.
    NotSubmitted,
    /// The native call succeeded. Exact input readback is still pending.
    Acknowledged,
    /// New capacity evidence was acquired before a recovery was sent.
    RecoveryAllowanceChanged(ReportHash),
    /// The input is observable, but starting an independent turn is unproved.
    UncertainInput {
        delivery_id: DeliveryId,
        input: ObservedInput,
    },
    /// A native input provably correlated with this delivery ID.
    Started {
        delivery_id: DeliveryId,
        input: ObservedInput,
    },
    /// The host rejected the input definitively.
    Rejected,
    /// A separately observed native answer made the unsent reply obsolete.
    QuestionAlreadyAnswered,
    /// The call might have taken effect, requiring reconciliation before retry.
    Uncertain,
    /// Exact readback can continue at an older native page. No dispatch is authorized.
    ReconcileFrom(String),
}

pub(in crate::sessions) struct Delivery {
    pub(in crate::sessions) receipt: DeliveryReceipt,
    fence: DeliveryFence,
    pub(in crate::sessions) purpose: MessagePurpose,
    pub(in crate::sessions) operation: String,
    claim: Option<ClaimKind>,
    due_at_ms: Option<i64>,
    retry_count: u8,
    reconcile_cursor: Option<String>,
    raced_input: Option<ObservedInput>,
    input_deadline_ms: Option<i64>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ClaimKind {
    Dispatch,
    Reconcile,
}

impl ClaimKind {
    fn from_work(work: &DeliveryWork) -> Self {
        match work {
            DeliveryWork::Dispatch { .. } => Self::Dispatch,
            DeliveryWork::Reconcile { .. } => Self::Reconcile,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Reconcile => "reconcile",
        }
    }
}

impl Core {
    /// Reopens claims left by the previous exclusive profile owner: read-only reconciliation
    /// for an attempt that may have reached the host, and a new dispatch for one that provably
    /// did not. Answers it left reserved become uncertain.
    pub async fn recover_on_start(&self) -> Result<(), Error> {
        self.store().write(|tx| {
            tx.execute("UPDATE managed_interrupts SET state='uncertain' WHERE state='reserved'",[])?;
            // No answer is still being sent after a restart. One left reserved may have been
            // sent, and a question the host still shows waiting takes a new answer in its place.
            tx.execute(
                "UPDATE question_attempts SET state='uncertain',updated_at_ms=max(updated_at_ms,?1)
                 WHERE state='submitting'",
                [unix_millis().ok_or(Error::Internal)?],
            )?;
            let recovered = tx.execute(
                "UPDATE outbox SET due_at_ms=min(due_at_ms, ?1), claim_kind=NULL
                 WHERE claim_kind IS NOT NULL AND delivery_id NOT IN (SELECT delivery_id FROM claude_deliveries WHERE finished_kind IS NULL)",
                [unix_millis().ok_or(Error::Internal)?],
            )?;
            if recovered > 0 {
                tx.touch(crate::sessions::DELIVERY);
            }
            Ok(())
        })
        .await
    }
}

pub(super) fn recoverable(
    connection: &Connection,
    provider: HostProvider,
    after: Option<DeliveryRecoveryCursor>,
    limit: u16,
) -> Result<Vec<RecoverableDelivery>, Error> {
    let (time, id) = after
        .as_ref()
        .map_or((i64::MIN, ""), |v| (v.due_at_ms, v.delivery_id.as_str()));
    let sql = format!(
        "SELECT o.due_at_ms, o.delivery_id, m.state {SCHEDULE_FROM}
         AND (o.due_at_ms, o.delivery_id) > (?2, ?3) AND o.due_at_ms<=?4
         ORDER BY o.due_at_ms, o.delivery_id LIMIT ?5"
    );
    let mut select = connection.prepare_cached(&sql)?;
    let mut rows = select.query(params![
        provider.as_str(),
        time,
        id,
        unix_millis().ok_or(Error::Internal)?,
        limit
    ])?;
    let mut values = Vec::new();
    while let Some(row) = rows.next()? {
        values.push(RecoverableDelivery {
            cursor: DeliveryRecoveryCursor {
                due_at_ms: row.get(0)?,
                delivery_id: parse(text(row, 1)?)?,
            },
            state: match text(row, 2)? {
                "queued" => RecoverableDeliveryState::Queued,
                "dispatching" => RecoverableDeliveryState::Dispatching,
                "uncertain" => RecoverableDeliveryState::Uncertain,
                _ => return Err(Error::Internal),
            },
        });
    }
    Ok(values)
}

pub(super) fn next_due(
    connection: &Connection,
    provider: HostProvider,
) -> Result<Option<i64>, Error> {
    let sql =
        format!("SELECT o.due_at_ms {SCHEDULE_FROM} ORDER BY o.due_at_ms, o.delivery_id LIMIT 1");
    Ok(connection
        .prepare_cached(&sql)?
        .query_row([provider.as_str()], |row| row.get(0))
        .optional()?)
}

pub(super) fn existing_dispatch(
    connection: &Connection,
    id: DeliveryId,
    fence: DeliveryFence,
    target: LeadTarget,
) -> Result<DeliveryClaim, Error> {
    let stored = by_id(connection, &id)?.ok_or(Error::NotFound)?;
    if stored.fence != fence
        || (!matches!(stored.receipt.outcome, DeliveryOutcome::Uncertain)
            && stored.claim != Some(ClaimKind::Dispatch))
        || stored.receipt.target != *target.target()
    {
        return Err(Error::Conflict);
    }
    Ok(DeliveryClaim {
        work: dispatch_work(connection, &stored, target.target())?,
        delivery_id: id,
        fence,
        target,
        purpose: stored.purpose,
    })
}

fn registered_lead(connection: &Connection, delivery: &Delivery) -> Result<LeadTarget, Error> {
    if delivery.operation == agent_questions::OPERATION {
        let session = agent_questions::binding(connection, &delivery.receipt.target)?;
        return Ok(LeadTarget::new(session.target, session.binding));
    }
    let target = queue::lead_for_run(connection, delivery.receipt.target.run_id())?
        .ok_or(Error::Internal)?;
    if target.target() != &delivery.receipt.target {
        return Err(Error::Internal);
    }
    Ok(target)
}

/// Whether the latest dispatch attempt of `delivery` was authorized to reach the host.
fn send_authorized(connection: &Connection, delivery: &DeliveryId) -> Result<bool, Error> {
    Ok(connection.query_row(
        "SELECT sent_fence IS NOT NULL FROM outbox WHERE delivery_id=?1",
        [delivery.as_str()],
        |row| row.get(0),
    )?)
}

/// Notes, just before the native send, that the claim's attempt may reach the host.
pub(super) fn mark_sent(connection: &Connection, claim: &DeliveryClaim) -> Result<(), Error> {
    connection.execute(
        "UPDATE outbox SET sent_fence=?2 WHERE delivery_id=?1 AND fence=?2",
        params![claim.delivery_id.as_str(), claim.fence.as_sqlite_integer()],
    )?;
    Ok(())
}

fn matching_claim(connection: &Connection, claim: &DeliveryClaim) -> Result<Delivery, Error> {
    let delivery = by_id(connection, &claim.delivery_id)?.ok_or(Error::NotFound)?;
    let kind = ClaimKind::from_work(&claim.work);
    if delivery.claim != Some(kind)
        || delivery.fence != claim.fence
        || delivery.purpose != claim.purpose
        || registered_lead(connection, &delivery)? != claim.target
    {
        return Err(Error::Conflict);
    }
    Ok(delivery)
}

fn by_id(connection: &Connection, delivery: &DeliveryId) -> Result<Option<Delivery>, Error> {
    // Only a submitted message has an actor key, and with it a receipt.
    let query = format!(
        "SELECT {RECEIPT_COLUMNS} FROM {RECEIPT_JOIN} WHERE d.message_id=?1 AND d.actor_key IS NOT NULL"
    );
    let mut statement = connection.prepare_cached(&query)?;
    let mut rows = statement.query([delivery.as_str()])?;
    rows.next()?.map(delivery_row).transpose()
}

fn delivery_row(row: &Row<'_>) -> Result<Delivery, Error> {
    let outcome = match text(row, 5)? {
        "queued" => DeliveryOutcome::Queued,
        "dispatching" => DeliveryOutcome::Dispatching,
        "started" => DeliveryOutcome::Started(ObservedInput {
            turn_id: parse(text(row, 8)?)?,
            entry_id: parse(text(row, 9)?)?,
        }),
        "rejected" => DeliveryOutcome::Rejected,
        "uncertain" => DeliveryOutcome::Uncertain,
        _ => return Err(Error::Internal),
    };
    let purpose = match text(row, 11)? {
        "user" => MessagePurpose::User,
        "report_feedback" => MessagePurpose::ReportFeedback,
        "publication" => MessagePurpose::Publication,
        "thread_followup" => MessagePurpose::ThreadFollowup,
        "codex_recovery" => MessagePurpose::CodexRecovery,
        _ => return Err(Error::Internal),
    };
    let claim = match row.get::<_, Option<String>>(12)?.as_deref() {
        Some("dispatch") => Some(ClaimKind::Dispatch),
        Some("reconcile") => Some(ClaimKind::Reconcile),
        None => None,
        _ => return Err(Error::Internal),
    };
    let report_ref = row
        .get::<_, Option<String>>(15)?
        .map(|receipt| {
            Ok::<_, Error>(DeliveryReport {
                receipt_id: parse(&receipt)?,
                report_hash: parse(text(row, 16)?)?,
                current_receipt_id: row
                    .get::<_, Option<String>>(17)?
                    .as_deref()
                    .map(parse)
                    .transpose()?,
            })
        })
        .transpose()?;
    let receipt = DeliveryReceipt {
        delivery_id: parse(text(row, 0)?)?,
        submission_id: parse(text(row, 1)?)?,
        target: SessionTarget::new(
            parse(text(row, 2)?)?,
            parse(text(row, 3)?)?,
            parse(text(row, 4)?)?,
        ),
        outcome,
        report_ref,
        created_at_ms: row.get(6)?,
        updated_at_ms: row.get(7)?,
    };
    let fence = DeliveryFence::try_from(row.get::<_, i64>(10)?).map_err(|_| Error::Internal)?;
    let input_deadline_ms = (row.get::<_, Option<String>>(22)?.as_deref()
        == Some(AWAITING_NATIVE_INPUT))
    .then(|| receipt.updated_at_ms.saturating_add(INPUT_OBSERVATION_MS));
    Ok(Delivery {
        receipt,
        fence,
        purpose,
        operation: row.get(21)?,
        claim,
        due_at_ms: row.get(13)?,
        retry_count: row.get(14)?,
        reconcile_cursor: row.get(18)?,
        input_deadline_ms,
        raced_input: row
            .get::<_, Option<String>>(19)?
            .map(|turn| {
                Ok::<_, Error>(ObservedInput {
                    turn_id: parse(&turn)?,
                    entry_id: parse(text(row, 20)?)?,
                })
            })
            .transpose()?,
    })
}

fn dispatch_work(
    connection: &Connection,
    delivery: &Delivery,
    target: &SessionTarget,
) -> Result<DeliveryWork, Error> {
    let id = &delivery.receipt.delivery_id;
    let mut statement = connection.prepare_cached(
        "SELECT body, receipt_id, report_hash, quoted_text, quoted_offset FROM messages WHERE message_id=?1"
    )?;
    let mut rows = statement.query([id.as_str()])?;
    let row = rows.next()?.ok_or(Error::Internal)?;
    let text_value = MessageBody::new(text(row, 0)?).map_err(|_| Error::Internal)?;
    let report_ref = match (
        row.get::<_, Option<String>>(1)?,
        row.get::<_, Option<String>>(2)?,
    ) {
        (Some(receipt), Some(hash)) => {
            let quote = match (
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ) {
                (Some(quoted), Some(offset)) => {
                    let value = MessageBody::new(&quoted).map_err(|_| Error::Internal)?;
                    let offset = u64::try_from(offset).map_err(|_| Error::Internal)?;
                    Some(ReportQuote::new(value, offset).map_err(|_| Error::Internal)?)
                }
                (None, None) => None,
                _ => return Err(Error::Internal),
            };
            Some(ReportRef {
                receipt_id: parse(&receipt)?,
                report_hash: parse(&hash)?,
                quote,
            })
        }
        (None, None) => None,
        _ => return Err(Error::Internal),
    };
    Ok(DeliveryWork::Dispatch {
        text: text_value,
        report_ref,
        workflow: readiness::read_guard(connection, id)?.map(Box::new),
        async_question: if delivery.operation == agent_questions::OPERATION {
            Some(Box::new(
                agent_questions::for_delivery(connection, target, id)?
                    .ok_or(Error::StaleRevision)?,
            ))
        } else {
            None
        },
    })
}

pub(in crate::sessions) fn emit_delivery(
    tx: &mut WriteTransaction<'_>,
    target: &SessionTarget,
) -> Result<(), Error> {
    crate::events::record(
        tx,
        &[
            ResourceKey::Run(Some(target.run_id().clone())),
            ResourceKey::Session(Some(target.session_key().clone())),
            ResourceKey::History(Some(target.session_key().clone())),
        ],
    )?;
    Ok(())
}

pub(super) fn purpose_label(purpose: MessagePurpose) -> &'static str {
    match purpose {
        MessagePurpose::User => "user",
        MessagePurpose::ReportFeedback => "report_feedback",
        MessagePurpose::Publication => "publication",
        MessagePurpose::ThreadFollowup => "thread_followup",
        MessagePurpose::CodexRecovery => "codex_recovery",
    }
}

pub(super) fn outcome_label(outcome: &DeliveryOutcome) -> &'static str {
    match outcome {
        DeliveryOutcome::Queued => "queued",
        DeliveryOutcome::Dispatching => "dispatching",
        DeliveryOutcome::Started(_) => "started",
        DeliveryOutcome::Rejected => "rejected",
        DeliveryOutcome::Uncertain => "uncertain",
    }
}

pub(super) fn recoverable_label(state: RecoverableDeliveryState) -> &'static str {
    match state {
        RecoverableDeliveryState::Queued => "queued",
        RecoverableDeliveryState::Dispatching => "dispatching",
        RecoverableDeliveryState::Uncertain => "uncertain",
    }
}
