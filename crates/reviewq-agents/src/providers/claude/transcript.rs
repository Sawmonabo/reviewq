//! The transcript files of Claude Code: where it keeps them, which row proves a session, how
//! each row reads, and how each row's tool parts are proven.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::io::{BufReader, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::providers::agents::transcript::{FileLayout, ToolProof, TranscriptFormat};
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::json::{ID_BYTES, NameBudget, invalid, object, string};
use reviewq_core::transcripts::file::locate::{IdentityRecord, same_cwd};
use reviewq_core::transcripts::file::position::readable_prefix;
use reviewq_core::transcripts::file::positions::RowMarks;
use reviewq_core::transcripts::file::reader::{Lines, WalkBack};
use reviewq_core::transcripts::file::records::{
    BodyField, BodySink, HeldResult, LateCall, Part, Projection, ProvenCall, ReadMode, Record,
    RecordScope, RowReader, Window, read_record,
};
use reviewq_core::transcripts::tools::label;
use reviewq_core::transcripts::{PlanTask, TranscriptParent, VisibleKind, VisiblePartKind};
use reviewq_protocol::ids::{AgentSessionId, InputId};
use struson::reader::{JsonReader, JsonStreamReader};

pub(crate) use questions::{AwaitedResult, awaited_result};
use questions::{QUESTION_LOOKAHEAD_BYTES, attach_outcomes};

use crate::providers::claude::descriptor::DESCRIPTOR;

pub(crate) mod locate;
mod marks;
pub(crate) mod prompt;
mod questions;
mod records;
mod tasks;
pub(crate) mod workflow;

/// The rows the walk from a tool result back to its call reads.
const PARENT_STEPS: usize = 128;
/// The bytes the walks back of one read share.
const PARENT_BYTES: u64 = 4 * 1024 * 1024;
/// The bytes one read may spend reading parent rows again for calls past their part window.
/// They are not taken from the walks' bytes, so every walk reaches as far as before.
const LATE_BYTES: u64 = 4 * 1024 * 1024;

/// The transcript format of Claude Code.
pub(crate) static CLAUDE: ClaudeFormat = ClaudeFormat;

/// Claude Code's project files, and a lead's subagent files beside them.
pub(crate) struct ClaudeFormat;

impl TranscriptFormat for ClaudeFormat {
    fn agent(&self) -> &'static str {
        DESCRIPTOR.id
    }

    fn layout(&self) -> FileLayout {
        FileLayout {
            folders: &["projects"],
            depth: 1,
            opening_rows: 64,
        }
    }

    fn names_session(&self, name: &str, session: &str) -> bool {
        name == format!("{session}.jsonl")
    }

    fn discovers(&self, parent: Option<&TranscriptParent>) -> bool {
        parent.is_none()
    }

    fn path_fits(
        &self,
        candidate: &Path,
        depth: usize,
        session: &str,
        parent: Option<&TranscriptParent>,
    ) -> bool {
        match parent {
            Some(parent) => child_location(candidate, claude_root(parent).as_str(), session),
            None => {
                depth == 2
                    && candidate.file_name().and_then(|name| name.to_str())
                        == Some(&format!("{session}.jsonl"))
            }
        }
    }

    fn read_identity(&self, input: &mut dyn Read) -> Result<IdentityRecord, Error> {
        // The JSON reader asks for one byte at a time: the block keeps those reads on this side
        // of the trait object. The input holds one row, so nothing past it is read.
        read_identity(BufReader::new(input))
    }

    fn identity_matches(
        &self,
        record: &IdentityRecord,
        binding: &AgentBinding,
        parent: Option<&TranscriptParent>,
    ) -> bool {
        let id = binding.identity().agent_session_id().as_str();
        match parent {
            Some(parent) => {
                record.sidechain
                    && record.agent.as_deref() == Some(id)
                    && record.session.as_deref() == Some(claude_root(parent).as_str())
                    && same_cwd(record, binding)
            }
            None => {
                !record.sidechain
                    && record.session.as_deref() == Some(id)
                    && same_cwd(record, binding)
            }
        }
    }

    fn root_session(&self, parent: Option<&TranscriptParent>) -> Option<AgentSessionId> {
        parent.map(|parent| claude_root(parent).clone())
    }

    fn project(
        &self,
        reader: &mut RowReader<'_>,
        scope: RecordScope<'_>,
        window: Window,
        output: &mut BodySink<'_>,
    ) -> Result<Projection, Error> {
        records::project(reader, scope.session, scope.root, window, output)
    }

    fn body_field(&self, _record: &Record, part: &Part) -> Result<BodyField, Error> {
        Ok(match &part.kind {
            VisiblePartKind::Text(_) => BodyField::TextBlock(part.index),
            VisiblePartKind::ToolResult { .. } => BodyField::ResultBlock(part.index),
            VisiblePartKind::ToolCall { .. }
            | VisiblePartKind::UserQuestion { .. }
            | VisiblePartKind::Plan => BodyField::InputBlock(part.index),
        })
    }

    fn tool_proof<'a>(&self, file: &'a File, cancel: &'a AtomicBool) -> Box<dyn ToolProof + 'a> {
        Box::new(ClaudeProof {
            parents: HashMap::new(),
            budget: PARENT_BYTES,
            late_budget: LATE_BYTES,
            question_budget: QUESTION_LOOKAHEAD_BYTES,
            lines: Lines::new(file, cancel),
        })
    }

    fn marks(&self, input: &mut dyn Read) -> RowMarks {
        // As for the identity row, the block keeps the reader's one-byte reads on this side.
        marks::read(BufReader::new(input))
    }

    fn plan_tasks(
        &self,
        binding: &AgentBinding,
        source: &FileSource,
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<PlanTask>>, Error> {
        tasks::read(binding, source, cancel)
    }
}

