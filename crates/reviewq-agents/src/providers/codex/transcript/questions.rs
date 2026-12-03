//! The questions Codex asks through its answer tool, read from the rollout: their forms for
//! the question routes, the proof before an answer is sent, the question parts of a page, and
//! the turn a question opening belongs to.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::sessions::identity::HostProvider;
use reviewq_core::sessions::request_id;
use reviewq_core::sessions::{
    ObservedAsyncQuestion, Question, QuestionAnchor, QuestionForm, QuestionKey, QuestionStatus,
};
use reviewq_core::transcripts::file::json::{date, invalid};
use reviewq_core::transcripts::file::records::{
    MAX_CONTENT_BLOCKS, Message, Part, ReadMode, Record, Text, Window,
};
use reviewq_core::transcripts::file::{
    Cancel, FileSource, FileTranscripts, locate, position, reader, records,
};
use reviewq_core::transcripts::{
    SourceAnchor, TranscriptSession, VisibleKind, VisiblePartKind, tools,
};
use reviewq_protocol::ids::{AgentSessionId, InputId, ReportHash, TurnId};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use super::envelope::{self, ResponseType};
use super::{CODEX, turns};
use crate::providers::codex::questions::{ASYNC_FORM_BYTES, AsyncQuestions, QUESTION_TOOL};

const MAX_FORMS: usize = 8;
const ANSWER_BYTES: u64 = 384 * 1024;
const DISCOVERY_BYTES: u64 = 256 * 1024;
const DISCOVERY_RECORDS: usize = 256;
const NATIVE_LOCATOR_BYTES: u64 = 2 * 1024 * 1024;
const PROOF_BYTES: u64 = 64 * 1024 * 1024;
const PROOF_RECORDS: usize = 16_384;
const ANSWER_PREFIX: &str = "Answer to Codex question (";

pub(super) const QUESTION_TURN_BYTES: u64 = 16 * 1024 * 1024;
const INLINE_QUESTION_BYTES: u64 = 42 * 1024;

/// The questions Codex sessions ask, read from their rollout files in the file reads' slots.
pub struct CodexQuestionReads {
    file: Arc<FileTranscripts>,
}

impl CodexQuestionReads {
    pub fn new(file: Arc<FileTranscripts>) -> Self {
        Self { file }
    }

    /// The forms of the `known` questions, from `request` when the caller names one.
    pub async fn async_questions(
        &self,
        session: TranscriptSession,
        known: Vec<ObservedAsyncQuestion>,
        request: Option<String>,
    ) -> Result<Vec<QuestionForm>, Error> {
        let unavailable: Vec<_> = known.iter().map(unverified).collect();
        match self
            .file
            .inspect(session, move |source, cancel| {
                read(&source, &known, request.as_deref(), cancel)
            })
            .await
        {
            Ok(Some(forms)) => Ok(forms),
            Ok(None) => Ok(unavailable),
            Err(_) if !unavailable.is_empty() => Ok(unavailable),
            Err(error) => Err(error),
        }
    }

    /// The form of one question, proven against the file, before it is answered.
    pub fn prove_async_question(
        &self,
        session: TranscriptSession,
        evidence: ObservedAsyncQuestion,
    ) -> impl Future<Output = Result<Option<QuestionForm>, Error>> + Send + '_ {
        self.file.inspect(session, move |source, cancel| {
            prove(&source, &evidence, cancel)
        })
    }
}

/// A rollout row as the question reads parse it whole.
#[derive(Deserialize)]
struct Row {
    #[serde(rename = "type")]
    kind: String,
    timestamp: Option<String>,
    payload: Event,
}

#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    thread_id: String,
    turn_id: String,
    item: Item,
}

#[derive(Deserialize)]
struct Item {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    delivery: Option<String>,
    moderation: Option<serde::de::IgnoredAny>,
    questions: Option<AsyncQuestions>,
    #[serde(default)]
    content: Vec<Content>,
}

