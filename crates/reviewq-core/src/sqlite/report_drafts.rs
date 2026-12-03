//! The draft's statements behind `Reports`: each method is one short transaction or one read,
//! and finds its caller inside it. A caller tied to no review, or a subagent calling a
//! lead-only tool, is refused there with the sentence for the calling agent.

pub(crate) mod caller;
pub(crate) mod passes;

use crate::Error;
use crate::providers::agents::provider::CallerLookup;
use crate::reports::{
    ClosingRead, DraftSnapshot, GateAnswer, GateRequest, HoldReceipt, HookSession, PublishCommit,
    PublishOutcome, ReadBack, Reports,
};
use crate::sessions::identity::HostProvider;
use reviewq_protocol::ids::{ReceiptId, RunId};

use crate::reports::{publishing, snapshot};

impl Reports<'_> {
    /// Holds the run's open pass for `wait_for_user` until the lead's next turn starts, and
    /// returns `None` with no pass open. A child is refused. A known call returns its
    /// stored result. Completes no assessment.
    pub(crate) async fn hold_pass(
        self,
        provider: HostProvider,
        caller: CallerLookup,
        question: String,
    ) -> Result<Option<HoldReceipt>, Error> {
        self.core
            .store()
            .write(move |tx| crate::reports::passes::hold_pass(tx, provider, &caller, &question))
            .await
    }

    /// Answers one stop request: applies `gate` to the stored facts and stores the decision's
    /// block count for the turn on the pass. The session is the lead when it is a run's lead
    /// session; any other session, including one in no run, is released. A Codex request also
    /// stores that Codex's stop hook has reported, once; the hook runs for every Codex
    /// session, so a released request writes nothing once that is stored.
    pub(crate) async fn answer_gate(self, request: GateRequest) -> Result<GateAnswer, Error> {
        let probe = request.clone();
        let released = self
            .core
            .store()
            .read(move |db| passes::released(db, &probe))
            .await?;
        if let Some(answer) = released {
            return Ok(answer);
        }
        self.core
            .store()
            .write(move |tx| passes::answer(tx, &request))
            .await
    }

    /// Reads what `submit_review` composes from. A known call returns `Replayed`. A call from
    /// a run's lead returns `Current`, or `Refused` when the run's workspace or
    /// settings authority or its follow-up binding changed; the caller then records
    /// `closing_refused` and refuses the call. A call from a child, or one tied to no run's
    /// lead or child, is refused with its sentence; neither records a failure.
    pub(crate) async fn closing_snapshot(
        self,
        provider: HostProvider,
        caller: CallerLookup,
    ) -> Result<ClosingRead, Error> {
        self.core
            .store()
            .read(move |db| snapshot::closing(db, provider, &caller))
            .await
    }

    /// Reads what an update composes from. `NotFound` for an unknown run, `Conflict` when it
    /// has no current workspace or settings authority.
    pub(crate) async fn update_snapshot(self, run: RunId) -> Result<DraftSnapshot, Error> {
        self.core
            .store()
            .read(move |db| snapshot::update(db, &run))
            .await
    }

    /// Commits a publish after rechecking its guard. A closing call whose call ID is already
    /// stored is `Stale`, so the next snapshot replays its acknowledgement. Otherwise the first
    /// rule that applies decides, and each but the last writes nothing:
    ///
    /// 1. A changed draft sequence, disposition revision, head or last closing call is
    ///    `Stale`, even when the pass or batch changed too, so a closing call that lost a race
    ///    recomposes instead of being refused.
    /// 2. For an update, a pass opened after the snapshot is `Stale`: the next snapshot shows
    ///    the pass, and settling then publishes nothing.
    /// 3. A changed authority, or for a closing call a changed pass or frozen batch, is
    ///    `Err(Conflict)`. The closing caller records `closing_refused`.
    /// 4. Assessments that do not cover the frozen batch are `Invalid`.
    /// 5. Otherwise, in one transaction: stores the text in `CHUNK_BYTES` chunks, appends the
    ///    version with its finding, section and outcome rows, moves the head, binds the
    ///    disposition revisions, closes the pass, completes the batch, resolves earlier
    ///    failures, stores the closing acknowledgement for replay, inserts the notification
    ///    and emits the change events. That is `Published`, or `Unchanged` for a closing
    ///    commit without a version.
    pub(crate) async fn commit_publish(
        self,
        commit: PublishCommit,
    ) -> Result<PublishOutcome, Error> {
        self.core
            .store()
            .write(move |tx| publishing::commit(tx, commit))
            .await
    }

    /// Builds the reader's display index for a version that just committed. A failure
    /// leaves the version readable, so callers may ignore it.
    pub(crate) async fn index_version(self, run: RunId, receipt: ReceiptId) -> Result<(), Error> {
        publishing::index(self.core, run, receipt).await
    }

    /// What the read-back shows, or `None` unless `session` is a run's lead session.
    pub(crate) async fn read_back(self, session: HookSession) -> Result<Option<ReadBack>, Error> {
        self.core
            .store()
            .read(move |db| passes::read_back(db, &session))
            .await
    }

    /// Whether Codex's stop hook has ever reported on this installation. Until it has, the
    /// hook most likely still awaits the user's trust.
    pub async fn codex_stop_hook_reported(self) -> Result<bool, Error> {
        self.core
            .store()
            .read(|db| passes::stop_hook_reported(db))
            .await
    }
}
