//! One frame of a daemon session: writing it, reading it, and the passing failures an error
//! reply names.

use futures_util::{SinkExt, StreamExt};
use reviewq_core::Error;
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

use super::Socket;

/// What Codex answers when its queue of incoming requests is full: a request to try later.
const OVERLOADED: i64 = -32001;
/// The reason Codex's app server gives in an error reply while it drains to restart.
const SERVER_SHUTTING_DOWN: &str = "serverShuttingDown";

/// The passing failure an error reply of Codex's app server names, if it names one: busy when
/// its request queue is full, and unavailable while it drains to restart, which it marks with
/// the reason `SERVER_SHUTTING_DOWN`, or with only its message in earlier versions, as its own
/// TUI reads it.
pub(super) fn passing_error(frame: &Value) -> Option<Error> {
    let error = frame.get("error")?;
    if error.get("code").and_then(Value::as_i64) == Some(OVERLOADED) {
        return Some(Error::Busy);
    }
    let reason = error.pointer("/data/reason").and_then(Value::as_str);
    let message = error.get("message").and_then(Value::as_str);
    let draining = match reason {
        Some(reason) => reason == SERVER_SHUTTING_DOWN,
        None => message == Some("Server is draining; retry after reconnecting"),
    };
    draining.then_some(Error::Unavailable)
}

pub(super) async fn send(socket: &mut Socket, value: Value) -> Result<(), ()> {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| ())
}

pub(super) async fn receive_frame(socket: &mut Socket) -> Result<Option<Value>, ()> {
    match socket.next().await.ok_or(())?.map_err(|_| ())? {
        Message::Text(text) => serde_json::from_str(&text).map(Some).map_err(|_| ()),
        Message::Ping(_) => {
            socket.flush().await.map_err(|_| ())?;
            Ok(None)
        }
        Message::Close(_) => Err(()),
        _ => Ok(None),
    }
}
