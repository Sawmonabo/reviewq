//! M6, the review pass: every move of a pass (opened by a launch, a batch or the first record
//! write; held by `wait_for_user`; reopened by the lead's next turn; closed by publishing, a
//! successor batch or archiving), the state the lead sees, and what an open pass owes, which the
//! stop gate, the read-back and `read_draft` state in the same words.

use std::fmt::Write as _;

use reviewq_protocol::api::notifications::NotificationSource;
use reviewq_protocol::api::reports::{PassKind, PassState};
use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::{GitSha, InvalidId, ReviewId, TurnId};
use reviewq_protocol::tools::Tool;
use reviewq_protocol::tools::reviewing::WaitForUser;
use reviewq_protocol::tools::reviewing::results::{FindingLine, HeldReceipt};
use reviewq_store::WriteTransaction;
use reviewq_utils::clock::unix_millis;
use rusqlite::{Connection, OptionalExtension, params};

use super::records::{sequence, unpublished};
use super::refusals::root;
use super::rules::GateDecision;
use super::tool_calls;
use super::{ReportNotice, Reports, capitalized, push_quoted, refusals, sections};
use crate::Error;
use crate::followups::{frozen, hold_executing_batch, resume_batch};
use crate::notifications::{Observation, publish, record_notification};
use crate::providers::agents::provider::CallerLookup;
use crate::queue;
use crate::rows::{parse, text};
use crate::sessions::HookSession;
use crate::sessions::identity::HostProvider;

/// A pass's state as the lead sees it: a held pass reads as open once the lead's next input
/// is newer than the hold, a started ReviewQ message or a new Claude turn. Writes that see a
/// reopened pass store it (`resume_pass`). Uses the alias `p` for `review_passes`.
pub(crate) const EFFECTIVE_STATE: &str = "CASE WHEN p.state='waiting' AND (
      EXISTS(SELECT 1 FROM runs r JOIN messages m ON m.run_id=r.run_id AND m.session_key=r.lead_session_key
             WHERE r.run_id=p.run_id AND m.state='started' AND m.updated_at_ms>p.held_at_ms)
      OR EXISTS(SELECT 1 FROM runs r JOIN session_presence c ON c.session_key=r.lead_session_key
             WHERE r.run_id=p.run_id AND p.held_turn_id IS NOT NULL AND c.turn_id<>p.held_turn_id))
    THEN 'open' ELSE p.state END";

/// The target `wait_for_user` and `submit_review` store: the run, since neither names a record.
pub(crate) const RUN_TARGET: &str = "run";

/// The store's identity of one pass.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PassId(i64);

impl PassId {
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl TryFrom<i64> for PassId {
    type Error = InvalidId;

    /// Fails for zero and negative values.
    fn try_from(value: i64) -> Result<Self, Self::Error> {
        if value < 1 {
            return Err(InvalidId);
        }
        Ok(Self(value))
    }
}

/// The run's pass that is not closed: what it owes and for which discussions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenPass {
    pub id: PassId,
    pub kind: PassKind,
    /// `Open` or `Waiting`.
    pub state: PassState,
    /// The frozen batch of a selected-thread pass.
    pub batch: Option<FrozenBatch>,
    /// The question the last `wait_for_user` asked: the one a waiting pass waits on, or, once
    /// the lead's next turn reopened the pass, the one it asked before. `None` when the pass
    /// was never held.
    pub question: Option<String>,
}

/// The selected-thread batch a pass closes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrozenBatch {
    pub id: String,
    /// The source SHA the batch froze. It is the reviewed revision of the version that closes
    /// the pass.
    pub checked_sha: GitSha,
    pub target_sha: Option<GitSha>,
    /// The selected discussions, each owed one assessment.
    pub discussion_ids: Vec<String>,
}

/// `wait_for_user`: the pass it paused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HoldReceipt {
    pub pass: PassKind,
    /// Records of the run with a change no published version shows yet.
    pub unpublished: u32,
}

/// A host's stop hook asking whether the session's turn may end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GateRequest {
    pub session: HookSession,
    pub turn: Option<TurnId>,
    /// The host's `stopHookActive`: this stop follows a block.
    pub stop_hook_active: bool,
}

