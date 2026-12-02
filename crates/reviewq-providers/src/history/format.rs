//! The transcript files of Codex and Claude Code: where each keeps them, which row proves a
//! session, and how each row's tool parts are proven.

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::hosts::identity::HostProvider;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::providers::agents::transcript::{FileLayout, ToolProof, TranscriptFormat};
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::locate::IdentityRecord;
use reviewq_core::transcripts::file::reader::Lines;
use reviewq_core::transcripts::file::records::{
    self, BodyField, BodySink, Part, Projection, Record, RowReader, Window,
};
use reviewq_core::transcripts::{
    PlanTask, TerminalFailure, TranscriptParent, VisibleKind, VisiblePartKind,
};
use reviewq_protocol::ids::{AgentSessionId, InputId};

use super::claude_questions::{QUESTION_LOOKAHEAD_BYTES, attach_outcomes};
use super::records::questions::{NATIVE_QUESTION_TURN_BYTES, bind_native_question};
use super::{codex_failure, identity, task_plan, tools, wait};

/// The transcript format of Codex.
pub(crate) static CODEX: CodexFormat = CodexFormat;
/// The transcript format of Claude Code.
pub(crate) static CLAUDE: ClaudeFormat = ClaudeFormat;

/// Codex's rollout files.
pub(crate) struct CodexFormat;

impl TranscriptFormat for CodexFormat {
    fn agent(&self) -> HostProvider {
        HostProvider::Codex
    }

    fn layout(&self) -> FileLayout {
        FileLayout {
            folders: &["sessions", "archived_sessions"],
            depth: 3,
            opening_rows: 1,
        }
    }

    fn names_session(&self, name: &str, session: &str) -> bool {
        name.starts_with("rollout-") && name.ends_with(&format!("-{session}.jsonl"))
    }

    fn discovers(&self, _parent: Option<&TranscriptParent>) -> bool {
        true
    }

    fn path_fits(
        &self,
        _candidate: &Path,
        _depth: usize,
        _session: &str,
        _parent: Option<&TranscriptParent>,
    ) -> bool {
        true
    }

    fn read_identity(&self, input: &mut dyn Read) -> Result<IdentityRecord, Error> {
        identity::read(HostProvider::Codex, input)
    }

    fn identity_matches(
        &self,
        record: &IdentityRecord,
        binding: &AgentBinding,
        parent: Option<&TranscriptParent>,
    ) -> bool {
        let expected = parent.map(|parent| parent.session_id.as_str());
        record.session.as_deref() == Some(binding.identity().native_id().as_str())
            && record.parent.as_deref() == expected
            && same_folder(record, binding)
    }

    fn root_session(&self, _parent: Option<&TranscriptParent>) -> Option<AgentSessionId> {
        None
    }

    fn project(
        &self,
        reader: &mut RowReader<'_>,
        session: &AgentSessionId,
        _root_session: Option<&AgentSessionId>,
        window: Window,
        output: &mut BodySink<'_>,
    ) -> Result<Projection, Error> {
        super::records::codex(reader, session, window, output)
    }

    fn body_field(&self, record: &Record, part: &Part) -> Result<BodyField, Error> {
        Ok(match &part.kind {
            VisiblePartKind::Text(_) if record.text_blocks.is_empty() => BodyField::Text,
            VisiblePartKind::Text(_) => BodyField::TextBlock(part.index),
            VisiblePartKind::Plan => BodyField::CombinedText(record.text_blocks.clone()),
            VisiblePartKind::ToolCall { .. } => {
                BodyField::Named(record.argument_field.clone().ok_or(Error::CursorExpired)?)
            }
            VisiblePartKind::ToolResult { .. } => {
                BodyField::Named(record.result_field.clone().ok_or(Error::CursorExpired)?)
            }
            VisiblePartKind::UserQuestion { .. } => BodyField::InputBlock(part.index),
        })
    }

    fn tool_proof<'a>(&self, file: &'a File, cancel: &'a AtomicBool) -> Box<dyn ToolProof + 'a> {
        Box::new(CodexProof {
            wait_budget: wait::PROOF_BYTES,
            lines: Lines::new(file, cancel),
        })
    }

    fn question_turn_bytes(&self) -> u64 {
        NATIVE_QUESTION_TURN_BYTES
    }

    fn bind_question_turn(
        &self,
        record: &mut Record,
        source: &FileSource,
        start: u64,
        budget: &mut u64,
        cancel: &AtomicBool,
    ) -> bool {
        bind_native_question(record, source, start, budget, cancel)
    }

    fn terminal_failure(
        &self,
        source: &FileSource,
        complete: u64,
        cancel: &AtomicBool,
    ) -> Option<TerminalFailure> {
        codex_failure::latest_failure(source, complete, cancel)
    }
}

/// Claude Code's project files, and a lead's subagent files beside them.
pub(crate) struct ClaudeFormat;

