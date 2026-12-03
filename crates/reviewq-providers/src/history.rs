//! Agent reads of Claude Code transcript files that the file engine in core does not make:
//! locating and proving its files, its opening rows, and its workflow.

mod claude;
mod claude_questions;
mod claude_workflow;
mod format;
mod identity;
mod locator;
mod records;
mod task_plan;
mod tools;

pub(crate) use claude::{claude_anchor, claude_confirm_prompt};
pub(crate) use claude_workflow::claude_workflow_opening;
pub use format::transcript_format;
pub(crate) use locator::{
    claude_lead_source, inspect_claude_lead, verified_claude_child, verified_claude_source,
};