/// The gate's decision and what a block reason names.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GateAnswer {
    pub decision: GateDecision,
    pub pass: Option<OpenPass>,
    pub active_findings: u32,
}

/// What the read-back after compaction shows the lead.
#[derive(Debug)]
pub struct ReadBack {
    pub pass: Option<OpenPass>,
    /// Every active finding, newest change first.
    pub findings: Vec<FindingLine>,
}

/// The run's pass that is not closed, as `EFFECTIVE_STATE` reads it.
pub(crate) struct PassRow {
    pub(crate) id: PassId,
    pub(crate) kind: PassKind,
    pub(crate) state: PassState,
    /// The draft sequence when it opened.
    pub(crate) opened_sequence: i64,
    /// The ordinal of the run's last accepted tool call when it opened.
    pub(crate) opened_call: i64,
    pub(crate) batch: Option<String>,
    /// The turn the stop gate last answered for this pass.
    pub(crate) gate_turn: Option<String>,
    /// How many times the stop gate blocked `gate_turn`.
    pub(crate) stop_blocks: u8,
    /// The question the last `wait_for_user` stored: the one a waiting pass waits on, or, once
    /// the lead's next turn reopened the pass, the one it asked before.
    question: Option<String>,
}

/// Holds the run's open pass with `question`, the question the user must answer, until the
/// lead's next turn starts. Completes no assessment and lets the turn end.
///
/// Fails with a root field error when no pass is open, or when the call does not come from
/// the run's lead: from a child, or from a session the store attributes to no run. Other store
/// errors pass through.
pub async fn wait_for_user(
    reports: &Reports<'_>,
    provider: HostProvider,
    caller: CallerLookup,
    input: WaitForUser,
) -> Result<HeldReceipt, Error> {
    let held = reports
        .hold_pass(provider, caller, input.question)
        .await?
        .ok_or_else(|| {
            root(
                "No review is open, so there is nothing to pause. Ask your question in your reply instead.",
            )
        })?;
    Ok(HeldReceipt {
        pass: held.pass,
        unpublished: u64::from(held.unpublished),
    })
}

/// Answers a host's stop hook. The store applies `rules::gate` to its stored facts and records
/// the block count. Returns the block reason the host shows the model, or `None` to let the
/// turn end.
pub async fn gate(reports: &Reports<'_>, request: GateRequest) -> Result<Option<String>, Error> {
    let answer = reports.answer_gate(request).await?;
    Ok(block_reason(&answer))
}

/// The reason for a block, in under 600 characters plus a question the lead asked before the
/// pass reopened: how many findings are saved, what each of the two calls does, and that one
/// of them is owed before the turn ends. `None` for a release.
fn block_reason(answer: &GateAnswer) -> Option<String> {
    let GateDecision::Block { .. } = answer.decision else {
        return None;
    };
    let owed = answer.pass.as_ref().map_or_else(
        || {
            format!(
                "Call {}, which shows the user what is saved, or {} if the review must wait for the user's reply.",
                Tool::SubmitReview.as_str(),
                Tool::WaitForUser.as_str()
            )
        },
        owed,
    );
    Some(format!(
        "This review is not submitted yet, and {}. {owed} Make one of these calls before you stop.",
        findings_saved(answer.active_findings)
    ))
}

/// `no finding is saved yet`, `1 finding is saved` or `{count} findings are saved`.
pub(super) fn findings_saved(count: u32) -> String {
    match count {
        0 => "no finding is saved yet".to_owned(),
        1 => "1 finding is saved".to_owned(),
        count => format!("{count} findings are saved"),
    }
}

