//! What stays of the session statements until the Claude agent and the Codex subagent scan
//! take their own: Claude's host trust and readiness context, the key of a discovered Codex
//! subagent, and the recovery episode a finished turn completes.

pub(crate) mod children;
pub(crate) mod claude;
pub(crate) mod recovery;
