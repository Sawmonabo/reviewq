//! The transcript files of Claude Code: where it keeps them, which row proves a session, how
//! each row reads, and how each row's tool parts are proven.

use std::collections::HashMap;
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
use reviewq_core::transcripts::file::reader::Lines;
use reviewq_core::transcripts::file::records::{
    BodyField, BodySink, Part, Projection, ReadMode, Record, RecordScope, RowReader, Window,
    read_record,
};
use reviewq_core::transcripts::tools::label;
use reviewq_core::transcripts::{PlanTask, TranscriptParent, VisibleKind, VisiblePartKind};
use reviewq_protocol::ids::{AgentSessionId, InputId};
use struson::reader::{JsonReader, JsonStreamReader};

use questions::{QUESTION_LOOKAHEAD_BYTES, attach_outcomes};

use crate::providers::claude::descriptor::DESCRIPTOR;

pub(crate) mod locate;
pub(crate) mod prompt;
mod questions;
mod records;
mod tasks;
pub(crate) mod workflow;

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
            budget: 4 * 1024 * 1024,
            question_budget: QUESTION_LOOKAHEAD_BYTES,
            lines: Lines::new(file, cancel),
        })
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

/// Keeps a Claude tool result only under the one call it answers, and reads the outcome of
/// each question.
struct ClaudeProof<'a> {
    parents: HashMap<InputId, Vec<(InputId, String)>>,
    budget: u64,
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
        if !record
            .parts
            .iter()
            .any(|part| matches!(part.kind, VisiblePartKind::ToolResult { .. }))
        {
            return;
        }
        let calls = record.tool_parent.as_ref().map(|parent| {
            self.parents.entry(parent.clone()).or_insert_with(|| {
                tool_parent(source, start, parent, &mut self.budget, &mut self.lines)
                    .unwrap_or_default()
            })
        });
        record.parts.retain(|part| {
            let VisiblePartKind::ToolResult { call, .. } = &part.kind else {
                return true;
            };
            calls.as_ref().is_some_and(|calls| {
                let mut matching = calls.iter().filter(|(id, _)| id == call);
                matching
                    .next()
                    .is_some_and(|(_, name)| visible_claude_result(name))
                    && matching.next().is_none()
            })
        });
    }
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

fn tool_parent(
    source: &FileSource,
    mut end: u64,
    parent: &InputId,
    budget: &mut u64,
    lines: &mut Lines<'_>,
) -> Option<Vec<(InputId, String)>> {
    for _ in 0..128 {
        if end == 0 || *budget == 0 {
            break;
        }
        let start = lines.previous(end - 1, budget).ok()?;
        if let Ok(Some(candidate)) = read_record(
            &CLAUDE,
            lines.input(start, end),
            RecordScope {
                session: &source.session_id,
                root: source.root_session.as_ref(),
            },
            ReadMode::Window(Window {
                start: 0,
                limit: 0,
                part: None,
            }),
        ) && &candidate.id == parent
            && candidate.kind == VisibleKind::Assistant
        {
            return Some(candidate.tool_calls);
        }
        end = start;
    }
    None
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