/// What `pass` owes, for an agent. While it waits: the question the lead asked, quoted as data
/// on one line, and the closing call once the user replies. Once the lead's next turn reopened
/// it after a hold: that question again, the closing call if the lead has the answer and
/// `wait_for_user` again if it still waits. While it is open and was never held: the closing
/// call with what it needs and that only it publishes, and `wait_for_user` for a review that
/// must wait on the user, which publishes nothing. The gate, the read-back and `read_draft`'s
/// open pass all state it in these words.
pub fn owed(pass: &OpenPass) -> String {
    let closing = closing_call(pass);
    let wait = Tool::WaitForUser.as_str();
    match (pass.state, &pass.question) {
        (PassState::Waiting, Some(question)) => {
            let mut sentence = asked(question, "");
            let _ = write!(sentence, ". Once the user replies, {closing}.");
            sentence
        }
        (PassState::Waiting, None) => {
            format!("Once the user replies to your question, {closing}.")
        }
        (PassState::Open | PassState::Closed, Some(question)) => {
            let mut sentence = asked(question, " earlier");
            let _ = write!(
                sentence,
                ". If you now have the answer, {closing}: only that call shows the user what is saved. If the review still waits for the answer, call {wait} again with that question and ask it in your reply as well."
            );
            sentence
        }
        (PassState::Open | PassState::Closed, None) => format!(
            "{}: only that call shows the user what is saved. If the review must wait for the user's answer to a question, call {wait} with that question instead and ask it in your reply as well; {wait} publishes nothing and only records that the review is waiting.",
            capitalized(&closing)
        ),
    }
}

/// `You asked the user this{when} with wait_for_user, quoted as you wrote it: "…"`.
fn asked(question: &str, when: &str) -> String {
    let mut sentence = format!(
        "You asked the user this{when} with {}, quoted as you wrote it: ",
        Tool::WaitForUser.as_str()
    );
    // The tool input already bounds the question, so it is quoted whole.
    push_quoted(&mut sentence, question, usize::MAX);
    sentence
}

/// The closing call `pass` owes, as an instruction: `call submit_review with …`. A full
/// review needs a verdict, the reviewed commit and the required sections saved; a
/// selected-thread check needs one assessment per selected discussion. Either needs a proposed
/// comment on each finding still open.
fn closing_call(pass: &OpenPass) -> String {
    let submit = Tool::SubmitReview.as_str();
    let needs = match pass.kind {
        PassKind::FullReview => format!(
            "your verdict and the reviewed commit, with {} saved",
            sections::named(&sections::REQUIRED_NOTES).unwrap_or_default()
        ),
        PassKind::SelectedThreads => {
            match pass.batch.as_ref().map(|batch| batch.discussion_ids.len()) {
                Some(1) => "one assessment for the selected discussion".to_owned(),
                Some(count) => {
                    format!("one assessment for each of the {count} selected discussions")
                }
                None => "one assessment for each selected discussion".to_owned(),
            }
        }
    };
    format!("call {submit} with {needs} and a proposedComment on each finding still open")
}

pub(crate) fn current(db: &Connection, run: &str) -> Result<Option<PassRow>, Error> {
    let sql = format!(
        "SELECT p.pass_id, p.kind, {EFFECTIVE_STATE}, p.opened_sequence, p.batch_id, p.stop_turn_id,
           p.stop_blocks, p.opened_call, p.question
         FROM review_passes p WHERE p.run_id=?1 AND p.state<>'closed'"
    );
    let mut statement = db.prepare_cached(&sql)?;
    let mut rows = statement.query([run])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let state = text(row, 2)?
        .parse::<PassState>()
        .map_err(|_| Error::Internal)?;
    Ok(Some(PassRow {
        id: PassId::try_from(row.get::<_, i64>(0)?).map_err(|_| Error::Internal)?,
        kind: text(row, 1)?
            .parse::<PassKind>()
            .map_err(|_| Error::Internal)?,
        state,
        opened_sequence: row.get(3)?,
        batch: row.get(4)?,
        gate_turn: row.get(5)?,
        stop_blocks: u8::try_from(row.get::<_, i64>(6)?).map_err(|_| Error::Internal)?,
        opened_call: row.get(7)?,
        question: row.get(8)?,
    }))
}

pub(crate) fn current_id(db: &Connection, run: &str) -> Result<Option<i64>, Error> {
    Ok(db
        .prepare_cached("SELECT pass_id FROM review_passes WHERE run_id=?1 AND state<>'closed'")?
        .query_row([run], |row| row.get(0))
        .optional()?)
}

/// The run's pass that is not closed, with its frozen batch.
pub(crate) fn open_pass(db: &Connection, run: &str) -> Result<Option<OpenPass>, Error> {
    current(db, run)?.map(|row| describe(db, &row)).transpose()
}

