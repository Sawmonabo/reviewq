//! Message delivery: the durable states and claims of one message to a lead, the outbox's
//! order, the claim fences, the reads that settle a sent message by the arrival rule
//! (`arrival`) and exact receipt lookup.

use std::sync::LazyLock;

use reviewq_platform::process::ProcessIdentity;
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::ids::numbers::DeliveryFence;
use reviewq_protocol::ids::{DeliveryId, InputId, ReceiptId, ReportHash, SubmissionId, TurnId};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::providers::agents::identity::LeadTarget;
use crate::providers::agents::identity::SessionTarget;
use crate::rows::{listed, parse, text};
use crate::sessions::arrival::{Arrival, ArrivedInput, ErrorReply, NextRead, SettleRead};
use crate::sessions::questions::agent_questions;
use crate::sessions::readiness;
use crate::sessions::{AsyncQuestionDispatch, MessageBody, MessagePurpose, ReportQuote, ReportRef};
use crate::{Core, Error};

pub(super) use admission::{admit, find_receipt, insert_intent, read_receipt, replay};
pub(super) use admission::{request_hasher, validate_target};
pub(super) use claims::{authorize_dispatch, claim};
pub(crate) use outcome::Settled;
pub(super) use outcome::end_watch;
pub(super) use outcome::{finish, finish_dropped};
pub use send_loop::{DELIVERY_LIMIT, DispatchGuard, FollowupResume, ReplyWait, deliver_one};

/// The durable state used by the send and lookup operations, as the wire names it too.
pub use reviewq_protocol::api::sessions::DeliveryState;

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
/// The first look after an agent took a message: for this long after the reply, the latest turn
/// is read at a quick pace, before the paced reads of 1 s doubling to 64 s.
const INPUT_OBSERVATION_MS: i64 = 8_000;
/// The `outcome_detail` of a message whose hand-over to an agent that fetches its messages is
/// past its claim time; the transcript draws it from then on.
pub(super) const HELD: &str = "held";
const RECEIPT_COLUMNS: &str =
    "d.message_id, d.submission_id, r.review_id, d.run_id, d.session_key, d.state,
     d.created_at_ms, d.updated_at_ms, d.agent_turn_id, d.agent_input_id, coalesce(o.fence, 0),
     d.purpose, o.claim_kind, o.due_at_ms, coalesce(o.retry_count, 0),
     d.receipt_id, d.report_hash, d.current_receipt_id, o.turn_id, o.server_process,
     o.delivery_id IS NOT NULL, d.operation, o.reply_code, o.reply_data, o.read_head,
     o.read_cursor, coalesce(o.read_complete, 0), o.sent_at_ms, o.read_items,
     o.read_part, o.read_page";
const RECEIPT_JOIN: &str = "messages d JOIN runs r ON r.run_id=d.run_id
     LEFT JOIN outbox o ON o.delivery_id=d.message_id";
/// Deliveries due in order within each session of the agent `?1`: those to send, those whose
/// arrival is read, and rejected ones watched for a late record. A queued message waits behind
/// one still being sent or read; a watched one holds nothing back.
pub(super) static SCHEDULE_FROM: LazyLock<String> = LazyLock::new(|| {
    format!(
        "FROM outbox o JOIN messages m ON m.message_id=o.delivery_id
    JOIN sessions s ON s.run_id=m.run_id AND s.session_key=m.session_key
    WHERE s.provider=?1 AND NOT EXISTS (
        SELECT 1 FROM messages prior JOIN outbox pending ON pending.delivery_id=prior.message_id
        WHERE prior.run_id=m.run_id AND prior.session_key=m.session_key
          AND prior.message_id<>m.message_id
          AND prior.state IN ({pending})
          AND ((prior.state<>'queued' AND m.state='queued'
                AND (prior.state='dispatching' OR s.delivery<>'direct'))
            OR (prior.state='queued' AND m.state='queued'
                AND prior.purpose IN ('user','report_feedback') AND m.purpose NOT IN ('user','report_feedback'))
            OR ((prior.state='queued')=(m.state='queued')
              AND ((prior.purpose IN ('user','report_feedback'))=(m.purpose IN ('user','report_feedback'))
                   OR prior.state<>'queued')
              AND (prior.created_at_ms, prior.rowid) < (m.created_at_ms, m.rowid)))
    )",
        pending = listed(DeliveryState::PENDING),
    )
});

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
    /// One of `DeliveryState::PENDING`, or `Rejected` while it is watched for a late record.
    pub state: DeliveryState,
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