impl TranscriptFormat for ClaudeFormat {
    fn agent(&self) -> HostProvider {
        HostProvider::Claude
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
        identity::read(HostProvider::Claude, input)
    }

    fn identity_matches(
        &self,
        record: &IdentityRecord,
        binding: &AgentBinding,
        parent: Option<&TranscriptParent>,
    ) -> bool {
        let id = binding.identity().native_id().as_str();
        match parent {
            Some(parent) => {
                record.sidechain
                    && record.agent.as_deref() == Some(id)
                    && record.session.as_deref() == Some(claude_root(parent).as_str())
                    && same_folder(record, binding)
            }
            None => {
                !record.sidechain
                    && record.session.as_deref() == Some(id)
                    && same_folder(record, binding)
            }
        }
    }

    fn root_session(&self, parent: Option<&TranscriptParent>) -> Option<AgentSessionId> {
        parent.map(|parent| claude_root(parent).clone())
    }

    fn project(
        &self,
        reader: &mut RowReader<'_>,
        session: &AgentSessionId,
        root_session: Option<&AgentSessionId>,
        window: Window,
        output: &mut BodySink<'_>,
    ) -> Result<Projection, Error> {
        super::records::claude::project(reader, session, root_session, window, output)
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
        task_plan::read(binding, source, cancel)
    }
}

/// Attaches a Codex wait's detail to the wait's row.
struct CodexProof<'a> {
    wait_budget: u64,
    lines: Lines<'a>,
}

impl ToolProof for CodexProof<'_> {
    fn entry(&mut self, source: &FileSource, span: Range<u64>, complete: u64, record: &mut Record) {
        self.project(source, span, complete, record);
    }

    fn project(
        &mut self,
        source: &FileSource,
        span: Range<u64>,
        complete: u64,
        record: &mut Record,
    ) {
        if record.agent_wait {
            wait::attach(
                &mut self.lines,
                source.session_id.as_str(),
                span,
                complete,
                &mut self.wait_budget,
                record,
            );
        }
    }

    fn redact(&mut self, _source: &FileSource, _start: u64, _record: &mut Record) {}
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
                    .is_some_and(|(_, name)| tools::visible_claude_result(name))
                    && matching.next().is_none()
            })
        });
    }
}

/// The transcript format of an agent.
pub fn transcript_format(provider: HostProvider) -> &'static dyn TranscriptFormat {
    match provider {
        HostProvider::Codex => &CODEX,
        HostProvider::Claude => &CLAUDE,
    }
}

fn same_folder(record: &IdentityRecord, binding: &AgentBinding) -> bool {
    record.cwd.as_deref().is_some_and(|path| {
        path == binding.cwd().as_path()
            || path.canonicalize().ok().as_deref() == Some(binding.cwd().as_path())
    })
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
        if let Some(candidate) = records::project(
            &CLAUDE,
            lines.input(start, end),
            &source.session_id,
            source.root_session.as_ref(),
            0,
            0,
        ) && &candidate.id == parent
            && candidate.kind == VisibleKind::Assistant
        {
            return Some(candidate.tool_calls);
        }
        end = start;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::AtomicBool;

    use reviewq_core::transcripts::file::FileSource;
    use reviewq_core::transcripts::file::read::final_response;

    use super::CODEX;

    #[test]
    fn selects_only_the_last_proven_native_final_response() {
        let mut source = FileSource {
            file: tempfile::tempfile().unwrap(),
            format: &CODEX,
            session_id: "target".parse().unwrap(),
            fingerprint: [0; 32],
            root_session: None,
            path: "unused".into(),
        };
        let write = |file: &mut std::fs::File, item: serde_json::Value, thread: &str| {
            writeln!(
                file,
                "{}",
                serde_json::json!({"type":"event_msg","payload":{
                    "type":"item_completed","turn_id":"turn","thread_id":thread,"item":item,
                }})
            )
            .unwrap();
        };
        write(
            &mut source.file,
            serde_json::json!({"type":"AgentMessage","id":"earlier","text":"preview","phase":"commentary"}),
            "target",
        );
        let cancel = AtomicBool::new(false);
        assert!(final_response(&source, &cancel).unwrap().entry.is_none());
        write(
            &mut source.file,
            serde_json::json!({"type":"AgentMessage","id":"response","text":"final result","phase":"final_answer"}),
            "target",
        );
        write(
            &mut source.file,
            serde_json::json!({"type":"AgentMessage","id":"later","text":"preview","phase":"commentary"}),
            "target",
        );
        write(
            &mut source.file,
            serde_json::json!({"type":"AgentMessage","id":"async","text":"question","phase":"final_answer","delivery":"async"}),
            "target",
        );
        write(
            &mut source.file,
            serde_json::json!({"type":"AgentMessage","id":"other","text":"wrong session","phase":"final_answer"}),
            "other",
        );
        let result = final_response(&source, &cancel).unwrap().entry.unwrap();
        assert_eq!(result.id.as_str(), "response");
        assert_eq!(result.text, "final result");
    }
}
