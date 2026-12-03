//! The agents ReviewQ works with, each in its own folder.

use reviewq_core::providers::agents::transcript::TranscriptFormat;
use reviewq_core::sessions::identity::HostProvider;

pub mod claude;
pub mod codex;

/// The transcript format of an agent.
pub fn transcript_format(provider: HostProvider) -> &'static dyn TranscriptFormat {
    match provider {
        HostProvider::Codex => &codex::transcript::CODEX,
        HostProvider::Claude => &claude::transcript::CLAUDE,
    }
}
