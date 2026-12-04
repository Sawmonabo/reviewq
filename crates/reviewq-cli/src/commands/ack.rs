//! `reviewq ack`: marks only the named notification receipts as read, in pieces of at most
//! `MAX_INBOX_SELECTION` ids, each one change that marks all of its ids or none.

use std::path::Path;

use reviewq_protocol::api::notifications::MAX_INBOX_SELECTION;
use reviewq_protocol::control::ACK;
use reviewq_protocol::ids::NotificationId;

use crate::client;

type Failure = Box<dyn std::error::Error + Send + Sync>;

/// Sends the pieces in order and prints each one's reply. A failing piece ends the command,
/// so it and every piece after it change nothing.
pub(crate) async fn ack(data_dir: &Path, ids: Vec<NotificationId>) -> Result<(), Failure> {
    let ids: Vec<_> = ids.iter().map(NotificationId::as_str).collect();
    let bodies = ids
        .chunks(MAX_INBOX_SELECTION)
        .map(|piece| serde_json::to_vec(&serde_json::json!({"ids":piece})))
        .collect::<Result<Vec<_>, _>>()?;
    client::request(data_dir, ACK, bodies).await
}
