//! Trusted application actors, and the GitLab and Jira error sentences.

use std::borrow::Cow;
use std::time::Duration;

use crate::Error;
use crate::error::{ProblemKind, in_words};
use crate::hosts::identity::NativeIdentity;
use crate::providers::ProviderTexts;

/// GitLab's error sentences.
pub const GITLAB: ProviderTexts = ProviderTexts {
    provider: "gitlab",
    sentence: gitlab_sentence,
};

/// Jira's error sentences.
pub const JIRA: ProviderTexts = ProviderTexts {
    provider: "jira",
    sentence: jira_sentence,
};

/// Stable authority for idempotency and scope checks. This contains no credentials.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ActorScope {
    /// The single installation operator across browser and CLI requests.
    LocalOperator,
    /// An agent host's tools, admitted by the installation's one agent key. It reaches the
    /// reviews of every configured project, never a retained review of one that is not.
    Agent,
    /// One exact provider, profile and native session proved by the host adapter.
    NativeSession(NativeIdentity),
}

/// A principal established by an entry adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Actor {
    scope: ActorScope,
}

impl Actor {
    pub fn local_operator() -> Self {
        Self {
            scope: ActorScope::LocalOperator,
        }
    }

    pub fn agent() -> Self {
        Self {
            scope: ActorScope::Agent,
        }
    }

    pub fn native_session(identity: NativeIdentity) -> Self {
        Self {
            scope: ActorScope::NativeSession(identity),
        }
    }

    pub fn scope(&self) -> &ActorScope {
        &self.scope
    }
}

/// The error sentences of the provider stored as `provider`, such as `gitlab`.
pub fn provider_texts(provider: &str) -> Option<&'static ProviderTexts> {
    [&GITLAB, &JIRA]
        .into_iter()
        .find(|texts| texts.provider == provider)
}

fn gitlab_sentence(kind: ProblemKind, wait: Option<Duration>) -> Cow<'static, str> {
    match kind {
        ProblemKind::InvalidAddress => {
            "Save the GitLab address as https:// and the host, with nothing after the host, such as https://gitlab.com.".into()
        }
        ProblemKind::WrongAddress => {
            "The saved GitLab address answered with a web page or a redirect, not GitLab's data. Check the address in Settings, then the VPN or proxy this machine uses.".into()
        }
        ProblemKind::BotCheck => {
            "A bot check in front of GitLab stopped this request. Try again later; if it keeps happening, check the VPN or proxy this machine uses.".into()
        }
        ProblemKind::Refused => {
            "GitLab refused access with the saved token during the last refresh. Check the GitLab token and its access in Settings.".into()
        }
        ProblemKind::RefusedPage => {
            "GitLab, or something in front of GitLab, refused this request with a web page. Check the GitLab token in Settings, then the VPN, proxy or allow-list this machine uses.".into()
        }
        ProblemKind::RateLimited => match wait {
            Some(wait) => format!(
                "GitLab asked ReviewQ to wait before its next request. Try again {}; ReviewQ's background refresh waits on its own.",
                in_words(wait)
            )
            .into(),
            None => "GitLab asked ReviewQ to wait before its next request. ReviewQ's background refresh tries again when the wait is over.".into(),
        },
        ProblemKind::Rejected => {
            "GitLab refused the request ReviewQ sent, and asking again gets the same answer. Check the GitLab address in Settings and that ReviewQ is up to date.".into()
        }
        ProblemKind::NotConnected => {
            "GitLab is not connected. Save a GitLab token in Settings.".into()
        }
        ProblemKind::Unfinished => {
            "ReviewQ has not finished reading GitLab for this request. What it read is saved, so repeat the same request to go on.".into()
        }
        ProblemKind::TooSlow => {
            "ReviewQ could not read every configured GitLab project in time, so the same request may take as long again. If it does, name the merge request by its URL or its project path and number instead.".into()
        }
        ProblemKind::CatchingUp => {
            "Still catching up on project history from GitLab. What was read is saved, and the next refresh goes on from there.".into()
        }
        ProblemKind::GatewayPage | ProblemKind::Unusable | ProblemKind::TicketUnverified => {
            Error::Unavailable.to_string().into()
        }
    }
}

fn jira_sentence(kind: ProblemKind, wait: Option<Duration>) -> Cow<'static, str> {
    match kind {
        ProblemKind::InvalidAddress => {
            "Save the Jira site as https:// and the host, with nothing after the host, such as https://team.atlassian.net.".into()
        }
        ProblemKind::WrongAddress => {
            "The saved Jira site answered with a web page or a redirect, not Jira's data. Check the site in Settings (a Jira Cloud site, such as https://team.atlassian.net), then the VPN or proxy this machine uses.".into()
        }
        ProblemKind::GatewayPage => {
            "Atlassian's API gateway answered with a web page or a redirect, not Jira's data. Try again later; if it keeps happening, check the VPN or proxy this machine uses.".into()
        }
        ProblemKind::BotCheck => {
            "A bot check in front of Jira stopped this request. Try again later; if it keeps happening, check the VPN or proxy this machine uses.".into()
        }
        ProblemKind::Refused => {
            "Jira refused access with the saved token during the last refresh. Check the Jira token and its access in Settings.".into()
        }
        ProblemKind::RefusedPage => {
            "Jira, or something in front of Jira, refused this request with a web page. Check the Jira token in Settings, then the VPN, proxy or allow-list this machine uses.".into()
        }
        ProblemKind::RateLimited => match wait {
            Some(wait) => format!(
                "Jira asked ReviewQ to wait before its next request. Try again {}; ReviewQ's background refresh waits on its own.",
                in_words(wait)
            )
            .into(),
            None => "Jira asked ReviewQ to wait before its next request. ReviewQ's background refresh tries again when the wait is over.".into(),
        },
        ProblemKind::Rejected => {
            "Jira refused the request ReviewQ sent, and asking again gets the same answer. Check the Jira address in Settings and that ReviewQ is up to date.".into()
        }
        ProblemKind::TicketUnverified => {
            "Could not verify a Jira key in this merge request. Check the Jira connection and issue access.".into()
        }
        ProblemKind::Unusable
        | ProblemKind::NotConnected
        | ProblemKind::Unfinished
        | ProblemKind::TooSlow
        | ProblemKind::CatchingUp => Error::Unavailable.to_string().into(),
    }
}
