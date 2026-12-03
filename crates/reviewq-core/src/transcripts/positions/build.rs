//! A build of stored positions: from where a read's walk stopped, the file is read back piece
//! by piece on a blocking thread, each piece stored in one short write, until a row of every
//! target is passed, byte 0 is reached, or a read, a write or the generation check fails.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use reviewq_protocol::events::ResourceKey;
use reviewq_protocol::ids::SessionKey;

use super::rows;
use crate::transcripts::file::positions::{self, Covered, Targets};
use crate::transcripts::file::{Cancel, FileSource, locate, position};
use crate::transcripts::session::TranscriptSession;
use crate::{Core, Error, WeakCore};

#[cfg(test)]
mod tests;

/// Takes the session out of the queued set when its build ends.
struct Queued {
    core: WeakCore,
    key: SessionKey,
}

impl Drop for Queued {
    fn drop(&mut self) {
        if let Ok(core) = self.core.upgrade()
            && let Ok(mut queued) = core.0.transcripts.positions.queued.lock()
        {
            queued.remove(&self.key);
        }
    }
}

/// Where a build is: the file row, the stored range it extends, and the range it meets next.
struct Reach {
    file: i64,
    /// The start of the build's stored range, once it has one.
    stored: Option<u64>,
    /// The next byte to read back from.
    low: u64,
    /// The end of the build's range and its witness.
    end: Covered,
    floor: Option<Covered>,
}

/// What every piece of one build reads and writes for.
struct Step<'a> {
    source: &'a Arc<FileSource>,
    generation: &'a str,
    key: &'a SessionKey,
    cancel: &'a Arc<AtomicBool>,
}

impl Step<'_> {
    /// Reads one piece back on a blocking thread and stores it in one write, which also joins
    /// the range it reached and, when the build ends with it, records the `history` event.
    /// Returns whether it recorded the event.
    async fn piece(
        &self,
        weak: &WeakCore,
        reach: &mut Reach,
        targets: &mut Targets,
    ) -> Result<bool, Error> {
        let floor = reach.floor.as_ref().map_or(0, |floor| floor.end);
        let (source, cancel, generation) = (
            self.source.clone(),
            self.cancel.clone(),
            self.generation.to_owned(),
        );
        let (low, mut seeking) = (reach.low, targets.clone());
        let piece = tokio::task::spawn_blocking(move || {
            let piece = positions::scan(&source, low, floor, &mut seeking, &cancel)?;
            if position::generation(&source)? != generation {
                return Err(Error::CursorExpired);
            }
            Ok((piece, seeking))
        })
        .await
        .map_err(|_| Error::Unavailable)??;
        let (piece, mut seeking) = piece;
        let (file, stored, end, met) = (
            reach.file,
            reach.stored,
            reach.end.clone(),
            reach.floor.clone(),
        );
        let key = self.key.clone();
        let (low, seeking, floor, announced) = weak
            .upgrade()?
            .store()
            .write(move |tx| {
                let low = rows::piece(
                    tx,
                    file,
                    &piece.marks,
                    (stored, piece.low, &end),
                    met.as_ref(),
                    &mut seeking,
                )?;
                let floor = match &met {
                    Some(range) if range.start == low => rows::below(tx, file, low)?,
                    _ => met,
                };
                let ending = low == 0 || seeking.passed();
                if ending {
                    crate::events::record(tx, &[ResourceKey::History(Some(key))])?;
                }
                Ok::<_, Error>((low, seeking, floor, ending))
            })
            .await?;
        *targets = seeking;
        reach.stored = Some(low);
        reach.low = low;
        reach.floor = floor;
        Ok(announced)
    }
}

/// Spawns a build for the session unless one is queued or running.
pub(super) fn request(
    core: &Core,
    session: TranscriptSession,
    generation: String,
    from: u64,
    targets: Targets,
) {
    let key = session.target.session_key().clone();
    let builds = &core.0.transcripts.positions;
    let Ok(mut queued) = builds.queued.lock() else {
        return;
    };
    if from == 0 || targets.passed() || !queued.insert(key.clone()) {
        return;
    }
    drop(queued);
    let permit = builds.permit.clone();
    let queued = Queued {
        core: core.downgrade(),
        key,
    };
    tokio::spawn(async move {
        let Ok(_permit) = permit.acquire_owned().await else {
            return;
        };
        let _ = run(&queued.core, session, generation, from, targets).await;
        drop(queued);
    });
}

/// Runs one build for the session's file to its end.
async fn run(
    weak: &WeakCore,
    session: TranscriptSession,
    generation: String,
    from: u64,
    targets: Targets,
) -> Result<(), Error> {
    let format = weak
        .upgrade()?
        .transcripts()
        .files()
        .format(session.binding.identity().provider())?;
    let key = session.target.session_key().clone();
    build(weak, &key, &generation, (from, targets), move |cancel| {
        locate::open(format, &session, cancel)?.ok_or(Error::NotFound)
    })
    .await
}

