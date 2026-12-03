use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use reviewq_agents::link::{Linked, protocol};
use reviewq_core::Error;
use reviewq_core::events::Snapshot;
use reviewq_core::sessions::identity::LeadTarget;
use reviewq_core::sessions::{ClaudeContext, link_proven};
use reviewq_protocol::api::queue::ReviewSelection;
use reviewq_protocol::reply::Success;
use reviewq_utils::fs::AbsolutePath;
use serde::{Deserialize, Serialize};

use super::auth::Bridge;
use super::error::ApiBytes;
use super::{ApiError, Entry};

pub(super) mod claude;
pub(super) mod register;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ClaudeCommand {
    protocol_version: u16,
    session_id: String,
    profile: std::path::PathBuf,
    cwd: std::path::PathBuf,
    transcript: Option<std::path::PathBuf>,
    target: Option<String>,
}

impl ClaudeCommand {
    fn context(&self) -> Result<ClaudeContext, Error> {
        fn absolute(path: std::path::PathBuf) -> Result<AbsolutePath, Error> {
            AbsolutePath::from_canonical(path).map_err(|_| Error::InvalidRequest)
        }
        Ok(ClaudeContext {
            session_id: self.session_id.parse().map_err(|_| Error::InvalidRequest)?,
            profile: absolute(self.profile.clone())?,
            cwd: absolute(self.cwd.clone())?,
            transcript: self.transcript.clone().map(absolute).transpose()?,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeRegistration {
    protocol_version: u16,
    registration: Option<ReviewSelection>,
    pending_launch: bool,
}

pub(super) async fn claude_registration(
    State(entry): State<Arc<Entry>>,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Response, ApiError> {
    let command: ClaudeCommand = bridge.command(&bytes, 16_384)?;
    protocol(command.protocol_version)?;
    if command.target.is_some() {
        return Err(Error::InvalidRequest.into());
    }
    let context = command.context()?;
    let companion = entry.claude.as_ref().ok_or(Error::Unavailable)?;
    if !companion.accepts_profile(&context.profile) {
        return Err(Error::Forbidden.into());
    }
    let registered = match claude::verified_context(&entry, command).await {
        Ok((lead, _)) => Some(entry.core.sessions().lead(lead.binding().clone()).await?),
        Err(Error::NotFound) => None,
        Err(error) => return Err(error.into()),
    };
    let (registration, cursor) = match registered {
        Some(value) => (
            value.value.as_ref().map(selection).transpose()?,
            value.cursor,
        ),
        None => (None, entry.committed()?),
    };
    let pending_launch =
        registration.is_none() && entry.store.pending_claude_launch(context).await?;
    Ok(Json(Success {
        data: ClaudeRegistration {
            protocol_version: 1,
            registration,
            pending_launch,
        },
        cursor,
    })
    .into_response())
}

pub(super) async fn claude_link(
    State(entry): State<Arc<Entry>>,
    headers: HeaderMap,
    bridge: Bridge,
    ApiBytes(bytes): ApiBytes,
) -> Result<Response, ApiError> {
    let command: ClaudeCommand = bridge.command(&bytes, 16_384)?;
    protocol(command.protocol_version)?;
    let companion = entry.claude.as_deref().ok_or(Error::Unavailable)?;
    let source = entry.core.settings().reader().await?;
    let proof = companion.prove(command.context()?).await?;
    let target = command.target.ok_or(Error::InvalidRequest)?;
    claude::require_companion_to_link(&entry, &headers, &proof.binding).await?;
    let linked = link_proven(&entry.core, source.as_ref(), proof, target).await?;
    link_response(linked)
}

/// Answers a link to one review. A target that named several failed before this with
/// `Error::Ambiguous`, which the error reply writes as `409` with the candidates.
fn link_response(registered: Snapshot<LeadTarget>) -> Result<Response, ApiError> {
    let response = Success {
        data: Linked::new(&registered.value, None),
        cursor: registered.cursor,
    };
    Ok(Json(response).into_response())
}

fn selection(target: &LeadTarget) -> Result<ReviewSelection, Error> {
    Ok(ReviewSelection::WithLead {
        review_id: target.review_id().clone(),
        run_id: target.run_id().clone(),
        lead_session_key: target.session_key().clone(),
    })
}