pub(crate) fn describe(db: &Connection, row: &PassRow) -> Result<OpenPass, Error> {
    let batch = match &row.batch {
        Some(batch) => {
            let manifest = frozen(db, batch)?;
            let mut discussion_ids: Vec<String> = Vec::new();
            for member in manifest.observations {
                if !discussion_ids.contains(&member.discussion_id) {
                    discussion_ids.push(member.discussion_id);
                }
            }
            Some(FrozenBatch {
                id: manifest.batch_id,
                checked_sha: parse(&manifest.source_sha)?,
                target_sha: manifest.target_sha.as_deref().map(parse).transpose()?,
                discussion_ids,
            })
        }
        None => None,
    };
    Ok(OpenPass {
        id: row.id,
        kind: row.kind,
        state: row.state,
        batch,
        question: row.question.clone(),
    })
}

/// Opens the full-review pass of a record write, unless the run already has a pass that is
/// not closed.
pub(crate) fn open_for_record(
    db: &Connection,
    run: &str,
    opened_sequence: u64,
    time: i64,
) -> Result<(), Error> {
    db.prepare_cached(&format!(
        "INSERT INTO review_passes(run_id, kind, state, opened_sequence, opened_call,
           lead_started_at_ms)
         VALUES(?1, ?2, 'open', ?3, {}, ?4) ON CONFLICT DO NOTHING",
        tool_calls::last_ordinal("?1")
    ))?
    .execute(params![
        run,
        PassKind::FullReview.as_str(),
        i64::try_from(opened_sequence).map_err(|_| Error::Internal)?,
        time
    ])?;
    Ok(())
}

/// Opens the full-review pass of a launch that just became confirmed. Inside the launch's
/// confirmation transaction; opens nothing when the launch is not confirmed or bound to a run.
pub(crate) fn open_for_launch(db: &Connection, launch: &str, time: i64) -> Result<(), Error> {
    let started = started_at_open("l.run_id", "?3");
    let call = tool_calls::last_ordinal("l.run_id");
    db.prepare_cached(&format!(
        "INSERT INTO review_passes(run_id, kind, state, opened_sequence, opened_call,
           lead_started_at_ms)
         SELECT l.run_id, ?2, 'open',
           coalesce((SELECT sequence FROM report_drafts s WHERE s.run_id=l.run_id), 0), {call}, {started}
         FROM launch_attempts l WHERE l.id=?1 AND l.state='confirmed' AND l.run_id IS NOT NULL
         ON CONFLICT DO NOTHING"
    ))?
    .execute(params![launch, PassKind::FullReview.as_str(), time])?;
    Ok(())
}

/// Opens the selected-thread pass of a batch the lead just started, and ends the pass of the
/// predecessor batch whose records it takes over. Inside the delivery's transaction.
pub(crate) fn open_for_batch(
    db: &Connection,
    review: &ReviewId,
    batch: &str,
    time: i64,
) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE review_passes SET state='closed'
         WHERE run_id=(SELECT run_id FROM followup_batches WHERE review_id=?1 AND batch_id=?2)
           AND kind='selected_threads' AND state<>'closed'",
    )?
    .execute(params![review.as_str(), batch])?;
    let started = started_at_open("b.run_id", "?4");
    let call = tool_calls::last_ordinal("b.run_id");
    db.prepare_cached(&format!(
        "INSERT INTO review_passes(run_id, kind, state, review_id, batch_id, opened_sequence,
           opened_call, lead_started_at_ms)
         SELECT b.run_id, ?3, 'open', b.review_id, b.batch_id,
           coalesce((SELECT sequence FROM report_drafts s WHERE s.run_id=b.run_id), 0), {call}, {started}
         FROM followup_batches b WHERE b.review_id=?1 AND b.batch_id=?2 AND b.state='executing'
         ON CONFLICT DO NOTHING"
    ))?
    .execute(params![
        review.as_str(),
        batch,
        PassKind::SelectedThreads.as_str(),
        time
    ])?;
    Ok(())
}

/// Ends every pass of a review that is no longer open. Inside the refresh that saw it end.
pub(crate) fn close_for_archive(db: &Connection, review: &ReviewId) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE review_passes SET state='closed'
         WHERE state<>'closed' AND run_id IN (SELECT run_id FROM runs WHERE review_id=?1)",
    )?
    .execute([review.as_str()])?;
    Ok(())
}