/// Builds from `from` in the file `open` gives, until a row of every target is passed. A build
/// that stored a piece ends with a `history` event for the session; one that stored nothing
/// sends none, so a failure cannot start a loop.
async fn build(
    weak: &WeakCore,
    key: &SessionKey,
    generation: &str,
    (from, mut targets): (u64, Targets),
    open: impl FnOnce(&AtomicBool) -> Result<FileSource, Error> + Send + 'static,
) -> Result<(), Error> {
    let stop = Cancel::new();
    let cancel = stop.flag();
    let (source, witness) = {
        let (cancel, generation) = (cancel.clone(), generation.to_owned());
        tokio::task::spawn_blocking(move || {
            let source = open(&cancel)?;
            if position::generation(&source)? != generation {
                return Err(Error::CursorExpired);
            }
            let witness = positions::witness(&source, from)?;
            Ok((Arc::new(source), witness))
        })
        .await
        .map_err(|_| Error::Unavailable)??
    };
    let mut reach = prepare(
        weak,
        key,
        generation,
        &source,
        (from, witness),
        &mut targets,
    )
    .await?;
    let mut unannounced = false;
    let result = loop {
        if reach.low == 0 || targets.passed() {
            break Ok(());
        }
        let step = Step {
            source: &source,
            generation,
            key,
            cancel: &cancel,
        };
        match step.piece(weak, &mut reach, &mut targets).await {
            Ok(announced) => unannounced = !announced,
            Err(error) => break Err(error),
        }
    };
    if unannounced && let Ok(core) = weak.upgrade() {
        let key = key.clone();
        core.store()
            .write(move |tx| {
                crate::events::record(tx, &[ResourceKey::History(Some(key))]).map(|_| ())
            })
            .await?;
    }
    result
}

/// Drops the session's rows of other generations, and this generation's rows when a range's
/// witness no longer holds, then finds where the build starts: the start of the range that
/// holds `from`, or `from`. The targets that range already holds below `from` are dropped, so a
/// repeated request reads nothing. Nothing is written when nothing changes.
async fn prepare(
    weak: &WeakCore,
    key: &SessionKey,
    generation: &str,
    source: &Arc<FileSource>,
    (from, witness): (u64, [u8; 32]),
    targets: &mut Targets,
) -> Result<Reach, Error> {
    let store = || weak.upgrade();
    let (session, stored) = (key.as_str().to_owned(), generation.to_owned());
    let (other, known) = {
        let (session, stored) = (session.clone(), stored.clone());
        store()?
            .store()
            .read(move |db| {
                Ok::<_, Error>((
                    rows::other_file(db, &session, &stored)?.is_some(),
                    rows::file(db, &session, &stored)?,
                ))
            })
            .await?
    };
    if other {
        loop {
            let (session, stored) = (session.clone(), stored.clone());
            let done = store()?
                .store()
                .write(move |tx| match rows::other_file(tx, &session, &stored)? {
                    Some(file) => rows::drop_step(tx, file).map(|_| false),
                    None => Ok::<_, Error>(true),
                })
                .await?;
            if done {
                break;
            }
        }
    }
    let ensure = || {
        let (session, stored) = (session.clone(), stored.clone());
        async move {
            store()?
                .store()
                .write(move |tx| rows::ensure_file(tx, &session, &stored))
                .await
        }
    };
    let mut file = match known {
        Some(file) => file,
        None => ensure().await?,
    };
    let ranges = store()?
        .store()
        .read(move |db| rows::ranges(db, file))
        .await?;
    let checked = source.clone();
    let holds =
        tokio::task::spawn_blocking(move || ranges.iter().all(|range| range.holds(&checked)))
            .await
            .map_err(|_| Error::Unavailable)?;
    if !holds {
        while !store()?
            .store()
            .write(move |tx| rows::drop_step(tx, file))
            .await?
        {}
        file = ensure().await?;
    }
    let seeking = targets.clone();
    let (holding, floor, seeking) = store()?
        .store()
        .read(move |db| {
            let mut seeking = seeking;
            let holding = rows::holding(db, file, from)?;
            if let Some(range) = &holding {
                rows::settle(db, file, (range.start, from), &mut seeking)?;
            }
            let low = holding.as_ref().map_or(from, |range| range.start);
            Ok::<_, Error>((holding, rows::below(db, file, low)?, seeking))
        })
        .await?;
    *targets = seeking;
    Ok(match holding {
        Some(range) => Reach {
            file,
            stored: Some(range.start),
            low: range.start,
            end: range,
            floor,
        },
        None => Reach {
            file,
            stored: None,
            low: from,
            end: Covered {
                start: from,
                end: from,
                witness,
            },
            floor,
        },
    })
}
