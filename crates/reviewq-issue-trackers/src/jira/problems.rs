//! Jira's error sentences.

use std::borrow::Cow;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::error::{ProblemKind, in_words};
use reviewq_core::providers::ProviderTexts;
use reviewq_protocol::ids::ProviderId;

/// Jira's error sentences, under its provider ID.
pub(crate) static TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("jira"),
    sentence,
};

fn sentence(kind: ProblemKind, wait: Option<Duration>) -> Cow<'static, str> {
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