/// Ends the pass a publish closes. Inside the publish's transaction.
pub(crate) fn close_for_publish(db: &Connection, pass: PassId) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE review_passes SET state='closed' WHERE pass_id=?1 AND state<>'closed'",
    )?
    .execute([pass.get()])?;
    Ok(())
}

/// The run's lead started a turn, as its stored state shows: the open pass records that its
/// lead started, and a held pass reopens. Inside the transaction that stores the lead's state.
/// A hold records its lead as working first, so the state that follows the holding turn is a
/// change only once the lead was seen out of that turn.
pub(crate) fn lead_started(db: &Connection, run: &str, time: i64) -> Result<(), Error> {
    mark_started(db, run, time)?;
    resume_pass(db, run, None, true)
}

/// The open pass records that its lead started, once: the lead started a turn, called, or
/// failed. Settling waits for it.
pub(crate) fn mark_started(db: &Connection, run: &str, time: i64) -> Result<(), Error> {
    db.prepare_cached(
        "UPDATE review_passes SET lead_started_at_ms=?2
         WHERE run_id=?1 AND state<>'closed' AND lead_started_at_ms IS NULL",
    )?
    .execute(params![run, time])?;
    Ok(())
}

/// A lead call or a lead stop request on `run`: the lead has started a turn for the open
/// pass, and a held pass reopens when this is a turn other than the one that held it.
pub(crate) fn lead_seen(
    db: &Connection,
    run: &str,
    turn: Option<&TurnId>,
    time: i64,
) -> Result<(), Error> {
    mark_started(db, run, time)?;
    resume_pass(db, run, turn, false)
}

/// Stores the reopening of a held pass: the lead's stored activity started a new turn
/// (`input`), its next input is newer than the hold, or it calls in a turn other than the one
/// that held it. The pass keeps the question it asked, so what it owes can name it. A batch
/// still waiting for the lead keeps its slot again.
pub(crate) fn resume_pass(
    db: &Connection,
    run: &str,
    turn: Option<&TurnId>,
    input: bool,
) -> Result<(), Error> {
    let sql = format!(
        "UPDATE review_passes AS p SET state='open', held_turn_id=NULL
         WHERE p.run_id=?1 AND p.state<>'closed' AND p.state='waiting'
           AND (?3 OR (?2 IS NOT NULL AND p.held_turn_id IS NOT NULL AND ?2<>p.held_turn_id)
             OR {EFFECTIVE_STATE}='open')
         RETURNING review_id, batch_id"
    );
    let reopened = db
        .prepare_cached(&sql)?
        .query_row(params![run, turn.map(|turn| turn.as_str()), input], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })
        .optional()?;
    if let Some((Some(review), Some(batch))) = reopened {
        resume_batch(db, &review, &batch)?;
    }
    Ok(())
}

