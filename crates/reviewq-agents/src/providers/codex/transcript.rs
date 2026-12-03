//! Codex's rollout files: where Codex keeps them, which row proves a session, how each row
//! reads, and the wait details proven from the rows beside a wait.

use std::fs::File;
use std::io::{BufReader, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use reviewq_core::Error;
use reviewq_core::providers::agents::identity::AgentBinding;
use reviewq_core::providers::agents::transcript::{FileLayout, ToolProof, TranscriptFormat};
use reviewq_core::sessions::{ObservedAgentQuestion, QuestionForm};
use reviewq_core::transcripts::file::FileSource;
use reviewq_core::transcripts::file::json::{ID_BYTES, invalid, object, string};
use reviewq_core::transcripts::file::locate::{self, IdentityRecord, fs_error, same_cwd};
use reviewq_core::transcripts::file::position;
use reviewq_core::transcripts::file::positions::RowMarks;
use reviewq_core::transcripts::file::reader::Lines;
use reviewq_core::transcripts::file::records::{
    BodyField, BodySink, Part, Projection, Record, RecordScope, RowReader, Window,
};
use reviewq_core::transcripts::{
    SourceAnchor, TerminalFailure, TranscriptParent, TranscriptSession, VisiblePartKind,
};
use reviewq_protocol::api::transcripts::TranscriptToolState;
use reviewq_protocol::ids::AgentSessionId;
use reviewq_utils::fs::AbsolutePath;
use struson::reader::{JsonReader, JsonStreamReader, ValueType};

use envelope::{Level, RecordType};

use crate::providers::codex::descriptor::DESCRIPTOR;

mod envelope;
mod failure;
mod marks;
pub(crate) mod proof;
pub(crate) mod questions;
pub(crate) mod turns;
mod wait;

#[cfg(test)]
mod tests;

/// The transcript format of Codex.
pub(crate) static CODEX: CodexFormat = CodexFormat;
/// The most bytes a read of turn settings or of a call's opening walks back from the end.
const SEARCH_BYTES: u64 = 16 * 1024 * 1024;

/// Codex's rollout files.
pub(crate) struct CodexFormat;

impl TranscriptFormat for CodexFormat {
    fn agent(&self) -> &'static str {
        DESCRIPTOR.id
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
        let expected = parent.map(|parent| parent.session_id.as_str());
        record.session.as_deref() == Some(binding.identity().agent_session_id().as_str())
            && record.parent.as_deref() == expected
            && same_cwd(record, binding)
    }

    fn root_session(&self, _parent: Option<&TranscriptParent>) -> Option<AgentSessionId> {
        None
    }

    fn project(
        &self,
        reader: &mut RowReader<'_>,
        scope: RecordScope<'_>,
        window: Window,
        output: &mut BodySink<'_>,
    ) -> Result<Projection, Error> {
        envelope::read_row(reader, scope.session, window, output)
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

    /// A wait's outcome can be written after the wait's row, so a wait row is not certified.
    fn certifies(&self, record: &Record) -> bool {
        !record.agent_wait
    }

    fn tool_proof<'a>(&self, file: &'a File, cancel: &'a AtomicBool) -> Box<dyn ToolProof + 'a> {
        Box::new(CodexProof {
            wait_budget: wait::PROOF_BYTES,
            lines: Lines::new(file, cancel),
        })
    }

    fn question_turn_bytes(&self) -> u64 {
        questions::parts::QUESTION_TURN_BYTES
    }

    fn bind_question_turn(
        &self,
        record: &mut Record,
        source: &FileSource,
        start: u64,
        budget: &mut u64,
        cancel: &AtomicBool,
    ) -> bool {
        questions::parts::bind_question_turn(record, source, start, budget, cancel)
    }

    fn agent_questions(
        &self,
        source: &FileSource,
        known: &[ObservedAgentQuestion],
        request: Option<&str>,
        cancel: &AtomicBool,
    ) -> Result<Vec<QuestionForm>, Error> {
        questions::read(source, known, request, cancel)
    }

    fn prove_agent_question(
        &self,
        source: &FileSource,
        evidence: &ObservedAgentQuestion,
        cancel: &AtomicBool,
    ) -> Result<QuestionForm, Error> {
        questions::prove(source, evidence, cancel)
    }

    fn terminal_failure(
        &self,
        source: &FileSource,
        complete: u64,
        cancel: &AtomicBool,
    ) -> Option<TerminalFailure> {
        failure::terminal_failure(source, complete, cancel)
    }

    fn marks(&self, input: &mut dyn Read) -> RowMarks {
        // As for the identity row, the block keeps the reader's one-byte reads on this side.
        marks::read(BufReader::new(input))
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

/// The canonical `path` when its rows prove the Codex session `binding` names.
pub(crate) async fn verified_codex_source(
    binding: AgentBinding,
    path: PathBuf,
    parent: Option<TranscriptParent>,
) -> Result<Option<AbsolutePath>, Error> {
    tokio::task::spawn_blocking(move || {
        let cancelled = AtomicBool::new(false);
        if locate::verify(&CODEX, &binding, parent.as_ref(), &path, &cancelled)?.is_none() {
            return Ok(None);
        }
        AbsolutePath::from_canonical(path)
            .map(Some)
            .map_err(|_| Error::Forbidden)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// Checks that `path` is still the session's file and that `anchor` still points into it.
pub(crate) async fn verify_codex_live_source(
    session: TranscriptSession,
    path: AbsolutePath,
    anchor: SourceAnchor,
) -> Result<(), Error> {
    tokio::task::spawn_blocking(move || {
        let stopped = AtomicBool::new(false);
        let source = locate::verify(
            &CODEX,
            &session.binding,
            session.parent.as_ref(),
            path.as_path(),
            &stopped,
        )?
        .ok_or(Error::NotFound)?;
        let length = source.file.metadata().map_err(fs_error)?.len();
        if position::generation(&source)? != anchor.generation {
            return Err(Error::CursorExpired);
        }
        position::verify_position(&source.file, &anchor.file, length)
    })
    .await
    .map_err(|_| Error::Unavailable)?
}

/// A tool part's state from the `status` Codex writes for the item.
pub(crate) fn status_state(value: Option<&str>) -> TranscriptToolState {
    match value {
        Some("in_progress" | "inProgress" | "running") => TranscriptToolState::Running,
        Some("completed" | "success") => TranscriptToolState::Completed,
        Some("failed" | "error" | "declined") => TranscriptToolState::Failed,
        _ => TranscriptToolState::Unknown,
    }
}

/// The identity fields of a rollout's opening row, which must be its `session_meta`.
fn read_identity(source: impl Read) -> Result<IdentityRecord, Error> {
    let mut proof = IdentityRecord::default();
    let record_type = envelope::read(source, |level, name, reader| match (level, name) {
        (Level::Payload, "id") => string(reader, ID_BYTES).map(|value| proof.session = value),
        (Level::Payload, "cwd") => {
            string(reader, 4096).map(|value| proof.cwd = value.map(PathBuf::from))
        }
        (Level::Payload, "source") => {
            proof.parent = codex_parent(reader)?;
            Ok(())
        }
        _ => reader.skip_value().map_err(invalid),
    })?;
    if record_type != RecordType::SessionMeta {
        return Err(Error::Unavailable);
    }
    Ok(proof)
}

fn codex_parent<R: Read>(reader: &mut JsonStreamReader<R>) -> Result<Option<String>, Error> {
    if reader.peek().map_err(invalid)? != ValueType::Object {
        reader.skip_value().map_err(invalid)?;
        return Ok(None);
    }
    let mut parent = None;
    object(reader, |name, reader| {
        if name != "subagent" || reader.peek().map_err(invalid)? != ValueType::Object {
            return reader.skip_value().map_err(invalid);
        }
        object(reader, |name, reader| {
            if name != "thread_spawn" || reader.peek().map_err(invalid)? != ValueType::Object {
                return reader.skip_value().map_err(invalid);
            }
            object(reader, |name, reader| match name {
                "parent_thread_id" => string(reader, ID_BYTES).map(|value| parent = value),
                _ => reader.skip_value().map_err(invalid),
            })
        })
    })?;
    Ok(parent)
}
