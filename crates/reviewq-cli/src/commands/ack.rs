//! `reviewq ack`: marks only the named notification receipts as read.

use std::path::Path;

use reviewq_protocol::ids::NotificationId;

use crate::client;

type Failure = Box<dyn std::error::Error + Send + Sync>;

pub(crate) async fn ack(data_dir: &Path, ids: Vec<NotificationId>) -> Result<(), Failure> {
    let ids: Vec<_> = ids.iter().map(NotificationId::as_str).collect();
    let body = serde_json::to_vec(&serde_json::json!({"ids":ids}))?;
    client::request(data_dir, "/api/v1/control/ack", &body, 160 * 1024).await
}
