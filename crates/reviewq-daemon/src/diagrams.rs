//! Disposable official drawings. A saved digest is never a document permission.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reviewq_core::Error;
use reviewq_core::actor::Actor;
use reviewq_core::markdown::{DRAWING_RECIPE, drawing_digest, mermaid_sources};
use reviewq_protocol::api::reports::{DocumentDisplay, DrawingHint};
use reviewq_protocol::ids::{PageCursor, ReportHash, RunId};
use reviewq_utils::idle_cache::{Boundary, IdleCache};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::http::ApiState;
use crate::http::reply::parse;
use chromium::Chromium;

mod chromium;
mod disk;
pub(crate) mod hints;
pub(crate) mod inline;
mod svg;

pub(crate) const TOKEN: &[u8] = b"reviewq-official-drawing-v1";
/// The largest drawing the renderer stores and reads back; `MAX_SAVED_SVG_BYTES` in
/// `web/src/api/drawings.ts` is the browser's twin.
const MAX_DRAWING_BYTES: usize = 64 * 1024;
const BACKOFF: Duration = Duration::from_secs(15);
const BACKOFF_RECORDS: usize = 32;
const PENDING: usize = 4;
const COLLECT: Duration = Duration::from_secs(60);

struct DrawingOutput {
    svg: String,
    /// Fingerprint of the fonts the fixed producer page actually used.
    font: ReportHash,
}

/// The drawing service: the renderer, when it opened, and the queue of drawings it makes ahead.
pub(crate) struct Cache {
    renderer: Option<Arc<Chromium>>,
    state: Mutex<Producer>,
}

impl Cache {
    /// Opens the renderer over the stored drawings in `data_dir`, which draws only when
    /// `executable` is given, and expires stored drawings every minute until shutdown.
    pub(crate) async fn open(
        executable: Option<PathBuf>,
        web: PathBuf,
        data_dir: PathBuf,
        mut shutdown: watch::Receiver<bool>,
    ) -> Self {
        let renderer =
            tokio::task::spawn_blocking(move || Chromium::open(executable, web, data_dir))
                .await
                .ok()
                .flatten()
                .map(Arc::new);
        if let Some(renderer) = &renderer {
            let weak = Arc::downgrade(renderer);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = shutdown.changed() => break,
                        () = tokio::time::sleep(COLLECT) => {}
                    }
                    let Some(renderer) = weak.upgrade() else {
                        break;
                    };
                    let _ = renderer.expire().await;
                }
            });
        }
        Self {
            renderer,
            state: Mutex::new(Producer::default()),
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.renderer.is_some()
    }

    /// The stored drawing of `source` in `font`; `NotFound` when there is none or no renderer.
    pub(crate) async fn read(&self, source: &str, font: &str) -> Result<String, Error> {
        let renderer = self.renderer.as_ref().ok_or(Error::NotFound)?;
        renderer.read(parse(source)?, parse(font)?).await
    }
}

struct Producer {
    running: bool,
    active: Option<ReportHash>,
    pending: VecDeque<Job>,
    /// Drawings that failed or were cut, not queued again for `BACKOFF`.
    retry: IdleCache<ReportHash, ()>,
}

impl Default for Producer {
    fn default() -> Self {
        Self {
            running: false,
            active: None,
            pending: VecDeque::new(),
            retry: IdleCache::new(BACKOFF_RECORDS, BACKOFF, Boundary::KeepBelow),
        }
    }
}

