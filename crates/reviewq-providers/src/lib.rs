//! External source and native integrations.

mod claude;
mod codex;
mod history;
mod question_wire;
mod terminal;
mod workflow;

pub use claude::{Claude, ClaudeCli, ClaudeWorkflow};
pub use codex::{
    Codex, HookRevocation, MCP_SERVER as CODEX_MCP_SERVER, approve_hooks as approve_codex_hooks,
    revoke_hooks as revoke_codex_hooks,
};
pub use history::{CodexQuestionReads, transcript_format};
pub use terminal::{Terminal, TerminalProvider};
pub use workflow::Workflows;
