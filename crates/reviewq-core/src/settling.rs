//! The settling task: one worker that reads every step ReviewQ wrote to an agent whose result
//! its writer stopped waiting for, until the agent's record settles it. A launch hands its row
//! over at its cut, an answer when its carrier ended, and a restart hands over every open row.
//! Each row is read at the arrival rule's pace, 1 s doubling to 64 s, from its own next check;
//! the task sleeps until the earliest one and wakes early on a hand-over. With nothing open it
//! only waits for a hand-over.
//!
//! A new kind of row joins by implementing `OpenRow` in the feature that owns its table, and
//! handing each open row to `Core::settle_later`; its rows left open at a stop are loaded again
//! by the feature's own loader, called from `run`.

use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::Core;

/// How many due rows one pass takes.
const PAGE: usize = 64;
/// How many reads run at once.
const READS_AT_ONCE: usize = 8;
/// The pace's last step: 1 s doubled six times.
const LAST_DOUBLING: u32 = 6;

/// The rows the settling task holds, and its wake.
#[derive(Default)]
pub(crate) struct Settling {
    rows: Mutex<Vec<Due>>,
    wake: Notify,
}

impl Settling {
    /// Hands `row` to the settling task, to be read first at `at`.
    pub(crate) fn hand_over(&self, row: Box<dyn OpenRow>, at: Instant) {
        if let Ok(mut rows) = self.rows.lock() {
            rows.push(Due { at, reads: 0, row });
        }
        self.wake.notify_one();
    }

    /// The rows due by `now`, at most a page, and the earliest next check of the rest.
    fn take_due(&self, now: Instant) -> (Vec<Due>, Option<Instant>) {
        let Ok(mut rows) = self.rows.lock() else {
            return (Vec::new(), None);
        };
        let mut due = Vec::new();
        let mut index = 0;
        while index < rows.len() && due.len() < PAGE {
            if rows[index].at <= now {
                due.push(rows.swap_remove(index));
            } else {
                index += 1;
            }
        }
        let next = rows.iter().map(|row| row.at).min();
        (due, next)
    }

    /// How many paced reads each held row had.
    #[cfg(test)]
    pub(crate) fn reads(&self) -> Vec<u32> {
        self.rows
            .lock()
            .map(|rows| rows.iter().map(|row| row.reads).collect())
            .unwrap_or_default()
    }

    fn put_back(&self, again: Vec<Due>) {
        if let Ok(mut rows) = self.rows.lock() {
            rows.extend(again);
        }
    }
}

/// One row and its next check.
struct Due {
    at: Instant,
    /// How many paced reads it had, which sets the wait before the next.
    reads: u32,
    row: Box<dyn OpenRow>,
}

/// What a read of an open row gives.
pub enum Next {
    /// The row is settled and leaves the task.
    Settled,
    /// Read it again at the pace.
    Again(Box<dyn OpenRow>),
}

/// A step whose result the agent's record settles.
pub trait OpenRow: Send + 'static {
    /// Reads the agent's record once and records what it shows.
    fn read(self: Box<Self>, core: Core) -> BoxFuture<'static, Next>;
}

impl Core {
    /// Hands `row` to the settling task, to be read first at `at`.
    pub fn settle_later(&self, row: Box<dyn OpenRow>, at: Instant) {
        self.0.settling.hand_over(row, at);
    }
}

/// Runs the settling task until `shutdown`: loads the rows a stop left open, then reads each
/// due row, a page at a time.
pub async fn run(core: Core, mut shutdown: watch::Receiver<bool>) {
    crate::launch::settling::load_open(&core).await;
    crate::sessions::questions::settling::load_open_answers(&core).await;
    crate::sessions::interrupt::load_open_stops(&core).await;
    let settling = &core.0.settling;
    loop {
        let (due, next) = settling.take_due(Instant::now());
        if due.is_empty() {
            let wait = async {
                match next {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = settling.wake.notified() => {}
                () = wait => {}
                changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { return; },
            }
            continue;
        }
        let read = futures_util::stream::iter(due)
            .map(|due| {
                let core = core.clone();
                // A read that panics loses its row, which its own feature keeps where it can;
                // the task and every other row go on.
                futures_util::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(async move {
                    (due.reads, due.row.read(core).await)
                }))
            })
            .buffer_unordered(READS_AT_ONCE)
            .filter_map(|read| async move {
                let (reads, next) = read.ok()?;
                let now = Instant::now();
                match next {
                    Next::Settled => None,
                    Next::Again(row) => Some(Due {
                        at: now + Duration::from_secs(1 << reads.min(LAST_DOUBLING)),
                        reads: reads.saturating_add(1),
                        row,
                    }),
                }
            })
            .collect::<Vec<_>>();
        tokio::pin!(read);
        let again = loop {
            tokio::select! {
                again = &mut read => break again,
                changed = shutdown.changed() => if changed.is_err() || *shutdown.borrow() { return; },
            }
        };
        settling.put_back(again);
    }
}
