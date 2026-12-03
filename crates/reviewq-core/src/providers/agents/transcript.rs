//! How core reads an agent's transcript: from the agent's own connection, or from the file
//! the agent writes, through the rows' format the agent knows.

use std::fs::File;
use std::io::Read;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use futures_util::future::BoxFuture;
use reviewq_protocol::api::markdown::MarkdownScan;
use reviewq_protocol::api::transcripts::ToolKind;
use reviewq_protocol::ids::{AgentSessionId, InputId, TranscriptItemId};
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::broadcast;

use super::identity::AgentBinding;
use crate::sessions::{ObservedAgentQuestion, QuestionForm};
use crate::transcripts::file::locate::{FileSource, IdentityRecord};
use crate::transcripts::file::positions::RowMarks;
use crate::transcripts::file::records::{
    BodyField, BodySink, Part, Projection, ProvenCall, Record, RecordScope, RowReader, Window,
};
use crate::transcripts::search::{LiveSearchPage, LiveSearchQuery};
use crate::transcripts::session::TranscriptParent;
use crate::transcripts::tools;
use crate::transcripts::{
    Content, LiveContentRef, LiveSignal, LiveStamp, Navigation, NavigationQuery, Plan, Position,
    SourceAnchor, TranscriptSession, VisiblePage, document,
};
use crate::transcripts::{PlanTask, TerminalFailure};
use crate::{Error, Result};

/// The transcript reads of an agent that serves its transcript through its own connection.
/// An agent has all of them or none.
pub trait LiveTranscript: Send + Sync {
    /// A page of the transcript from `position`, at most `limit` items.
    fn page(
        &self,
        session: TranscriptSession,
        position: Position,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage>>;

    /// A page around one item, read from `anchor` when the caller holds one.
    fn around(
        &self,
        session: TranscriptSession,
        item: TranscriptItemId,
        anchor: Option<(Position, String)>,
        limit: u16,
    ) -> BoxFuture<'_, Result<VisiblePage>>;

    /// At most `limit` bytes of one item's content from `offset`.
    fn content(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        offset: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<Content>>;

    /// A window of one item's content read as a document.
    fn document(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        query: document::Query,
    ) -> BoxFuture<'_, Result<document::Window>>;

    /// Windows of one item's content past the reader's limits, around `query.near`, cut from
    /// its first byte on each ask: the item is read whole, as the content read does.
    fn scan(
        &self,
        session: TranscriptSession,
        reference: LiveContentRef,
        query: document::scan::ScanQuery,
    ) -> BoxFuture<'_, Result<MarkdownScan>>;

    /// What the transcript holds now, so a later read can tell whether it changed.
    fn stamp(&self, session: TranscriptSession) -> BoxFuture<'_, Result<LiveStamp>>;

    /// The stamp a search compares; the plain stamp unless the agent stamps searches its own
    /// way.
    fn search_stamp(&self, session: TranscriptSession) -> BoxFuture<'_, Result<LiveStamp>> {
        self.stamp(session)
    }

    fn search(
        &self,
        session: TranscriptSession,
        query: LiveSearchQuery,
    ) -> BoxFuture<'_, Result<LiveSearchPage>>;

    /// The transcript's change signals, when the agent offers them for this session.
    fn signals(
        &self,
        session: TranscriptSession,
        file: Option<(AbsolutePath, SourceAnchor)>,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<broadcast::Receiver<LiveSignal>>>>;

    /// The session's current plan.
    fn plan(&self, session: TranscriptSession) -> BoxFuture<'_, Result<Plan>>;

    /// The prompts of the session, for moving between them.
    fn navigation(
        &self,
        session: TranscriptSession,
        query: NavigationQuery,
    ) -> BoxFuture<'_, Result<Navigation>>;
}

/// Where an agent keeps its transcript files under its home.
#[derive(Clone, Copy)]
pub struct FileLayout {
    /// The folders under the home that hold transcript files.
    pub folders: &'static [&'static str],
    /// How many folders deep below each of them a file may lie.
    pub depth: usize,
    /// How many opening rows of a file are read for the row that proves the session.
    pub opening_rows: usize,
}

/// The rows an agent writes to its own transcript file. The file engine reads, bounds and
/// pages the file; the format says where the file lies, which row proves the session, and
/// what each row shows.
pub trait TranscriptFormat: Send + Sync {
    /// The ID of the agent that writes this format.
    fn agent(&self) -> &'static str;

    /// Where this agent keeps its transcript files.
    fn layout(&self) -> FileLayout;

    /// Whether a file found by walking the layout is named for `session`.
    fn names_session(&self, name: &str, session: &str) -> bool;

    /// Whether a session with this parent can be found by walking the layout.
    fn discovers(&self, parent: Option<&TranscriptParent>) -> bool;

    /// Whether `candidate`, with `depth` folders below its layout folder, may hold the
    /// transcript of `session`.
    fn path_fits(
        &self,
        candidate: &Path,
        depth: usize,
        session: &str,
        parent: Option<&TranscriptParent>,
    ) -> bool;