/// An exact address of the input in the agent, within the receipt's run/session.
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
    Started(ArrivedInput),
    Rejected,
}

impl DeliveryOutcome {
    /// The message's stored state for this result.
    pub fn state(&self) -> DeliveryState {
        match self {
            Self::Queued => DeliveryState::Queued,
            Self::Dispatching => DeliveryState::Dispatching,
            Self::Started(_) => DeliveryState::Started,
            Self::Rejected => DeliveryState::Rejected,
        }
    }
}

/// What a dispatch claim's write carries to the agent, noted with its send.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WrittenTo {
    /// The running turn a steer goes into.
    pub turn: Option<TurnId>,
    /// The agent's server process that takes the request.
    pub server: Option<ProcessIdentity>,
}

/// Exact accepted delivery, attempt fence and agent binding checked before dispatch.
#[derive(Clone, Debug, PartialEq)]
pub struct DeliveryClaim {
    pub delivery_id: DeliveryId,
    pub fence: DeliveryFence,
    pub target: LeadTarget,
    pub purpose: MessagePurpose,
    pub work: DeliveryWork,
}

/// Only an exact queued claim carries input authorized for dispatch to the agent.
#[derive(Clone, Debug, PartialEq)]
pub enum DeliveryWork {
    Dispatch {
        text: MessageBody,
        report_ref: Option<ReportRef>,
        workflow: Option<Box<crate::sessions::readiness::MessageReadiness>>,
        async_question: Option<Box<AsyncQuestionDispatch>>,
    },
    /// A read that settles a sent message by the arrival rule. No dispatch is authorized.
    Reconcile(SettleRead),
}

/// An outcome established by the host adapter for this exact claim.
#[derive(Clone, Debug, PartialEq)]
pub enum DeliveryObservation {
    /// Nothing was written to the agent, and the same delivery can be sent again.
    NotSubmitted,
    /// New capacity evidence was acquired before a recovery was sent.
    RecoveryAllowanceChanged(ReportHash),
    /// ReviewQ's own check refused the message before anything was written.
    Rejected,
    /// An answer separately observed in the agent made the unsent reply obsolete.
    QuestionAlreadyAnswered,
    /// What the arrival rule decided of a written message.
    Arrival(Arrival),
    /// What a read of a written message decided by the arrival rule, and what it hands the
    /// next read of it.
    Read(Arrival, Box<NextRead>),
}

