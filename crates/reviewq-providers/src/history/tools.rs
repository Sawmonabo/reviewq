//! Which Claude tool results a transcript shows.

use reviewq_core::transcripts::tools::label;

/// Whether a result of the Claude tool `name` is shown under its call.
pub(super) fn visible_claude_result(name: &str) -> bool {
    matches!(
        label(name),
        "Assignment"
            | "Plan"
            | "AgentSpawn"
            | "AgentMessage"
            | "CommandExecution"
            | "FileRead"
            | "FileSearch"
            | "TextSearch"
            | "FileEdit"
            | "WebSearch"
            | "WebFetch"
            | "WebFind"
            | "ImageView"
    )
}
