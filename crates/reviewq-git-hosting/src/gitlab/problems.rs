//! GitLab's error sentences.

use std::borrow::Cow;
use std::time::Duration;

use reviewq_core::Error;
use reviewq_core::error::{ProblemKind, in_words};
use reviewq_core::providers::ProviderTexts;
use reviewq_protocol::ids::ProviderId;

/// GitLab's error sentences, under its provider ID.
pub(crate) static TEXTS: ProviderTexts = ProviderTexts {
    provider: ProviderId::from_static("gitlab"),
    sentence,
};

fn sentence(kind: ProblemKind, wait: Option<Duration>) -> Cow<'static, str> {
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