#[derive(Deserialize)]
struct Content {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

struct Observation {
    evidence: ObservedAsyncQuestion,
    questions: Vec<Question>,
    end: u64,
}

impl Observation {
    fn located(self, source: &FileSource, state: QuestionStatus) -> QuestionForm {
        let mut form = self.evidence.form(state);
        let anchor = self.evidence.key.anchor;
        let file = position::file_position(&source.file, anchor.opening, self.end).ok();
        form.locator = file.map(|file| SourceAnchor {
            generation: anchor.generation,
            file,
        });
        form.questions = self.questions;
        form
    }
}

struct ReplyProof {
    opening: u64,
    address: String,
    answered: Option<bool>,
}

impl ReplyProof {
    fn new(key: &QuestionKey) -> Self {
        Self {
            opening: key.anchor.opening,
            address: address(key),
            answered: None,
        }
    }
}

pub async fn observe_async_questions(
    session: TranscriptSession,
    started_at_ms: i64,
    known: Vec<ObservedAsyncQuestion>,
) -> Result<Vec<ObservedAsyncQuestion>, Error> {
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    tokio::task::spawn_blocking(move || match locate::open(&CODEX, &session, &cancel)? {
        Some(source) => observe(&source, started_at_ms, &known, &cancel),
        None => Ok(Vec::new()),
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub async fn locate_question_forms(
    session: TranscriptSession,
    path: PathBuf,
    forms: &mut [QuestionForm],
) {
    let wanted = forms
        .iter()
        .map(|form| (form.turn.clone(), form.item.clone()))
        .collect::<Vec<_>>();
    if wanted.is_empty()
        || session
            .source
            .as_ref()
            .is_some_and(|source| source.as_path() != path)
    {
        return;
    }
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    let lookup = tokio::task::spawn_blocking(move || {
        let source = locate::verify(
            &CODEX,
            &session.binding,
            session.parent.as_ref(),
            &path,
            &cancel,
        )?
        .ok_or(Error::NotFound)?;
        question_locations(&source, &wanted, &cancel)
    });
    if let Ok(Ok(mut found)) = lookup.await {
        for form in forms {
            form.locator = found.remove(&(form.turn.clone(), form.item.clone()));
        }
    }
}

pub async fn verify_pending_async_question(
    mut session: TranscriptSession,
    path: std::path::PathBuf,
    mut evidence: ObservedAsyncQuestion,
) -> Result<bool, Error> {
    if evidence.state != reviewq_core::sessions::QuestionStatus::Submitting {
        return Err(Error::PreconditionFailed);
    }
    let stopped = Cancel::new();
    let cancel = stopped.flag();
    let source =
        reviewq_utils::fs::AbsolutePath::from_canonical(path).map_err(|_| Error::Conflict)?;
    if session.source.as_ref().is_some_and(|path| path != &source) {
        return Err(Error::Conflict);
    }
    session.source = Some(source);
    evidence.state = reviewq_core::sessions::QuestionStatus::Pending;
    tokio::task::spawn_blocking(move || {
        let source = locate::open(&CODEX, &session, &cancel)?.ok_or(Error::Unavailable)?;
        let form = prove(&source, &evidence, &cancel)?;
        match form.state {
            reviewq_core::sessions::QuestionStatus::Pending
                if !form.questions.iter().any(|q| q.secret) =>
            {
                Ok(true)
            }
            reviewq_core::sessions::QuestionStatus::Answered => Ok(false),
            _ => Err(Error::Forbidden),
        }
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(super) fn inline_questions<R: Read>(
    reader: &mut JsonStreamReader<R>,
) -> Result<Option<Vec<Question>>, Error> {
    if reader.peek().map_err(invalid)? != ValueType::Array {
        reader.skip_value().map_err(invalid)?;
        return Ok(None);
    }
    let body = tools::body(reader, window(INLINE_QUESTION_BYTES as usize), None)?;
    if body.bytes > INLINE_QUESTION_BYTES {
        // The detailed question endpoint can return an independently verified
        // body. Keep the native row usable within the history page budget.
        return Ok(Some(Vec::new()));
    }
    Ok(serde_json::from_slice::<AsyncQuestions>(&body.picked)
        .ok()
        .and_then(AsyncQuestions::project))
}

pub(super) fn delivery<R: Read>(
    reader: &mut JsonStreamReader<R>,
    item: &mut Message,
) -> Result<(), Error> {
    let kind = reader.peek().map_err(invalid)?;
    item.delivered = kind != ValueType::Null;
    if kind == ValueType::String {
        let body = tools::body(reader, window(5), None)?;
        item.async_delivery = body.bytes == 5 && body.picked == b"async";
        Ok(())
    } else {
        reader.skip_value().map_err(invalid)
    }
}

pub(super) fn attach(event: &mut envelope::Event, thread: &AgentSessionId, first_part: u16) {
    let item = &mut event.item;
    let (Some(turn), Some(id)) = (event.turn.as_deref(), item.id.as_deref()) else {
        return;
    };
    if !item.async_delivery || item.moderated || turn.parse::<TurnId>().is_err() {
        return;
    }
    if let Some(mut questions) = item.questions.take()
        && item.next_part.is_none()
        && first_part <= MAX_CONTENT_BLOCKS
    {
        if first_part == 0 && item.parts.is_empty() && item.text.bytes > 0 {
            item.parts.push(Part {
                index: 0,
                kind: VisiblePartKind::Text(VisibleKind::Assistant),
                body: item.text.clone(),
            });
        }
        questions.retain(|question| !question.secret);
        item.parts.push(Part {
            index: MAX_CONTENT_BLOCKS,
            kind: VisiblePartKind::UserQuestion {
                request: request_id(thread.as_str(), turn, id),
                questions,
                outcome: None,
            },
            body: Text::default(),
        });
    }
}

pub(super) fn question_opening(
    event: &mut envelope::Event,
    thread: &AgentSessionId,
) -> Option<Message> {
    if ResponseType::of(event.kind.as_deref()) != ResponseType::FunctionCall
        || event.tool.as_deref() != Some(QUESTION_TOOL)
        || event
            .thread
            .as_deref()
            .is_some_and(|id| id != thread.as_str())
        || event
            .turn
            .as_deref()
            .is_some_and(|turn| turn.parse::<TurnId>().is_err())
    {
        return None;
    }
    Some(Message {
        id: event.call.take(),
        native_question: true,
        ..Message::default()
    })
}

pub(super) fn bind_question_turn(
    record: &mut Record,
    source: &FileSource,
    offset: u64,
    budget: &mut u64,
    cancel: &AtomicBool,
) -> bool {
    if !record.native_question {
        return true;
    }
    let Ok(Some(turn)) = turns::turn_before(source, offset, budget, cancel) else {
        return false;
    };
    if record
        .turn
        .as_ref()
        .is_some_and(|explicit| explicit.as_str() != turn)
    {
        return false;
    }
    let Ok(turn) = turn.parse::<TurnId>() else {
        return false;
    };
    record.parts.push(Part {
        index: 0,
        kind: VisiblePartKind::UserQuestion {
            request: request_id(
                source.session_id.as_str(),
                turn.as_str(),
                record.id.as_str(),
            ),
            questions: Vec::new(),
            outcome: None,
        },
        body: Text::default(),
    });
    record.turn = Some(turn);
    true
}

fn unverified(evidence: &ObservedAsyncQuestion) -> QuestionForm {
    evidence.form(unverified_state(evidence.state))
}

fn unverified_state(state: QuestionStatus) -> QuestionStatus {
    if state == QuestionStatus::Pending {
        QuestionStatus::Unavailable
    } else {
        state
    }
}

fn read(
    source: &FileSource,
    known: &[ObservedAsyncQuestion],
    request: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Vec<QuestionForm>, Error> {
    let generation = position::generation(source)?;
    let length = length(source)?;
    let mut lines = reader::Lines::new(&source.file, cancel);
    let mut forms = Vec::with_capacity(known.len());
    let mut candidates = Vec::new();
    let mut proofs = Vec::new();
    for evidence in known {
        let form = match exact(source, &mut lines, &generation, length, evidence) {
            Ok(Some(found)) => {
                if matches!(
                    evidence.state,
                    QuestionStatus::Pending
                        | QuestionStatus::Submitting
                        | QuestionStatus::Uncertain
                ) {
                    let can_be_pending = evidence.state == QuestionStatus::Pending
                        && evidence.key.anchor.generation == generation;
                    candidates.push((forms.len(), can_be_pending));
                    proofs.push(ReplyProof::new(&evidence.key));
                }
                found.located(source, unverified_state(evidence.state))
            }
            Ok(None) | Err(_) => unverified(evidence),
        };
        forms.push(form);
    }
    let discover = forms.len() < MAX_FORMS && (request.is_none() || forms.is_empty());
    if !discover && proofs.is_empty() {
        return Ok(forms);
    }
    let complete = match end(source, length, cancel) {
        Ok(complete) => complete,
        Err(_) if !forms.is_empty() => return Ok(forms),
        Err(error) => return Err(error),
    };
    if !proofs.is_empty() {
        let _ = check_replies(source, &mut lines, complete, &mut proofs);
        for ((index, can_be_pending), proof) in candidates.into_iter().zip(proofs) {
            let form = &mut forms[index];
            form.state = match proof.answered {
                Some(true) => QuestionStatus::Answered,
                Some(false) if can_be_pending && complete == length => QuestionStatus::Pending,
                _ => form.state,
            };
        }
    }
    if discover {
        let new = recent(source, cancel, &generation, complete);
        let new = match new {
            Ok(new) => new,
            Err(_) if !forms.is_empty() => return Ok(forms),
            Err(error) => return Err(error),
        };
        for found in new {
            if forms.len() == MAX_FORMS {
                break;
            }
            let key = &found.evidence.key;
            if request.is_none_or(|request| key.request == request)
                && !known.iter().any(|row| row.key.request == key.request)
            {
                let state = unverified_state(found.evidence.state);
                forms.push(found.located(source, state));
            }
        }
    }
    Ok(forms)
}

fn observe(
    source: &FileSource,
    started_at_ms: i64,
    known: &[ObservedAsyncQuestion],
    cancel: &AtomicBool,
) -> Result<Vec<ObservedAsyncQuestion>, Error> {
    let generation = position::generation(source)?;
    let complete = end(source, length(source)?, cancel)?;
    let mut evidence: Vec<_> = recent(source, cancel, &generation, complete)?
        .into_iter()
        .map(|found| found.evidence)
        .filter(|evidence| evidence.occurred_at_ms >= started_at_ms)
        .filter(|evidence| {
            !known
                .iter()
                .any(|row| row.key.request == evidence.key.request)
        })
        .collect();
    let mut lines = reader::Lines::new(&source.file, cancel);
    for item in known.iter().filter(|item| {
        matches!(
            item.state,
            QuestionStatus::Pending | QuestionStatus::Submitting | QuestionStatus::Uncertain
        ) && item.key.anchor.generation == generation
    }) {
        let Some(mut found) = exact(source, &mut lines, &generation, complete, item)? else {
            continue;
        };
        if answered_after(source, &mut lines, complete, &item.key).unwrap_or(false) {
            found.evidence.state = QuestionStatus::Answered;
            evidence.push(found.evidence);
        }
    }
    Ok(evidence)
}

fn question_locations(
    source: &FileSource,
    wanted: &[(TurnId, InputId)],
    cancel: &AtomicBool,
) -> Result<HashMap<(TurnId, InputId), SourceAnchor>, Error> {
    let generation = position::generation(source)?;
    let mut found = HashMap::new();
    let mut budget = NATIVE_LOCATOR_BYTES;
    let mut offset = reader::end_of_line(&source.file, length(source)?, &mut budget, cancel)?;
    let mut turn_budget = QUESTION_TURN_BYTES;
    let mut lines = reader::Lines::new(&source.file, cancel);
    for _ in 0..DISCOVERY_RECORDS {
        if offset == 0 || found.len() == wanted.len() {
            break;
        }
        let Ok(start) = lines.previous(offset - 1, &mut budget) else {
            break;
        };
        if let Ok(Some(mut row)) = records::read_record(
            source.format,
            lines.input(start, offset),
            &source.session_id,
            source.root_session.as_ref(),
            ReadMode::Window(Window {
                start: 0,
                limit: 0,
                part: None,
            }),
        ) && row.native_question
            && wanted.iter().any(|(_, item)| *item == row.id)
            && bind_question_turn(&mut row, source, start, &mut turn_budget, cancel)
            && let Some(turn) = row.turn
            && let Some(key) = wanted.iter().find(|(t, id)| *t == turn && *id == row.id)
            && let Ok(file) = position::file_position(&source.file, start, offset)
        {
            found.entry(key.clone()).or_insert_with(|| SourceAnchor {
                generation: generation.clone(),
                file,
            });
        }
        offset = start;
    }
    Ok(found)
}

fn prove(
    source: &FileSource,
    evidence: &ObservedAsyncQuestion,
    cancel: &AtomicBool,
) -> Result<QuestionForm, Error> {
    let generation = position::generation(source)?;
    if evidence.state != QuestionStatus::Pending {
        return Err(Error::PreconditionFailed);
    }
    if evidence.key.anchor.generation != generation {
        return Err(Error::StaleRevision);
    }
    let complete = length(source)?;
    if !position::boundary(&source.file, complete)? {
        return Err(Error::Unavailable);
    }
    let mut lines = reader::Lines::new(&source.file, cancel);
    let found =
        exact(source, &mut lines, &generation, complete, evidence)?.ok_or(Error::StaleRevision)?;
    let state = if answered_after(source, &mut lines, complete, &evidence.key)? {
        QuestionStatus::Answered
    } else {
        QuestionStatus::Pending
    };
    Ok(found.located(source, state))
}

fn length(source: &FileSource) -> Result<u64, Error> {
    Ok(source
        .file
        .metadata()
        .map_err(|_| Error::Unavailable)?
        .len())
}

fn end(source: &FileSource, length: u64, cancel: &AtomicBool) -> Result<u64, Error> {
    let mut budget = PROOF_BYTES;
    reader::end_of_line(&source.file, length, &mut budget, cancel)
}

fn exact(
    source: &FileSource,
    lines: &mut reader::Lines<'_>,
    generation: &str,
    length: u64,
    evidence: &ObservedAsyncQuestion,
) -> Result<Option<Observation>, Error> {
    let start = evidence.key.anchor.opening;
    if start >= length || !position::boundary(&source.file, start)? {
        return Ok(None);
    }
    let mut budget = ASYNC_FORM_BYTES;
    let end = match lines.next(start, length, &mut budget) {
        Ok(end) => end,
        Err(Error::PayloadTooLarge) => return Ok(None),
        Err(error) => return Err(error),
    };
    let bytes = raw_record(lines, start, end, ASYNC_FORM_BYTES)?;
    if bytes.len() as u64 != end - start || !bytes.ends_with(b"\n") {
        return Ok(None);
    }
    let Some(found) = observe_question(&bytes, source, generation, start) else {
        return Ok(None);
    };
    // The native opening survives a filesystem move. Compare every persisted
    // property of that opening except the physical generation.
    Ok((found.evidence.key.request == evidence.key.request
        && found.evidence.key.turn == evidence.key.turn
        && found.evidence.key.item == evidence.key.item
        && found.evidence.line_sha256 == evidence.line_sha256
        && found.evidence.occurred_at_ms == evidence.occurred_at_ms)
        .then_some(found))
}

fn recent(
    source: &FileSource,
    cancel: &AtomicBool,
    generation: &str,
    complete: u64,
) -> Result<Vec<Observation>, Error> {
    let mut output = Vec::new();
    let mut answers = HashSet::new();
    let mut seen = HashSet::new();
    let mut offset = complete;
    let mut budget = DISCOVERY_BYTES;
    let mut lines = reader::Lines::new(&source.file, cancel);
    for _ in 0..DISCOVERY_RECORDS {
        if offset == 0 || output.len() == MAX_FORMS {
            break;
        }
        let start = match lines.previous(offset - 1, &mut budget) {
            Ok(start) => start,
            Err(Error::PayloadTooLarge) => break,
            Err(error) => return Err(error),
        };
        if offset - start <= ANSWER_BYTES {
            let bytes = raw_record(&lines, start, offset, ANSWER_BYTES)?;
            if let Some(address) = answer_address(&bytes, source) {
                answers.insert(address);
            }
            if offset - start <= ASYNC_FORM_BYTES
                && let Some(mut found) = observe_question(&bytes, source, generation, start)
                && seen.insert(found.evidence.key.request.clone())
            {
                if answers.contains(&address(&found.evidence.key)) {
                    found.evidence.state = QuestionStatus::Answered;
                }
                output.push(found);
            }
        }
        offset = start;
    }
    Ok(output)
}

fn answered_after(
    source: &FileSource,
    lines: &mut reader::Lines<'_>,
    complete: u64,
    key: &QuestionKey,
) -> Result<bool, Error> {
    let mut proof = ReplyProof::new(key);
    check_replies(source, lines, complete, std::slice::from_mut(&mut proof))?;
    proof.answered.ok_or(Error::Unavailable)
}

fn check_replies(
    source: &FileSource,
    lines: &mut reader::Lines<'_>,
    complete: u64,
    proofs: &mut [ReplyProof],
) -> Result<(), Error> {
    let mut offset = complete;
    let mut budget = PROOF_BYTES;
    for _ in 0..PROOF_RECORDS {
        if offset == 0 {
            break;
        }
        let start = lines.previous(offset - 1, &mut budget)?;
        if proofs
            .iter()
            .any(|proof| proof.answered.is_none() && start > proof.opening)
            && offset - start <= ANSWER_BYTES
        {
            let bytes = raw_record(lines, start, offset, ANSWER_BYTES)?;
            if let Some(address) = answer_address(&bytes, source) {
                for proof in proofs.iter_mut() {
                    if proof.answered.is_none() && start > proof.opening && proof.address == address
                    {
                        proof.answered = Some(true);
                    }
                }
            }
        }
        for proof in proofs.iter_mut() {
            if proof.answered.is_none() && start <= proof.opening {
                proof.answered = Some(false);
            }
        }
        if proofs.iter().all(|proof| proof.answered.is_some()) {
            return Ok(());
        }
        offset = start;
    }
    Err(Error::Unavailable)
}

fn answer_address(bytes: &[u8], source: &FileSource) -> Option<String> {
    let record = event(bytes, source, b"UserMessage")?;
    if record.payload.item.kind != "UserMessage" {
        return None;
    }
    let [input] = record.payload.item.content.as_slice() else {
        return None;
    };
    if input.kind != "text" {
        return None;
    }
    let (address, body) = input
        .text
        .as_deref()?
        .strip_prefix(ANSWER_PREFIX)?
        .split_once("):\n\n")?;
    (!address.is_empty() && address.len() <= 513 && !body.trim().is_empty())
        .then(|| address.to_owned())
}

fn address(key: &QuestionKey) -> String {
    format!("{}:{}", key.turn, key.item)
}

fn raw_record(
    lines: &reader::Lines<'_>,
    start: u64,
    end: u64,
    limit: u64,
) -> Result<Vec<u8>, Error> {
    let mut bytes = Vec::new();
    lines
        .input(start, end)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Unavailable)?;
    if bytes.len() as u64 > limit {
        return Err(Error::PayloadTooLarge);
    }
    Ok(bytes)
}

fn event(bytes: &[u8], source: &FileSource, marker: &[u8]) -> Option<Row> {
    if source.format.agent() != HostProvider::Codex
        || !bytes.windows(marker.len()).any(|bytes| bytes == marker)
    {
        return None;
    }
    let record: Row = serde_json::from_slice(bytes).ok()?;
    (record.kind == "event_msg"
        && record.payload.kind == "item_completed"
        && record.payload.thread_id == source.session_id.as_str()
        && !record.payload.turn_id.is_empty()
        && record.payload.item.moderation.is_none())
    .then_some(record)
}

fn observe_question(
    bytes: &[u8],
    source: &FileSource,
    generation: &str,
    start: u64,
) -> Option<Observation> {
    let record = event(bytes, source, b"AgentMessage")?;
    let event = record.payload;
    if event.item.kind != "AgentMessage" || event.item.delivery.as_deref() != Some("async") {
        return None;
    }
    let questions = event.item.questions?.project()?;
    let key = QuestionKey {
        request: request_id(&event.thread_id, &event.turn_id, &event.item.id),
        turn: event.turn_id.parse().ok()?,
        item: event.item.id.parse().ok()?,
        anchor: QuestionAnchor {
            generation: generation.to_owned(),
            opening: start,
        },
    };
    Some(Observation {
        evidence: ObservedAsyncQuestion {
            key,
            line_sha256: ReportHash::from_sha256(Sha256::digest(bytes).into()),
            occurred_at_ms: date(record.timestamp)?,
            state: QuestionStatus::Pending,
        },
        questions,
        end: start + bytes.len() as u64,
    })
}

fn window(limit: usize) -> Window {
    Window {
        start: 0,
        limit,
        part: None,
    }
}

#[cfg(test)]
mod tests;