/// Keeps a Claude tool result only under the one call it answers, keeps aside the results whose
/// call lies further back than its walks reach, and reads the outcome of each question.
struct ClaudeProof<'a> {
    parents: HashMap<InputId, Parent>,
    budget: u64,
    late_budget: u64,
    question_budget: u64,
    lines: Lines<'a>,
}

impl ToolProof for ClaudeProof<'_> {
    fn entry(&mut self, source: &FileSource, span: Range<u64>, complete: u64, record: &mut Record) {
        let end = span.end;
        self.project(source, span, complete, record);
        attach_outcomes(
            source,
            &mut self.lines,
            end,
            complete,
            &mut self.question_budget,
            record,
        );
    }

    fn project(
        &mut self,
        source: &FileSource,
        span: Range<u64>,
        _complete: u64,
        record: &mut Record,
    ) {
        self.redact(source, span.start, record);
    }

    fn redact(&mut self, source: &FileSource, start: u64, record: &mut Record) {
        let wanted: Vec<InputId> = record
            .parts
            .iter()
            .filter_map(|part| match &part.kind {
                VisiblePartKind::ToolResult { call, .. } => Some(call.clone()),
                _ => None,
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let Some(parent_id) = record.tool_parent.clone() else {
            record
                .parts
                .retain(|part| !matches!(part.kind, VisiblePartKind::ToolResult { .. }));
            return;
        };
        let parent = match self.parents.entry(parent_id.clone()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(
                match tool_parent(
                    source,
                    start,
                    (&parent_id, &wanted),
                    PARENT_STEPS,
                    &mut self.budget,
                    &mut self.lines,
                ) {
                    Ok(WalkBack::Found((span, found))) => {
                        Parent::found(span, &found, wanted.clone())
                    }
                    Ok(WalkBack::StepsUsed { at } | WalkBack::OutOfBudget { at }) => {
                        Parent::Stopped { at }
                    }
                    Ok(WalkBack::NotFound) | Err(_) => Parent::Missing,
                },
            ),
        };
        parent.ask(source, &wanted, &mut self.late_budget, &mut self.lines);
        for part in std::mem::take(&mut record.parts) {
            let VisiblePartKind::ToolResult { call, .. } = &part.kind else {
                record.parts.push(part);
                continue;
            };
            match parent.verdict(call) {
                Verdict::Show(proven) => {
                    record.proven.push(proven);
                    record.parts.push(part);
                }
                Verdict::Hide => {}
                Verdict::Hold(at) => record.held.push(HeldResult {
                    call: call.clone(),
                    part,
                    parent: parent_id.clone(),
                    at: at.min(start),
                }),
            }
        }
    }

    fn prove_at(
        &mut self,
        source: &FileSource,
        span: Range<u64>,
        parent: &InputId,
        calls: &[InputId],
    ) -> Option<Vec<Option<ProvenCall>>> {
        let found = read_record(
            &CLAUDE,
            self.lines.input(span.start, span.end),
            scope(source),
            ReadMode::Parent { wanted: calls },
        )
        .ok()
        .flatten()
        .filter(|candidate| &candidate.id == parent && candidate.kind == VisibleKind::Assistant)?;
        let found = Parent::found(span, &found, calls.to_vec());
        Some(
            calls
                .iter()
                .map(|call| match found.verdict(call) {
                    Verdict::Show(proven) => Some(proven),
                    Verdict::Hide | Verdict::Hold(_) => None,
                })
                .collect(),
        )
    }
}

/// What the walk back of one read found for a parent.
enum Parent {
    /// The parent row: where it lies, its calls in the part window, the calls past the window
    /// read so far and the IDs asked for there, and whether it has blocks past the window.
    Found {
        span: Range<u64>,
        calls: Vec<Call>,
        late: Vec<Call>,
        asked: Vec<InputId>,
        more: bool,
    },
    /// The walk stopped first; the parent, when it exists, lies before `at`.
    Stopped { at: u64 },
    /// No parent row: its results stay hidden.
    Missing,
}

impl Parent {
    fn found(span: Range<u64>, record: &Record, asked: Vec<InputId>) -> Self {
        let detail = |id: &InputId, name: &str| {
            record.parts.iter().find_map(|part| match &part.kind {
                VisiblePartKind::ToolCall { call, .. } if call == id => {
                    readable_prefix(&part.body.picked)
                        .ok()
                        .and_then(|text| CLAUDE.tool_detail(name, text))
                }
                _ => None,
            })
        };
        Self::Found {
            calls: record
                .tool_calls
                .iter()
                .map(|(id, name)| Call {
                    detail: detail(id, name),
                    id: id.clone(),
                    name: name.clone(),
                })
                .collect(),
            late: record.late_calls.iter().map(Call::late).collect(),
            asked,
            more: record.next_part.is_some(),
            span,
        }
    }

    /// Reads the calls past the part window for the IDs in `wanted` that the read has not asked
    /// for yet, within `budget`, the read's own bytes for these reads. Once they are spent, the
    /// results stay held, for step 2 to show.
    fn ask(
        &mut self,
        source: &FileSource,
        wanted: &[InputId],
        budget: &mut u64,
        lines: &mut Lines<'_>,
    ) {
        let Self::Found {
            span,
            calls,
            late,
            asked,
            more: true,
        } = self
        else {
            return;
        };
        let missing: Vec<InputId> = wanted
            .iter()
            .filter(|id| !calls.iter().any(|call| &call.id == *id) && !asked.contains(id))
            .cloned()
            .collect();
        let bytes = span.end - span.start;
        if missing.is_empty() || *budget < bytes {
            return;
        }
        *budget -= bytes;
        if let Ok(Some(record)) = read_record(
            &CLAUDE,
            lines.input(span.start, span.end),
            scope(source),
            ReadMode::Parent { wanted: &missing },
        ) {
            late.extend(record.late_calls.iter().map(Call::late));
        }
        asked.extend(missing);
    }

    /// Whether the result of `call` shows: under exactly one call with its ID in the part
    /// window, or, when none there has it, under exactly one past the window; and only for a
    /// tool whose results the transcript shows.
    fn verdict(&self, call: &InputId) -> Verdict {
        let (span, calls, late, asked, more) = match self {
            Self::Found {
                span,
                calls,
                late,
                asked,
                more,
            } => (span, calls, late, asked, *more),
            Self::Stopped { at } => return Verdict::Hold(*at),
            Self::Missing => return Verdict::Hide,
        };
        if calls.iter().any(|candidate| &candidate.id == call) {
            return only(calls, call).map_or(Verdict::Hide, Call::proven);
        }
        if !more {
            return Verdict::Hide;
        }
        if !asked.contains(call) {
            return Verdict::Hold(span.end);
        }
        only(late, call).map_or(Verdict::Hide, Call::proven)
    }
}

/// A call a parent row holds: its ID, its tool and its detail.
struct Call {
    id: InputId,
    name: String,
    detail: Option<String>,
}

impl Call {
    fn late(call: &LateCall) -> Self {
        Self {
            detail: readable_prefix(&call.input)
                .ok()
                .and_then(|text| CLAUDE.tool_detail(&call.name, text)),
            id: call.id.clone(),
            name: call.name.clone(),
        }
    }

    fn proven(&self) -> Verdict {
        Verdict::Show(ProvenCall {
            call: self.id.clone(),
            name: self.name.clone(),
            detail: self.detail.clone(),
        })
    }
}

/// What a read does with one tool result.
enum Verdict {
    Show(ProvenCall),
    Hide,
    /// Kept aside: its call, when it exists, lies before this offset.
    Hold(u64),
}

fn claude_root(parent: &TranscriptParent) -> &AgentSessionId {
    parent
        .root_session_id
        .as_ref()
        .unwrap_or(&parent.session_id)
}

fn child_location(path: &Path, parent: &str, id: &str) -> bool {
    path.file_name().and_then(|part| part.to_str()) == Some(&format!("agent-{id}.jsonl"))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "subagents")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|name| name == parent)
}

