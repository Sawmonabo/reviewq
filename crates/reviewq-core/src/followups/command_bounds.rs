//! A monitor command's own bounds: its state, its selection's sizes and IDs, and each original
//! note ID as the Git hosting provider writes it.

use std::collections::HashSet;

use reviewq_protocol::api::followups::MonitorState;

use super::MAX_SELECTED_NOTES;
use super::commands::{MonitorCommand, Selection};
use crate::Error;
use crate::providers::git_hosting::provider::GitHostingIdKind;
use crate::providers::ids::ProviderIds;

/// The longest discussion ID a selection names.
const MAX_DISCUSSION_ID_BYTES: usize = 256;
/// The most findings one selected discussion names.
const MAX_FINDINGS: usize = 50;
/// The longest finding ID a selection names.
const MAX_FINDING_ID_BYTES: usize = 64;

/// A command's own bounds, with each original note ID exactly as the Git hosting provider
/// writes it.
pub(super) fn validate(ids: ProviderIds<'_>, command: &MonitorCommand) -> Result<(), Error> {
    let MonitorCommand::Configure {
        state, selections, ..
    } = command
    else {
        return Ok(());
    };
    if *state == MonitorState::Archived {
        return Err(Error::InvalidRequest);
    }
    for id in selections
        .iter()
        .flat_map(|selection| &selection.original_note_ids)
    {
        ids.exact_hosting(GitHostingIdKind::Note, id.as_str())?;
    }
    validate_selections(selections)
}

/// The bounds of a selection: at most 500 discussions and notes, each discussion and note once,
/// short discussion and finding IDs without control characters, and at most 50 findings each.
pub(super) fn validate_selections(selections: &[Selection]) -> Result<(), Error> {
    if selections.len() > usize::from(MAX_SELECTED_NOTES) {
        return Err(Error::InvalidRequest);
    }
    let mut notes = HashSet::new();
    let mut discussions = HashSet::new();
    for selection in selections {
        if selection.discussion_id.is_empty()
            || selection.discussion_id.len() > MAX_DISCUSSION_ID_BYTES
            || selection.discussion_id.chars().any(char::is_control)
            || !discussions.insert(&selection.discussion_id)
            || selection.original_note_ids.is_empty()
            || selection.finding_ids.len() > MAX_FINDINGS
            || selection.finding_ids.iter().any(|id| {
                id.is_empty() || id.len() > MAX_FINDING_ID_BYTES || id.chars().any(char::is_control)
            })
        {
            return Err(Error::InvalidRequest);
        }
        for id in &selection.original_note_ids {
            if !notes.insert(id) || notes.len() > usize::from(MAX_SELECTED_NOTES) {
                return Err(Error::InvalidRequest);
            }
        }
    }
    Ok(())
}