    /// The identity fields of one opening row.
    fn read_identity(&self, input: &mut dyn Read) -> Result<IdentityRecord>;

    /// Whether an opening row proves the binding.
    fn identity_matches(
        &self,
        record: &IdentityRecord,
        binding: &AgentBinding,
        parent: Option<&TranscriptParent>,
    ) -> bool;

    /// The session whose rows a child's file also names, when the agent writes one.
    fn root_session(&self, parent: Option<&TranscriptParent>) -> Option<AgentSessionId>;

    /// Reads one row of `scope`: its fields, its kind, its time and its turn, or `None` for a
    /// row the transcript does not show.
    fn project(
        &self,
        reader: &mut RowReader<'_>,
        scope: RecordScope<'_>,
        window: Window,
        output: &mut BodySink<'_>,
    ) -> Result<Projection>;

    /// The field of a row that holds a part's body.
    fn body_field(&self, record: &Record, part: &Part) -> Result<BodyField>;

    /// Whether the search index may certify a row. A row whose parts are proven from the rows
    /// after it is searched directly instead, so a later row cannot be skipped.
    fn certifies(&self, _record: &Record) -> bool {
        true
    }

    /// The proof of tool parts for one read, which looks at rows near each row it fixes.
    fn tool_proof<'a>(&self, file: &'a File, cancel: &'a AtomicBool) -> Box<dyn ToolProof + 'a>;

    /// The bytes a page may read to bind its question rows to their turns.
    fn question_turn_bytes(&self) -> u64 {
        0
    }

    /// Binds a question row to its turn; `false` hides the row.
    fn bind_question_turn(
        &self,
        _record: &mut Record,
        _source: &FileSource,
        _start: u64,
        _budget: &mut u64,
        _cancel: &AtomicBool,
    ) -> bool {
        true
    }

    /// The forms of the questions the agent asked through its answer tool: each of `known`,
    /// then the newest others the file holds, from `request` when the caller names one.
    fn agent_questions(
        &self,
        _source: &FileSource,
        _known: &[ObservedAgentQuestion],
        _request: Option<&str>,
        _cancel: &AtomicBool,
    ) -> Result<Vec<QuestionForm>> {
        Ok(Vec::new())
    }

    /// The form of the pending question `evidence`, proven against the file before it is
    /// answered. `NotFound` for an agent that asks no question through a tool.
    fn prove_agent_question(
        &self,
        _source: &FileSource,
        _evidence: &ObservedAgentQuestion,
        _cancel: &AtomicBool,
    ) -> Result<QuestionForm> {
        Err(Error::NotFound)
    }

    /// The failure that ended the last turn, read back from `complete`.
    fn terminal_failure(
        &self,
        _source: &FileSource,
        _complete: u64,
        _cancel: &AtomicBool,
    ) -> Option<TerminalFailure> {
        None
    }

    /// The marks one row gives the stored positions, read from its named fields only: the key
    /// of a row that holds a tool call, and whether it is a plan row. None for an agent that
    /// marks nothing.
    fn marks(&self, _input: &mut dyn Read) -> RowMarks {
        RowMarks::default()
    }

    /// The session's task list, when the agent keeps one beside its transcript.
    fn plan_tasks(
        &self,
        _binding: &AgentBinding,
        _source: &FileSource,
        _cancel: &AtomicBool,
    ) -> Result<Option<Vec<PlanTask>>> {
        Ok(None)
    }

    /// What a call of the tool `name` does, from the one table of tool names both agents
    /// share.
    fn tool_kind(&self, name: &str) -> ToolKind {
        tools::kind(tools::label(name))
    }

    /// The main argument of a call of the tool `name`, read from `input`, the call's text as
    /// sent.
    fn tool_detail(&self, name: &str, input: &str) -> Option<String> {
        tools::detail(self.tool_kind(name), input)
    }
}

/// Fixes a row's tool parts from the rows near it during one read.
pub trait ToolProof {
    /// Fixes a row of a page: its tool parts and the outcomes of its questions.
    fn entry(&mut self, source: &FileSource, span: Range<u64>, complete: u64, record: &mut Record);

    /// Fixes a row's tool parts for a search.
    fn project(
        &mut self,
        source: &FileSource,
        span: Range<u64>,
        complete: u64,
        record: &mut Record,
    );

    /// Drops the tool results this row may not show, and keeps aside in `record.held` those
    /// whose call lies further back than the walk reached.
    fn redact(&mut self, source: &FileSource, start: u64, record: &mut Record);

    /// Tests the row at `span` as the parent of held results that answer `calls`, as the walk
    /// tests a row it reaches: `None` when the row is not their parent, else for each call the
    /// call its result shows under, or `None` for a result that stays hidden.
    fn prove_at(
        &mut self,
        _source: &FileSource,
        _span: Range<u64>,
        _parent: &InputId,
        _calls: &[InputId],
    ) -> Option<Vec<Option<ProvenCall>>> {
        None
    }
}
