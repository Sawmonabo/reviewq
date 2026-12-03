//! Disposable official drawings. A saved digest is never a document permission.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use futures_util::future::BoxFuture;
use reviewq_core::Error;
use reviewq_core::actor::Actor;
/// The key of a drawing made ahead, owned with the diagram source it digests.
pub(crate) use reviewq_core::markdown::drawing_digest as digest;
use reviewq_core::markdown::{DRAWING_RECIPE, mermaid_sources};
use reviewq_core::reports::DrawingOutput;
use reviewq_core::transcripts::ContentRequest;
use reviewq_protocol::api::reports::{DocumentDisplay, DrawingHint};
use reviewq_protocol::ids::{PageCursor, ReportHash, RunId};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::http::ApiState;
use crate::http::reply::parse;
pub(super) use chromium::Chromium;

mod chromium;
mod disk;
pub(crate) mod inline;
mod svg;

pub(crate) const TOKEN: &[u8] = b"reviewq-official-drawing-v1";
const BACKOFF: Duration = Duration::from_secs(15);
const BACKOFF_RECORDS: usize = 32;
const PENDING: usize = 4;
const COLLECT: Duration = Duration::from_secs(60);

/// The service that draws official Mermaid drawings and keeps them on disk.
pub(crate) trait DrawingRenderer: Send + Sync {
    fn can_draw(&self, font: Option<&ReportHash>) -> bool;
    fn draw(&self, source: String) -> BoxFuture<'_, Result<DrawingOutput, Error>>;
    fn ready_font(&self, source: &ReportHash) -> Result<Option<ReportHash>, Error>;
    fn publish(
        &self,
        source: ReportHash,
        drawing: DrawingOutput,
    ) -> BoxFuture<'_, Result<(), Error>>;
    fn read(&self, source: ReportHash, font: ReportHash) -> BoxFuture<'_, Result<String, Error>>;
    fn expire(&self) -> BoxFuture<'_, Result<(), Error>>;
}

pub(crate) struct Cache {
    pub(crate) renderer: Option<Arc<dyn DrawingRenderer>>,
    state: Mutex<Producer>,
}

#[derive(Default)]
struct Producer {
    running: bool,
    active: Option<ReportHash>,
    pending: VecDeque<Job>,
    retry: VecDeque<(ReportHash, Instant)>,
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
    Native {
        run: String,
        session: String,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<NativeWindowOwner>,
    },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub(crate) struct NativeWindowOwner {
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

impl Owner {
    pub(crate) fn report(run: &RunId, receipt: &str, hash: &ReportHash) -> Self {
        Self::Report {
            run: run.to_string(),
            receipt: receipt.to_owned(),
            report_hash: hash.to_string(),
        }
    }
}

impl Cache {
    pub(crate) fn enabled(&self) -> bool {
        self.renderer.is_some()
    }

    pub(crate) fn new(
        renderer: Option<Arc<dyn DrawingRenderer>>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Self {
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
}

pub(crate) fn client_font(headers: &HeaderMap) -> Option<ReportHash> {
    headers
        .get("x-reviewq-drawing-font")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

pub(crate) fn observe(
    entry: &Arc<ApiState>,
    actor: &Actor,
    owner: Owner,
    markdown: &str,
    font: Option<&ReportHash>,
) -> Option<DocumentDisplay> {
    let prepare = entry.drawings.renderer.as_ref()?.can_draw(font);
    observe_markdown(entry, actor, owner, markdown, prepare, font)
}

pub(crate) fn known(
    entry: &Arc<ApiState>,
    actor: &Actor,
    owner: Owner,
    markdown: &str,
) -> Option<DocumentDisplay> {
    observe_markdown(entry, actor, owner, markdown, false, None)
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
    state.retry.retain(|(_, start)| start.elapsed() < BACKOFF);
    let mut hints = Vec::new();
    for source in graphs {
        let hash = digest(&source);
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
            && !state.retry.iter().any(|(previous, _)| previous == &hash)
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

async fn build(entry: Arc<ApiState>, renderer: Arc<dyn DrawingRenderer>) {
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
                authorized(&entry, actor.clone(), &owner, hash.as_str()).await?;
                let output = renderer.draw(source).await?;
                authorized(&entry, actor, &owner, hash.as_str()).await?;
                renderer.publish(hash.clone(), output).await
            } => result.is_ok(),
        };
        let Ok(mut state) = entry.drawings.state.lock() else {
            return;
        };
        if !finished {
            if state.retry.len() == BACKOFF_RECORDS {
                state.retry.pop_front();
            }
            state.retry.push_back((hash, Instant::now()));
        }
    }
}

pub(crate) async fn authorized(
    entry: &ApiState,
    actor: Actor,
    owner: &Owner,
    hash: &str,
) -> Result<(), Error> {
    match owner {
        Owner::Report {
            run,
            receipt,
            report_hash,
        } => {
            let value = entry
                .core
                .reports()
                .read_version(actor, parse(run)?, Some(parse(receipt)?), false)
                .await?
                .value;
            if value
                .report
                .is_none_or(|report| report.reference.sha256.as_str() != report_hash)
            {
                return Err(Error::CursorExpired);
            }
        }
        Owner::Native {
            run,
            session,
            source,
            window,
        } => {
            let markdown = if let Some(window) = window {
                entry
                    .core
                    .transcripts()
                    .drawing_source(
                        actor,
                        (parse(run)?, parse(session)?),
                        source,
                        window.byte_start,
                        parse(&window.sha256)?,
                    )
                    .await?
            } else {
                let reply = entry
                    .core
                    .transcripts()
                    .content(
                        actor,
                        parse(run)?,
                        parse(session)?,
                        ContentRequest {
                            reference: source.clone(),
                            cursor: None,
                        },
                        64 * 1024,
                    )
                    .await?;
                if !reply.data.complete || reply.data.reset {
                    return Err(Error::CursorExpired);
                }
                reply.data.text.as_str().to_owned()
            };
            if !mermaid_sources(&markdown)
                .iter()
                .any(|graph| digest(graph).as_str() == hash)
            {
                return Err(Error::CursorExpired);
            }
        }
    }
    Ok(())
}
