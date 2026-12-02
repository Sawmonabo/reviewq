//! Ephemeral frames for an authenticated browser desktop notification channel.

use serde::{Deserialize, Serialize};

use crate::ids::ResourceId;

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum BrowserFrame {
    Hello { csrf_token: String },
    Accept { notification_id: ResourceId },
    Decline { notification_id: ResourceId },
    Displayed { notification_id: ResourceId },
    Failed { notification_id: ResourceId },
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum DesktopFrame<'a> {
    Ready,
    Offer {
        notification_id: &'a str,
        title: &'static str,
        body: &'a str,
        event_count: u16,
    },
    Display {
        notification_id: &'a str,
    },
    Cancel {
        notification_id: &'a str,
    },
}