/// Walks back from the row that starts at `end` to the assistant row `parent`, reading at most
/// `steps` rows within `budget`; the calls past its part window are read for `wanted`.
fn tool_parent(
    source: &FileSource,
    mut end: u64,
    (parent, wanted): (&InputId, &[InputId]),
    steps: usize,
    budget: &mut u64,
    lines: &mut Lines<'_>,
) -> Result<WalkBack<(Range<u64>, Record)>, Error> {
    for _ in 0..steps {
        if end == 0 {
            return Ok(WalkBack::NotFound);
        }
        if *budget == 0 {
            return Ok(WalkBack::OutOfBudget { at: end });
        }
        let start = match lines.previous(end - 1, budget) {
            Ok(start) => start,
            Err(Error::PayloadTooLarge) => return Ok(WalkBack::OutOfBudget { at: end }),
            Err(error) => return Err(error),
        };
        if let Ok(Some(candidate)) = read_record(
            &CLAUDE,
            lines.input(start, end),
            scope(source),
            ReadMode::Parent { wanted },
        ) && &candidate.id == parent
            && candidate.kind == VisibleKind::Assistant
        {
            return Ok(WalkBack::Found((start..end, candidate)));
        }
        end = start;
    }
    Ok(if end == 0 {
        WalkBack::NotFound
    } else {
        WalkBack::StepsUsed { at: end }
    })
}