/// `wait_for_user`: holds the open pass until the lead's next turn and raises the question once
/// per hold. The call proves its turn is running, so the lead is stored as working unless it
/// already is or is blocked; the host's later sight of the same turn is then no change and
/// cannot reopen the hold. A repeat while the pass still waits keeps the hold and updates its
/// question.
pub(crate) fn hold_pass(
    tx: &mut WriteTransaction<'_>,
    provider: HostProvider,
    lookup: &CallerLookup,
    question: &str,
) -> Result<Option<HoldReceipt>, Error> {
    let db = &**tx;
    let caller = refusals::caller(db, provider, lookup, Tool::WaitForUser)?;
    if let Some((stored, _)) = tool_calls::replay(db, &caller, Tool::WaitForUser, RUN_TARGET)? {
        return tool_calls::hold_from(&stored);
    }
    let lead = &caller.lead;
    let run = lead.run_id().as_str();
    let time = unix_millis().ok_or(Error::Internal)?;
    lead_seen(db, run, caller.turn.as_ref(), time)?;
    let working = lead_working(db, run)?;
    let receipt = match current(db, run)? {
        None => None,
        Some(row) => {
            let held_at: i64 = db
                .prepare_cached(
                    "UPDATE review_passes SET question=?4,
                       held_turn_id=CASE WHEN state='waiting' THEN coalesce(held_turn_id, ?2) ELSE ?2 END,
                       held_at_ms=CASE WHEN state='waiting' THEN held_at_ms ELSE ?3 END,
                       state='waiting'
                     WHERE pass_id=?1 RETURNING held_at_ms",
                )?
                .query_row(
                    params![
                        row.id.get(),
                        caller.turn.as_ref().map(|turn| turn.as_str()),
                        time,
                        question
                    ],
                    |row| row.get(0),
                )?;
            if let Some(batch) = &row.batch {
                hold_executing_batch(db, batch)?;
            }
            Some((
                HoldReceipt {
                    pass: row.kind,
                    unpublished: unpublished(db, run)?,
                },
                format!("{}:{}:{held_at}", Tool::WaitForUser.as_str(), row.id.get()),
            ))
        }
    };
    let (receipt, occurrence) = receipt.unzip();
    let result = tool_calls::hold_json(receipt.as_ref());
    tool_calls::store(
        db,
        &caller,
        Tool::WaitForUser,
        RUN_TARGET,
        sequence(db, run)?,
        &result,
    )?;
    if let Some(hold) = occurrence {
        let notice = ReportNotice::NeedsInput;
        let occurrence = notice.occurrence(&hold);
        let notification = record_notification(
            db,
            Observation {
                source: NotificationSource::Report,
                occurrence_id: occurrence.clone(),
                kind: notice.kind(),
                review: lead.review_id().clone(),
                run: Some(lead.run_id().clone()),
                session: Some(lead.session_key().clone()),
                event_ref: Some(occurrence),
                label: notice.label().to_owned(),
                occurred_at_ms: time,
                desktop_episode: None,
            },
        )?;
        let (review, run) = (lead.review_id().clone(), lead.run_id().clone());
        publish(tx, notification.as_slice())?;
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Queue,
                ResourceKey::Followup(Some(review.clone())),
                ResourceKey::Review(Some(review)),
                ResourceKey::Run(Some(run)),
            ],
        )?;
    } else if working {
        queue::advance(tx)?;
        crate::events::record(
            tx,
            &[
                ResourceKey::Queue,
                ResourceKey::Run(Some(lead.run_id().clone())),
            ],
        )?;
    }
    Ok(receipt)
}

/// The lead's own accepted record write proves its turn is running, so a stored `idle` or
/// `failed` state, observed before the call, says nothing now: it becomes unknown, through the
/// one activity writer, until the host reports the lead again. Unknown rather than working,
/// because a change to working starts a turn and would reopen a hold made earlier in this
/// same turn. A lead stored as working, blocked or unknown is left alone. Returns whether the
/// stored activity changed.
pub(crate) fn lead_calling(db: &Connection, run: &str) -> Result<bool, Error> {
    let lead: Option<String> = db
        .prepare_cached(
            "SELECT s.session_key FROM runs r JOIN sessions s ON s.session_key=r.lead_session_key
             WHERE r.run_id=?1 AND s.state IN ('idle','failed')",
        )?
        .query_row([run], |row| row.get(0))
        .optional()?;
    match lead {
        Some(session) => {
            crate::sessions::session_state::record_session_state(db, &session, None, false)
        }
        None => Ok(false),
    }
}

/// The open time when the lead of the run in `run` is already stored as working or blocked,
/// else NULL: a lead seen in its turn before the pass opened has started the pass. A lead
/// still idle, as registration left it, has not. `time` names the open time's parameter.
fn started_at_open(run: &str, time: &str) -> String {
    format!(
        "(SELECT {time} FROM runs r JOIN sessions s ON s.session_key=r.lead_session_key
          WHERE r.run_id={run} AND s.state IN ('working','blocked'))"
    )
}

/// Stores the run's lead as working, through the one activity writer, unless it is already
/// working or blocked. Returns whether the stored activity changed.
fn lead_working(db: &Connection, run: &str) -> Result<bool, Error> {
    let lead: Option<(String, bool)> = db
        .prepare_cached(
            "SELECT s.session_key, s.questions_pending FROM runs r
             JOIN sessions s ON s.session_key=r.lead_session_key
             WHERE r.run_id=?1 AND coalesce(s.state, '') NOT IN ('working','blocked')",
        )?
        .query_row([run], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    match lead {
        Some((session, questions)) => crate::sessions::session_state::record_session_state(
            db,
            &session,
            Some("working"),
            questions,
        ),
        None => Ok(false),
    }
}
