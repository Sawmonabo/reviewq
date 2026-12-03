//! An agent's transcript for one verified session: pages of what the agent and the person
//! wrote, the prompt overview, the plan, the final response, search and the change stream.

use std::collections::BTreeMap;
use std::sync::Arc;

use reviewq_protocol::ids::{InputId, RunId, SessionKey, TurnId};
use reviewq_store::Schema;

pub use content::{Content, ContentReference, ContentRequest, FileContentRef, LiveContentRef};
pub use cursors::DEFAULT_PAGE_BYTES;
pub use navigation::{
    Navigation, NavigationQuery, NavigationRequest, PromptGroup, PromptPosition, PromptPreview,
};
pub use output::InlineDisplay;
pub use overview::PromptOverviewCheckpoint;
pub use page::{
    PageRequest, TurnWindow, VisibleItem, VisibleKind, VisiblePage, VisiblePart, VisiblePartKind,
    VisibleParts,
};
pub use plan::{Plan, PlanTask};
pub use questions::QuestionOutcome;
pub use result::{FinalResponse, TerminalFailure};
pub use session::{TranscriptParent, TranscriptSession};
pub use source::{Bookmark, FilePosition, Head, Position, SourceAnchor};
pub use stream::{
    Feed, Fragment, LiveSignal, LiveStamp, StreamAvailability, StreamEvent, StreamEventKind,
};

use crate::actor::Actor;
use crate::events::{Snapshot, snapshot};
use crate::providers::agents::transcript::LiveTranscript;
use crate::{Core, Error};
use file::FileTranscripts;
use stream::Watchers;

mod browser_json;
pub mod content;
mod cursors;
pub mod document;
pub mod file;
pub mod navigation;
mod output;
pub mod overview;
pub mod page;
pub mod plan;
pub mod questions;
pub mod result;
pub mod search;
pub mod session;
pub mod source;
pub mod stream;
pub mod tools;

/// The transcripts' own tables: the prompt overview checkpoints and their groups.
pub(crate) const SCHEMA: Schema =
    Schema::new("transcripts", &[include_str!("transcripts/tables.sql")]);

/// What a transcript read reads from: the agent's file, the agent's live transcript while
/// the agent is connected, and the shared change watchers. The service holds one.
pub struct State {
    pub(crate) files: Arc<FileTranscripts>,
    live: Option<Arc<dyn LiveTranscript>>,
    watchers: Watchers,
}

impl State {
    pub fn new(files: Arc<FileTranscripts>, live: Option<Arc<dyn LiveTranscript>>) -> Self {
        Self {
            files,
            live,
            watchers: Watchers::default(),
        }
    }
}

/// What transcripts does for a caller.
pub struct Transcripts<'a> {
    pub(crate) core: &'a Core,
}

impl Transcripts<'_> {
    /// The session's transcript identity, checked against the actor's access.
    pub async fn session(
        &self,
        actor: Actor,
        run: RunId,
        session: SessionKey,
    ) -> Result<Snapshot<TranscriptSession>, Error> {
        self.core
            .store()
            .read(move |connection| {
                let source = session::load(connection, &actor, run, session)?;
                snapshot(connection, source)
            })
            .await
    }

    /// The turns of the user items the service itself delivered, for items on one page.
    pub async fn user_turns(
        &self,
        actor: Actor,
        source: TranscriptSession,
        items: Vec<InputId>,
    ) -> Result<BTreeMap<InputId, TurnId>, Error> {
        if items.len() > 100 {
            return Err(Error::InvalidRequest);
        }
        self.core
            .store()
            .read(move |db| session::user_turns(db, &actor, &source, &items))
            .await
    }

    /// The prompt overview checkpoint stored for the window that starts at `start_offset`.
    pub async fn overview(
        &self,
        source: TranscriptSession,
        start_offset: u64,
    ) -> Result<Option<PromptOverviewCheckpoint>, Error> {
        self.core
            .store()
            .read(move |db| overview::read(db, &source, start_offset))
            .await
    }

    /// Keeps `checkpoint` when the stored one still matches `expected`.
    pub async fn remember_overview(
        &self,
        source: TranscriptSession,
        expected: Option<SourceAnchor>,
        checkpoint: PromptOverviewCheckpoint,
    ) -> Result<(), Error> {
        self.core
            .store()
            .write(move |tx| overview::remember(tx, &source, expected, checkpoint))
            .await
    }
}

impl Core {
    pub fn transcripts(&self) -> Transcripts<'_> {
        Transcripts { core: self }
    }
}
