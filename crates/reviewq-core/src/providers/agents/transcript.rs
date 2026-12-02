//! How core reads an agent's transcript when the agent serves it through its own connection.

use futures_util::future::BoxFuture;
use reviewq_protocol::ids::InputId;
use reviewq_utils::fs::AbsolutePath;
use tokio::sync::broadcast;

use crate::Result;
use crate::history::search::rpc::{RpcSearchPage, RpcSearchQuery};
use crate::history::{
    HistorySession, NativeContent, NativeHistoryPage, NativeLiveSignal, NativeNavigation,
    NativePlan, NativePosition, NativeRpcStamp, NavigationQuery, RpcContentRef, SourceAnchor,
    document,
};

/// The transcript reads of an agent that serves its transcript through its own connection.
/// An agent has all of them or none.
pub trait LiveTranscript: Send + Sync {
    /// A page of the transcript from `position`, at most `limit` items.
    fn page(
        &self,
        session: HistorySession,
        position: NativePosition,
        limit: u16,
    ) -> BoxFuture<'_, Result<NativeHistoryPage>>;

    /// A page around one item, read from `anchor` when the caller holds one.
    fn around(
        &self,
        session: HistorySession,
        item: InputId,
        anchor: Option<(NativePosition, String)>,
        limit: u16,
    ) -> BoxFuture<'_, Result<NativeHistoryPage>>;

    /// At most `limit` bytes of one item's content from `offset`.
    fn content(
        &self,
        session: HistorySession,
        reference: RpcContentRef,
        offset: u64,
        limit: u32,
    ) -> BoxFuture<'_, Result<NativeContent>>;

    /// A window of one item's content read as a document.
    fn document(
        &self,
        session: HistorySession,
        reference: RpcContentRef,
        query: document::Query,
    ) -> BoxFuture<'_, Result<document::Window>>;

    /// What the transcript holds now, so a later read can tell whether it changed.
    fn stamp(&self, session: HistorySession) -> BoxFuture<'_, Result<NativeRpcStamp>>;

    /// The stamp a search compares; the plain stamp unless the agent stamps searches its own
    /// way.
    fn search_stamp(&self, session: HistorySession) -> BoxFuture<'_, Result<NativeRpcStamp>> {
        self.stamp(session)
    }

    fn search(
        &self,
        session: HistorySession,
        query: RpcSearchQuery,
    ) -> BoxFuture<'_, Result<RpcSearchPage>>;

    /// The transcript's change signals, when the agent offers them for this session.
    fn signals(
        &self,
        session: HistorySession,
        file: Option<(AbsolutePath, SourceAnchor)>,
        generation: String,
    ) -> BoxFuture<'_, Result<Option<broadcast::Receiver<NativeLiveSignal>>>>;

    /// The session's current plan.
    fn plan(&self, session: HistorySession) -> BoxFuture<'_, Result<NativePlan>>;

    /// The prompts of the session, for moving between them.
    fn navigation(
        &self,
        session: HistorySession,
        query: NavigationQuery,
    ) -> BoxFuture<'_, Result<NativeNavigation>>;
}
