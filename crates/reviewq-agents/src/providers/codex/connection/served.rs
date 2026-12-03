//! The daemon session a reply comes from.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use reviewq_platform::process::ProcessIdentity;
use serde_json::Value;

use super::tool_startups::ToolStartups;

/// One daemon session of a connection, as reading a conversation's hooks from it needs.
/// Every reply comes with the session that answered it, so a reply is judged only by what
/// that same daemon showed.
pub(in crate::providers::codex) struct Served {
    /// `hooks.json` in the daemon's Codex home, named as the daemon names its hooks.
    pub(in crate::providers::codex) hooks_file: PathBuf,
    /// Whether this daemon lists one conversation's hooks, once a hook check on this session
    /// asked it (`hooks::reload::scope_probe`). Connecting does not ask.
    scoped: OnceLock<bool>,
    /// What this session reports of starting ReviewQ's tools in its conversations.
    pub(in crate::providers::codex) tools: ToolStartups,
    /// The daemon that answers this session.
    pub(in crate::providers::codex) server: Server,
}

/// The daemon behind one session, as the arrival rule needs it.
#[derive(Clone, Default)]
pub(in crate::providers::codex) struct Server {
    /// Its process, read from the socket's peer when it is visible from here. It holds every
    /// request the session writes, so its end ends the wait for their record.
    pub(in crate::providers::codex) process: Option<ProcessIdentity>,
    /// Whether its record names ReviewQ's delivery ID on the input it takes; on an older
    /// daemon the success reply is the proof of arrival.
    pub(in crate::providers::codex) records_client_ids: bool,
}

impl Served {
    pub(super) fn new(hooks_file: PathBuf, server: Server) -> Self {
        Self {
            hooks_file,
            scoped: OnceLock::new(),
            tools: ToolStartups::default(),
            server,
        }
    }

    /// Whether this daemon lists one conversation's hooks, when a check on this session
    /// has learned it.
    pub(in crate::providers::codex) fn thread_scoped(&self) -> Option<bool> {
        self.scoped.get().copied()
    }

    /// Keeps what the daemon of this session answered to `hooks::reload::scope_probe`.
    pub(in crate::providers::codex) fn learn_scope(&self, scoped: bool) {
        let _ = self.scoped.set(scoped);
    }
}

/// A raw reply frame with the session that answered it.
pub(in crate::providers::codex) type Reply = (Value, Arc<Served>);