pub(in crate::sessions) struct Delivery {
    pub(in crate::sessions) receipt: DeliveryReceipt,
    fence: DeliveryFence,
    pub(in crate::sessions) purpose: MessagePurpose,
    pub(in crate::sessions) operation: String,
    claim: Option<ClaimKind>,
    due_at_ms: Option<i64>,
    retry_count: u8,
    /// The turn whose end decides a sent message.
    turn: Option<TurnId>,
    /// The agent's server process that held the written request.
    server: Option<ProcessIdentity>,
    /// A rejected message that keeps its outbox row is watched for a late record.
    watched: bool,
    /// When its send was authorized, just before the write.
    sent_at_ms: Option<i64>,
    /// What the last read of a written message handed on.
    next: NextRead,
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
    /// Reopens claims left by the data directory's previous exclusive owner: a read for an
    /// attempt that may have reached the host, and a new dispatch for one that provably did
    /// not. Answers it left submitting stay so, for the settling task's one read.
    pub async fn recover_on_start(&self) -> Result<(), Error> {
        self.store().write(|tx| {
            tx.execute("UPDATE interrupts SET state='uncertain' WHERE state='reserved'",[])?;
            let recovered = tx.execute(
                "UPDATE outbox SET due_at_ms=min(due_at_ms, ?1), claim_kind=NULL
                 WHERE claim_kind IS NOT NULL AND delivery_id NOT IN (SELECT delivery_id FROM polling_leases WHERE state IN ('offered','authorized'))",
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
    provider: &ProviderId,
    after: Option<DeliveryRecoveryCursor>,
    limit: u16,
) -> Result<Vec<RecoverableDelivery>, Error> {
    let (time, id) = after
        .as_ref()
        .map_or((i64::MIN, ""), |v| (v.due_at_ms, v.delivery_id.as_str()));
    let sql = format!(
        "SELECT o.due_at_ms, o.delivery_id, m.state {schedule}
         AND (o.due_at_ms, o.delivery_id) > (?2, ?3) AND o.due_at_ms<=?4
         ORDER BY o.due_at_ms, o.delivery_id LIMIT ?5",
        schedule = SCHEDULE_FROM.as_str(),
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
            state: parse(text(row, 2)?)
                .ok()
                .filter(|state| {
                    DeliveryState::PENDING.contains(state) || *state == DeliveryState::Rejected
                })
                .ok_or(Error::Internal)?,
        });
    }
    Ok(values)
}

pub(super) fn next_due(
    connection: &Connection,
    provider: &ProviderId,
) -> Result<Option<i64>, Error> {
    let sql = format!(
        "SELECT o.due_at_ms {} ORDER BY o.due_at_ms, o.delivery_id LIMIT 1",
        SCHEDULE_FROM.as_str()
    );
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
        || (!stored.watched && stored.claim != Some(ClaimKind::Dispatch))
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

/// Notes, just before the send to the agent, that the claim's attempt may reach the host, with
/// the running turn a steer goes into and the agent's server process that takes it, and its
/// time, which comes before the write. What reads of an earlier send handed on starts afresh.
pub(super) fn mark_sent(
    connection: &Connection,
    claim: &DeliveryClaim,
    written: &WrittenTo,
) -> Result<(), Error> {
    let now = unix_millis().ok_or(Error::Internal)?;
    connection.execute(
        "UPDATE outbox SET sent_fence=?2, turn_id=?3, server_process=?4, sent_at_ms=?5,
            reply_code=NULL, reply_data=NULL, read_head=NULL, read_cursor=NULL, read_part=NULL,
            read_items=NULL, read_page=NULL, read_complete=0
         WHERE delivery_id=?1 AND fence=?2",
        params![
            claim.delivery_id.as_str(),
            claim.fence.as_sqlite_integer(),
            written.turn.as_ref().map(TurnId::as_str),
            written.server.as_ref().map(ProcessIdentity::to_text),
            now,
        ],
    )?;
    Ok(())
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
        MessagePurpose::Recovery => "recovery",
    }
}

fn registered_lead(connection: &Connection, delivery: &Delivery) -> Result<LeadTarget, Error> {
    if delivery.operation == agent_questions::OPERATION {
        let session = agent_questions::binding(connection, &delivery.receipt.target)?;
        return Ok(LeadTarget::new(session.target, session.binding));
    }
    let target = crate::sessions::lead_for_run(connection, delivery.receipt.target.run_id())?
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
    let outcome = match parse(text(row, 5)?)? {
        DeliveryState::Queued => DeliveryOutcome::Queued,
        DeliveryState::Dispatching => DeliveryOutcome::Dispatching,
        DeliveryState::Started => DeliveryOutcome::Started(ArrivedInput {
            turn_id: parse(text(row, 8)?)?,
            entry_id: row
                .get::<_, Option<String>>(9)?
                .as_deref()
                .map(parse)
                .transpose()?,
        }),
        DeliveryState::Rejected => DeliveryOutcome::Rejected,
    };
    let purpose = match text(row, 11)? {
        "user" => MessagePurpose::User,
        "report_feedback" => MessagePurpose::ReportFeedback,
        "publication" => MessagePurpose::Publication,
        "thread_followup" => MessagePurpose::ThreadFollowup,
        "recovery" => MessagePurpose::Recovery,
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
    let watched = matches!(receipt.outcome, DeliveryOutcome::Rejected) && row.get::<_, bool>(20)?;
    Ok(Delivery {
        receipt,
        fence,
        purpose,
        operation: row.get(21)?,
        claim,
        due_at_ms: row.get(13)?,
        retry_count: row.get(14)?,
        turn: row
            .get::<_, Option<String>>(18)?
            .as_deref()
            .map(parse)
            .transpose()?,
        // A value this build cannot read proves nothing, as no value does.
        server: row
            .get::<_, Option<String>>(19)?
            .as_deref()
            .and_then(ProcessIdentity::parse),
        watched,
        sent_at_ms: row.get(27)?,
        next: NextRead {
            reply: row
                .get::<_, Option<i64>>(22)?
                .map(|code| {
                    Ok::<_, Error>(ErrorReply {
                        code,
                        data: row
                            .get::<_, Option<String>>(23)?
                            .map(|data| serde_json::from_str(&data))
                            .transpose()
                            .map_err(|_| Error::Internal)?,
                    })
                })
                .transpose()?,
            head: row.get(24)?,
            cursor: row.get(25)?,
            part: row.get(29)?,
            page: row.get(30)?,
            items: row.get(28)?,
            complete: row.get(26)?,
        },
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