/// The one call in `list` with the ID `call`, when its tool's results show.
fn only<'a>(list: &'a [Call], call: &InputId) -> Option<&'a Call> {
    let mut matching = list.iter().filter(|candidate| &candidate.id == call);
    let first = matching.next()?;
    (visible_claude_result(&first.name) && matching.next().is_none()).then_some(first)
}

/// The rows a read of `source` takes.
fn scope(source: &FileSource) -> RecordScope<'_> {
    RecordScope {
        session: &source.session_id,
        root: source.root_session.as_ref(),
    }
}

/// The identity fields of one row.
fn read_identity(source: impl Read) -> Result<IdentityRecord, Error> {
    let mut reader = JsonStreamReader::new(NameBudget::new(source));
    let mut proof = IdentityRecord::default();
    object(&mut reader, |name, reader| match name {
        "sessionId" => string(reader, ID_BYTES).map(|value| proof.session = value),
        "cwd" => string(reader, 4096).map(|value| proof.cwd = value.map(PathBuf::from)),
        "agentId" => string(reader, ID_BYTES).map(|value| proof.agent = value),
        "isSidechain" => reader
            .next_bool()
            .map(|value| proof.sidechain = value)
            .map_err(invalid),
        _ => reader.skip_value().map_err(invalid),
    })?;
    reader.consume_trailing_whitespace().map_err(invalid)?;
    Ok(proof)
}

/// Whether a result of the Claude tool `name` is shown under its call.
fn visible_claude_result(name: &str) -> bool {
    matches!(
        label(name),
        "Plan"
            | "AgentSpawn"
            | "AgentMessage"
            | "CommandExecution"
            | "FileRead"
            | "FileSearch"
            | "TextSearch"
            | "FileEdit"
            | "WebSearch"
            | "WebFetch"
            | "WebFind"
            | "ImageView"
    )
}
