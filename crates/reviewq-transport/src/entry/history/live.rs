use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{Stream, stream};
use reviewq_core::Error;
use reviewq_core::providers::agents::identity::SessionTarget;
use reviewq_core::transcripts::{StreamEvent, StreamEventKind};
use reviewq_protocol::ids::{RunId, SessionKey};
use serde::Serialize;

use crate::entry::error::ApiPath as Path;
use crate::entry::pages::parse;
use crate::entry::{ApiError, Entry};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Delta<'a> {
    run_id: &'a str,
    session_key: &'a str,
    generation: &'a str,
    turn_id: &'a str,
    entry_id: &'a str,
    block: u16,
    offset: u64,
    text: &'a str,
    provisional: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Notice<'a> {
    run_id: &'a str,
    session_key: &'a str,
    generation: Option<&'a str>,
    availability: &'static str,
}

pub(super) async fn live(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    Path((run, session)): Path<(String, String)>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let run: RunId = parse(&run)?;
    let session: SessionKey = parse(&session)?;
    let actor = entry.auth.browser_actor(&headers, false)?;
    let source = entry
        .core
        .transcripts()
        .session(actor, run, session)
        .await?
        .value;
    let permit = entry
        .event_slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Busy)?;
    let reader = entry.clone();
    let feed = entry.core.transcripts().stream(
        &entry.transcripts,
        source,
        Box::new(move || reader.auth.browser_actor(&headers, false).ok()),
        entry.shutdown.clone(),
    )?;
    let events = stream::unfold((feed, permit), |(mut feed, permit)| async move {
        let event = feed.next().await?;
        let event = sse_event(feed.target(), event).ok()?;
        Some((Ok(event), (feed, permit)))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn sse_event(target: &SessionTarget, event: StreamEvent) -> Result<Event, axum::Error> {
    let (run, session) = (target.run_id(), target.session_key());
    match event {
        StreamEvent::Notice {
            kind,
            generation,
            availability,
        } => Event::default().event(kind.as_str()).json_data(&Notice {
            run_id: run.as_str(),
            session_key: session.as_str(),
            generation: generation.as_deref(),
            availability: availability.as_str(),
        }),
        StreamEvent::Delta {
            generation,
            fragment,
        } => Event::default()
            .event(StreamEventKind::Delta.as_str())
            .json_data(&Delta {
                run_id: run.as_str(),
                session_key: session.as_str(),
                generation: &generation,
                turn_id: fragment.turn.as_str(),
                entry_id: fragment.entry.as_str(),
                block: 0,
                offset: fragment.offset,
                text: &fragment.text,
                provisional: true,
            }),
    }
}
