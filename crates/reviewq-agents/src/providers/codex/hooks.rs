//! ReviewQ's own hooks in Codex: the hooks Codex lists and which of them are ReviewQ's, which
//! both trusting them and bringing that trust into open conversations read.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub(super) mod reload;
pub(super) mod trust;

/// One entry of `hooks/list`, as far as choosing ReviewQ's hooks needs it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hook {
    key: String,
    source_path: Option<PathBuf>,
    source: Option<String>,
    handler_type: Option<String>,
    command: Option<String>,
    is_managed: Option<bool>,
    current_hash: Option<String>,
    trust_status: Option<TrustStatus>,
}

/// Codex's trust in one listed hook, read once per hook. `None` in its place is a hook listed
/// without a status, as by Codex before 0.129.0; `Unknown` is a status ReviewQ does not know.
#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum TrustStatus {
    Trusted,
    Untrusted,
    Modified,
    #[serde(other)]
    Unknown,
}

/// A `hooks/list` reply.
#[derive(Deserialize)]
struct Listed {
    data: Vec<DirectoryHooks>,
}

impl Listed {
    /// The hooks of every working directory the reply covers.
    fn hooks(self) -> Vec<Hook> {
        self.data
            .into_iter()
            .flat_map(|layer| layer.hooks)
            .collect()
    }
}

/// The hooks `hooks/list` reports for one working directory.
#[derive(Deserialize)]
struct DirectoryHooks {
    hooks: Vec<Hook>,
}

/// Whether `hook` is one ReviewQ installed: an unmanaged user command hook in `hooks_file`
/// that runs exactly `command`.
fn is_own(hook: &Hook, hooks_file: &Path, command: &str) -> bool {
    hook.source_path.as_deref() == Some(hooks_file)
        && hook.source.as_deref() == Some("user")
        && hook.handler_type.as_deref() == Some("command")
        && hook.is_managed == Some(false)
        && hook.command.as_deref() == Some(command)
}
