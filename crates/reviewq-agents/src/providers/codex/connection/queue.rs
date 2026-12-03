//! The requests callers queue for the loop that owns a daemon session, and whether the loop
//! began writing each one.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use reviewq_core::sessions::{QuestionAnswer, QuestionForm};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::{AnswerError, CallError, DEADLINE, Effect, Reply, Served};

/// The loop's two queues: plain requests, and those written only once their check passes.
pub(super) struct Inbox {
    pub(super) plain: mpsc::Receiver<Rpc>,
    pub(super) guarded: mpsc::Receiver<Guarded>,
}

/// A queued request that is written only once its check passes.
pub(super) enum Guarded {
    Rpc(Rpc, Effect),
    Answer(AnswerRequest),
}

/// A queued request. The loop writes it only by `write_by`, the same time its caller's wait
/// for a place and for the guard check end; past it the request is answered `BeforeSend`
/// with `Busy`, unsent.
pub(super) struct Rpc {
    pub(super) method: &'static str,
    pub(super) params: Value,
    pub(super) write_by: Instant,
    pub(super) state: RequestWrite,
    pub(super) reply: oneshot::Sender<Result<Reply, CallError>>,
    /// For a delivery: told the session the moment the loop takes the request to write it.
    /// Its reply then waits without a deadline.
    pub(super) wrote: Option<oneshot::Sender<Arc<Served>>>,
    /// Told when a frame over `FRAME_LIMIT` ends the session while it waits for its reply.
    pub(super) told: bool,
}

/// A queued answer, written only by `write_by` as an `Rpc` is.
pub(super) struct AnswerRequest {
    pub(super) answer: QuestionAnswer,
    pub(super) form: QuestionForm,
    pub(super) write_by: Instant,
    pub(super) state: RequestWrite,
    pub(super) reply: oneshot::Sender<Result<QuestionForm, AnswerError>>,
}

/// Whether the loop began writing a request, shared with its caller. A caller that stops
/// waiting withdraws a request that was never written, so the loop never writes it, and so
/// `Uncertain` means on every path that the request may have been sent.
#[derive(Clone, Default)]
pub(super) struct RequestWrite(Arc<AtomicU8>);

impl RequestWrite {
    /// Taken by the loop just before it writes: false when the caller withdrew the request.
    pub(super) fn write(&self) -> bool {
        self.moves(WriteState::Queued, WriteState::Written)
    }

    /// Taken by a caller that stops waiting: true when the request was never written, and now
    /// never will be.
    pub(super) fn withdraw(&self) -> bool {
        self.moves(WriteState::Queued, WriteState::Withdrawn)
    }

    fn moves(&self, from: WriteState, to: WriteState) -> bool {
        self.0
            .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Where a request is in its write, as one byte: queued, which is where every request starts,
/// then written by the loop or withdrawn by its caller, whichever comes first.
#[repr(u8)]
#[derive(Clone, Copy)]
enum WriteState {
    Queued = 0,
    Written = 1,
    Withdrawn = 2,
}

/// A caller's hold on its request's `RequestWrite`. Dropped with the caller's future, it
/// withdraws a request not yet written, so the loop never writes a request nobody waits for;
/// one already written stays written, and its dropped caller reports nothing.
pub(super) struct Withdraw(pub(super) RequestWrite);

impl Drop for Withdraw {
    fn drop(&mut self) {
        self.0.withdraw();
    }
}

/// How long a caller waits for the loop's answer: the loop writes a request by `write_by` or
/// answers it unsent, a write takes at most `DEADLINE`, and so does the wait for its reply.
pub(super) fn answer_by(write_by: Instant) -> Instant {
    write_by + DEADLINE + DEADLINE
}
