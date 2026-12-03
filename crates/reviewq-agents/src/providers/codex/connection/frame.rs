//! One frame of a daemon session: writing it, reading it, and the passing failures an error
//! reply names.

use futures_util::{SinkExt, StreamExt};
use reviewq_core::Error;
use serde_json::Value;
use tokio_tungstenite::tungstenite::{Error as WireError, Message};

use super::Socket;

/// What Codex answers when its queue of incoming requests is full: a request to try later.
const OVERLOADED: i64 = -32001;
/// The reason Codex's app server gives in an error reply while it drains to restart.
const SERVER_SHUTTING_DOWN: &str = "serverShuttingDown";

/// How a session's socket ended.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Ended {
    /// A frame larger than `FRAME_LIMIT` came, and was dropped unread.
    TooLarge,
    Closed,
}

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

pub(super) async fn receive_frame(socket: &mut Socket) -> Result<Option<Value>, Ended> {
    let message = match socket.next().await.ok_or(Ended::Closed)? {
        Ok(message) => message,
        Err(WireError::Capacity(_)) => return Err(Ended::TooLarge),
        Err(_) => return Err(Ended::Closed),
    };
    match message {
        Message::Text(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|_| Ended::Closed),
        Message::Ping(_) => {
            socket.flush().await.map_err(|_| Ended::Closed)?;
            Ok(None)
        }
        Message::Close(_) => Err(Ended::Closed),
        _ => Ok(None),
    }
}