struct Job {
    actor: Actor,
    owner: Owner,
    source: String,
    hash: ReportHash,
    font: Option<ReportHash>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub(crate) enum Owner {
    Report {
        run: String,
        receipt: String,
        report_hash: String,
    },
    /// Sealed as `native`, so a transcript's drawing reference keeps its length and the
    /// transcript page fits as many items as before.
    #[serde(rename = "native")]
    Transcript {
        run: String,
        session: String,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<TranscriptWindowOwner>,
    },
}

impl Owner {
    pub(crate) fn report(run: &RunId, receipt: &str, hash: &ReportHash) -> Self {
        Self::Report {
            run: run.to_string(),
            receipt: receipt.to_owned(),
            report_hash: hash.to_string(),
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) struct TranscriptWindowOwner {
    pub(crate) byte_start: u64,
    pub(crate) sha256: String,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Locator {
    pub(crate) owner: Owner,
    pub(crate) source_hash: ReportHash,
    pub(crate) recipe: String,
    pub(crate) font: String,
}

fn observe_markdown(
    entry: &Arc<ApiState>,
    actor: &Actor,
    owner: Owner,
    markdown: &str,
    prepare: bool,
    font: Option<&ReportHash>,
) -> Option<DocumentDisplay> {
    let renderer = entry.drawings.renderer.as_ref()?.clone();
    let graphs = mermaid_sources(markdown);
    if graphs.is_empty() {
        return None;
    }
    let mut state = entry.drawings.state.lock().ok()?;
    state.retry.expire(Instant::now(), |()| false);
    let mut hints = Vec::new();
    for source in graphs {
        let hash = drawing_digest(&source);
        let Ok(ready) = renderer.ready_font(&hash) else {
            continue;
        };
        if let Some(ready_font) = ready {
            if hints
                .iter()
                .any(|hint: &DrawingHint| hint.source_sha256.as_str() == hash.as_str())
            {
                continue;
            }
            if let (Some(source_sha256), Some(font)) = (
                ReportHash::new(hash.as_str()).ok(),
                ReportHash::new(ready_font.as_str()).ok(),
            ) {
                let locator = Locator {
                    owner: owner.clone(),
                    source_hash: source_sha256.clone(),
                    recipe: DRAWING_RECIPE.to_owned(),
                    font: ready_font.to_string(),
                };
                if let Some(reference) = entry
                    .core
                    .encode_cursor(TOKEN, &locator)
                    .ok()
                    .and_then(|cursor| PageCursor::new(&cursor).ok())
                {
                    hints.push(DrawingHint {
                        reference,
                        source_sha256,
                        recipe: locator.recipe,
                        font,
                    });
                }
            }
        } else if prepare
            && state.pending.len() < PENDING
            && state.active.as_ref() != Some(&hash)
            && !state.pending.iter().any(|job| job.hash == hash)
            && state.retry.get(&hash).is_none()
        {
            state.pending.push_back(Job {
                actor: actor.clone(),
                owner: owner.clone(),
                source,
                hash,
                font: font.cloned(),
            });
        }
    }
    if !state.running && !state.pending.is_empty() {
        state.running = true;
        tokio::spawn(build(entry.clone(), renderer));
    }
    (!hints.is_empty()).then_some(DocumentDisplay {
        drawings: hints,
        table: None,
    })
}

async fn build(entry: Arc<ApiState>, renderer: Arc<Chromium>) {
    let mut shutdown = entry.shutdown.clone();
    loop {
        let Job {
            actor,
            owner,
            source,
            hash,
            font,
        } = {
            let Ok(mut state) = entry.drawings.state.lock() else {
                return;
            };
            let Some(job) = state.pending.pop_front() else {
                state.running = false;
                state.active = None;
                return;
            };
            state.active = Some(job.hash.clone());
            job
        };
        if !renderer.can_draw(font.as_ref()) || !matches!(renderer.ready_font(&hash), Ok(None)) {
            continue;
        }
        let finished = tokio::select! {
            _ = shutdown.changed() => break,
            result = async {
                hints::authorized(&entry, actor.clone(), &owner, hash.as_str()).await?;
                let output = renderer.draw(source).await?;
                hints::authorized(&entry, actor, &owner, hash.as_str()).await?;
                renderer.publish(hash.clone(), output).await
            } => result.is_ok(),
        };
        let Ok(mut state) = entry.drawings.state.lock() else {
            return;
        };
        if !finished {
            let _ = state.retry.insert(hash, (), Instant::now(), |()| false);
        }
    }
}
