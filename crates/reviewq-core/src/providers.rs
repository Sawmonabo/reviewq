//! What core holds of each provider, and the checks every Git hosting and issue tracker
//! provider makes the same way.

use std::borrow::Cow;
use std::time::Duration;

use url::Url;

use crate::error::{ProblemKind, ProviderProblem};
use crate::providers::agents::registry::AgentRegistry;
use crate::providers::agents::transcript::TranscriptFormat;
use crate::providers::connections::VerifiedAccount;
use crate::providers::git_hosting::registry::GitHostingRegistry;
use crate::providers::issue_trackers::registry::IssueTrackerRegistry;
use crate::sessions::identity::HostProvider;
use crate::transcripts::file::Formats;
use crate::{Error, Result};

pub mod agents;
pub mod connections;
pub mod git_hosting;
pub mod http;
pub mod issue_trackers;

/// The built providers of all three kinds, which core features look a provider up in, and
/// each agent's transcript file format.
pub struct Registries {
    agents: AgentRegistry,
    git_hosting: GitHostingRegistry,
    issue_trackers: IssueTrackerRegistry,
    transcript_formats: Formats,
}

impl Registries {
    /// Holds the three registries and the transcript formats. `Internal` when providers of two
    /// kinds share an ID, since one notifications column holds both agent and Git hosting
    /// sources: ReviewQ does not start.
    pub fn new(
        agents: AgentRegistry,
        git_hosting: GitHostingRegistry,
        issue_trackers: IssueTrackerRegistry,
        transcript_formats: Formats,
    ) -> Result<Self> {
        let mut ids: Vec<&'static str> = Vec::new();
        for id in agents
            .iter()
            .map(|agent| agent.provider.descriptor().id)
            .chain(git_hosting.iter().map(|provider| provider.descriptor().id))
            .chain(
                issue_trackers
                    .iter()
                    .map(|provider| provider.descriptor().id),
            )
        {
            if ids.contains(&id) {
                return Err(Error::Internal);
            }
            ids.push(id);
        }
        Ok(Self {
            agents,
            git_hosting,
            issue_trackers,
            transcript_formats,
        })
    }

    pub fn agents(&self) -> &AgentRegistry {
        &self.agents
    }

    pub fn git_hosting(&self) -> &GitHostingRegistry {
        &self.git_hosting
    }

    pub fn issue_trackers(&self) -> &IssueTrackerRegistry {
        &self.issue_trackers
    }

    /// The format of `agent`'s own transcript files, whether or not the agent is set up here.
    pub fn transcript_format(&self, agent: HostProvider) -> &'static dyn TranscriptFormat {
        (self.transcript_formats)(agent)
    }
}

/// A provider's error sentences: one function that writes the sentence for each kind of
/// problem, with the wait when the provider named one. A kind the provider never raises gives
/// core's "ReviewQ could not complete this request."
#[derive(Clone, Copy, Debug)]
pub struct ProviderTexts {
    /// The provider's stored name, such as `gitlab`.
    pub provider: &'static str,
    pub sentence: fn(ProblemKind, Option<Duration>) -> Cow<'static, str>,
}

impl ProviderTexts {
    /// The problem of `kind` in this provider's words. Only a [`ProblemKind::RateLimited`]
    /// problem keeps `retry_after`.
    pub fn problem(&self, kind: ProblemKind, retry_after: Option<Duration>) -> ProviderProblem {
        ProviderProblem {
            provider: self.provider,
            kind,
            message: (self.sentence)(kind, retry_after),
            retry_after: retry_after.filter(|_| kind == ProblemKind::RateLimited),
        }
    }
}

/// `Conflict` when a pinned account exists and the service now answers as someone else.
pub fn check_account(account: Option<&VerifiedAccount>, observed: &str) -> Result<(), Error> {
    if account.is_some_and(|account| account.identity.id != observed) {
        return Err(Error::Conflict);
    }
    Ok(())
}

/// A saved service address: `https://` and a host with nothing after it, or, in validation
/// mode (`fixture`), `http` or `https` on a loopback address.
pub fn origin(value: &str, fixture: bool) -> Result<Url, Error> {
    if value.len() > 512 || value.chars().any(char::is_control) {
        return Err(Error::InvalidRequest);
    }
    let url = Url::parse(value).map_err(|_| Error::InvalidRequest)?;
    let scheme = if fixture {
        http::is_loopback(&url) && matches!(url.scheme(), "http" | "https")
    } else {
        url.scheme() == "https"
    };
    if !scheme
        || url.host().is_none()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::InvalidRequest);
    }
    Ok(url)
}

/// A label a service sent, kept when it is not blank, at most `max` bytes and free of
/// control characters; `Unavailable` otherwise.
pub fn safe_label(value: &str, max: usize) -> Result<String, Error> {
    if value.trim().is_empty() || value.len() > max || value.chars().any(char::is_control) {
        return Err(Error::Unavailable);
    }
    Ok(value.to_owned())
}
