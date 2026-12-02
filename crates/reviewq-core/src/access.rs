//! Trusted application actors and safe errors at the adapter boundary.

use std::fmt::{self, Display, Formatter};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use reviewq_protocol::labelled::UnknownValue;
use reviewq_utils::WaitError;

use crate::hosts::identity::NativeIdentity;

/// A future returned by an async adapter port.
pub type AppFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, AppError>> + Send + 'a>>;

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

/// A tool input field that breaks a rule, with the change the agent can make in its
/// open turn. The path is a JSON pointer into the tool input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldError {
    pub path: String,
    pub message: String,
}

impl FieldError {
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Safe application outcomes translated into protocol errors by transport.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppError {
    InvalidRequest,
    /// Tool input fields the agent corrects in its open turn. Nothing was written. Return
    /// every error found; the transport caps the list where it writes the reply.
    InvalidFields(Vec<FieldError>),
    TicketUnverified,
    Unauthorized,
    Forbidden,
    NotFound,
    /// A session's transcript is not found because the host's session folder holds more
    /// entries than ReviewQ searches. Repeating the call finds no more, so it is not retryable.
    SessionFolderTooLarge,
    Conflict,
    StaleRevision,
    IdempotencyConflict,
    CursorExpired,
    PreconditionFailed,
    /// A call the host's transcript records under another ReviewQ tool's name: the session
    /// still holds the tools of a plugin loaded before the current ones.
    OutdatedTool,
    PayloadTooLarge,
    RangeNotSatisfiable,
    Busy,
    Unavailable,
    /// Work that reads GitLab a part at a time ran out of its time or its pages before it was
    /// done. What it read is saved, so the same request goes on from there. On the wire it is
    /// `unavailable` and retryable, in its own sentence.
    Unfinished,
    /// A ticket lookup ran out of time before it saved history that the same request would go
    /// on from. On the wire it is `unavailable` and retryable, in its own sentence.
    LookupTooSlow,
    /// A problem with GitLab or Jira that the person can act on, in its own sentence.
    Source(SourceProblem),
    /// A part ReviewQ depends on answered in a way that asking again does not change: GitLab
    /// or Jira refused the request itself, Codex answered an error or a reply ReviewQ cannot
    /// read, or Claude Code or Git could not start or answered what ReviewQ cannot read. On
    /// the wire it is `unavailable` and not retryable.
    Unusable(Part),
    /// Settings hold no GitLab token, so nothing that reads GitLab can run until one is saved.
    NotConnected,
    /// Git did not answer in time in a project checkout ReviewQ checks, as while the machine
    /// is busy. On the wire it is `unavailable` and retryable.
    GitUnanswered,
    /// A launch waited in ReviewQ's line for a day without starting, and left it.
    NotStartedInTime,
    Internal,
}

/// The part an [`AppError::Unusable`] names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    Source(Service),
    Codex,
    Claude,
    Git,
}

/// The outside service a [`SourceProblem`] names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    GitLab,
    Jira,
}

impl Service {
    fn name(self) -> &'static str {
        match self {
            Self::GitLab => "GitLab",
            Self::Jira => "Jira",
        }
    }
}

/// Why GitLab or Jira gave no data, apart from a token refused by the API itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceProblem {
    /// Settings cannot save the address: it is not `https://` and a host alone.
    Address(Service),
    /// The saved address answered with a redirect, which ReviewQ never follows, or with a
    /// web page where the API answers JSON.
    WrongAddress(Service),
    /// Atlassian's API gateway, which a scoped Jira token reads through, answered with a
    /// redirect or a web page.
    GatewayPage,
    /// A bot check in front of the service answered instead of its API.
    BotCheck(Service),
    /// A 403 web page refused the request: the service, or something in front of it.
    RefusedPage(Service),
    /// The service's API refused access during a queue refresh: a 401, or a 403 in its JSON.
    /// The refresh names the service, as a plain `Forbidden` cannot.
    Refused(Service),
    /// The service asked ReviewQ to wait, for its rate limit or with `Retry-After`, longer
    /// than the call can: for this long, when the asking call knows it.
    Wait(Service, Option<Duration>),
}

impl SourceProblem {
    /// The wait left before the service takes requests again, when this is a known wait.
    pub fn retry_after(self) -> Option<Duration> {
        match self {
            Self::Wait(_, wait) => wait,
            _ => None,
        }
    }
}

impl Display for SourceProblem {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Address(Service::GitLab) => output.write_str(
                "Save the GitLab address as https:// and the host, with nothing after the host, such as https://gitlab.com.",
            ),
            Self::Address(Service::Jira) => output.write_str(
                "Save the Jira site as https:// and the host, with nothing after the host, such as https://team.atlassian.net.",
            ),
            Self::WrongAddress(Service::GitLab) => output.write_str(
                "The saved GitLab address answered with a web page or a redirect, not GitLab's data. Check the address in Settings, then the VPN or proxy this machine uses.",
            ),
            Self::WrongAddress(Service::Jira) => output.write_str(
                "The saved Jira site answered with a web page or a redirect, not Jira's data. Check the site in Settings (a Jira Cloud site, such as https://team.atlassian.net), then the VPN or proxy this machine uses.",
            ),
            Self::GatewayPage => output.write_str(
                "Atlassian's API gateway answered with a web page or a redirect, not Jira's data. Try again later; if it keeps happening, check the VPN or proxy this machine uses.",
            ),
            Self::Refused(service) => write!(
                output,
                "{0} refused access with the saved token during the last refresh. Check the {0} token and its access in Settings.",
                service.name()
            ),
            Self::BotCheck(service) => write!(
                output,
                "A bot check in front of {} stopped this request. Try again later; if it keeps happening, check the VPN or proxy this machine uses.",
                service.name()
            ),
            Self::RefusedPage(service) => write!(
                output,
                "{0}, or something in front of {0}, refused this request with a web page. Check the {0} token in Settings, then the VPN, proxy or allow-list this machine uses.",
                service.name()
            ),
            Self::Wait(service, Some(wait)) => write!(
                output,
                "{} asked ReviewQ to wait before its next request. Try again {}; ReviewQ's background refresh waits on its own.",
                service.name(),
                in_words(wait)
            ),
            Self::Wait(service, None) => write!(
                output,
                "{} asked ReviewQ to wait before its next request. ReviewQ's background refresh tries again when the wait is over.",
                service.name()
            ),
        }
    }
}

/// A wait in plain words: minutes rounded up under two hours, so the person does not try too
/// early, and the nearest hour beyond: "in about a minute", "in about 12 minutes", "in about
/// 3 hours".
fn in_words(wait: Duration) -> String {
    let minutes = wait.as_secs().div_ceil(60).max(1);
    match minutes {
        1 => "in about a minute".into(),
        60 => "in about an hour".into(),
        2..120 => format!("in about {minutes} minutes"),
        _ => format!("in about {} hours", (minutes + 30) / 60),
    }
}

impl AppError {
    /// GitLab or Jira refused access: a 401, a 403 from its API, or a 403 web page that may
    /// be the service refusing the token.
    pub fn refuses_access(&self) -> bool {
        matches!(
            self,
            Self::Unauthorized
                | Self::Forbidden
                | Self::Source(SourceProblem::RefusedPage(_) | SourceProblem::Refused(_))
        )
    }

    /// This error, with a refusal from `service`'s API named as that service's.
    pub fn refused_by(self, service: Service) -> Self {
        match self {
            Self::Unauthorized | Self::Forbidden => Self::Source(SourceProblem::Refused(service)),
            error => error,
        }
    }

    /// A source read that gave no data this time, for a caller that shows what it has
    /// without that part instead of failing: missing, refused, unreachable, or answered by a
    /// page that is not the API. A wait is not one, so the caller can honour it.
    pub fn source_unreadable(&self) -> bool {
        matches!(
            self,
            Self::Unavailable
                | Self::Unusable(Part::Source(_))
                | Self::NotFound
                | Self::Unauthorized
                | Self::Forbidden
                | Self::Source(
                    SourceProblem::WrongAddress(_)
                        | SourceProblem::GatewayPage
                        | SourceProblem::BotCheck(_)
                        | SourceProblem::RefusedPage(_)
                        | SourceProblem::Refused(_)
                )
        )
    }
}

impl Display for AppError {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidRequest => "invalid request",
            Self::InvalidFields(_) => "Invalid tool input.",
            Self::TicketUnverified => {
                "Could not verify a Jira key in this merge request. Check the Jira connection and issue access."
            }
            Self::Unauthorized => "authentication required",
            Self::Forbidden => "forbidden",
            Self::NotFound => "resource not found",
            Self::SessionFolderTooLarge => {
                "ReviewQ could not find this session's transcript: the host's session folder holds more entries than ReviewQ searches. Move older sessions out of that folder, then try again."
            }
            Self::Conflict => "resource conflict",
            Self::StaleRevision => "source revision changed",
            Self::IdempotencyConflict => "submission ID already used for different input",
            Self::CursorExpired => "cursor expired",
            Self::PreconditionFailed => "resource precondition failed",
            Self::OutdatedTool => "the session holds an earlier version of ReviewQ's tools",
            Self::PayloadTooLarge => "payload exceeds its limit",
            Self::RangeNotSatisfiable => "requested range is unavailable",
            Self::Busy => "service is busy",
            // `Unavailable` also stands for what lasts, such as no GitLab connection, no browser
            // to draw with, or a host that lacks the feature, so it promises nothing about later.
            Self::Unavailable => "ReviewQ could not complete this request.",
            Self::Unfinished => {
                "ReviewQ has not finished reading GitLab for this request. What it read is saved, so repeat the same request to go on."
            }
            Self::LookupTooSlow => {
                "ReviewQ could not read every configured GitLab project in time, so the same request may take as long again. If it does, name the merge request by its URL or its project path and number instead."
            }
            Self::Source(problem) => return problem.fmt(output),
            Self::Unusable(Part::Source(service)) => {
                return write!(
                    output,
                    "{0} refused the request ReviewQ sent, and asking again gets the same answer. Check the {0} address in Settings and that ReviewQ is up to date.",
                    service.name()
                );
            }
            Self::Unusable(Part::Codex) => {
                "Codex answered with an error or a reply ReviewQ cannot read. Check that Codex and ReviewQ are up to date."
            }
            Self::Unusable(Part::Claude) => {
                "Claude Code could not start, or answered what ReviewQ cannot read. Check that Claude Code is installed and up to date."
            }
            Self::Unusable(Part::Git) => "Git could not start. Check that Git is installed.",
            Self::NotConnected => "GitLab is not connected. Save a GitLab token in Settings.",
            Self::GitUnanswered => "Git did not answer in time in the project's checkout.",
            Self::NotStartedInTime => {
                "The launch did not start within a day of entering ReviewQ's line, so it left the line. Start it again."
            }
            Self::Internal => "internal service error",
        };
        output.write_str(message)
    }
}

impl std::error::Error for AppError {}

impl From<WaitError> for AppError {
    /// The answers the wait helpers gave before they returned their own error.
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::Deadline => Self::Busy,
            WaitError::Closed => Self::Unavailable,
            WaitError::Internal => Self::Internal,
        }
    }
}

impl From<rusqlite::Error> for AppError {
    /// A failed SQLite call: a busy or locked database is busy, anything else is internal.
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                Self::Busy
            }
            _ => Self::Internal,
        }
    }
}

impl From<reviewq_store::Error> for AppError {
    /// The store's failures in the answers the features give: a busy or locked database is
    /// busy, the search index's two refusals keep their kinds, and any other fault is internal.
    fn from(error: reviewq_store::Error) -> Self {
        match error {
            reviewq_store::Error::Busy => Self::Busy,
            reviewq_store::Error::Unavailable => Self::Unavailable,
            reviewq_store::Error::Full => Self::PayloadTooLarge,
            reviewq_store::Error::Stale => Self::CursorExpired,
            reviewq_store::Error::Sqlite(error) => error.into(),
            reviewq_store::Error::Path { .. }
            | reviewq_store::Error::OtherBuild(_)
            | reviewq_store::Error::Internal
            | reviewq_store::Error::Io(_) => Self::Internal,
        }
    }
}

impl From<UnknownValue> for AppError {
    /// A stored or requested text outside its value list.
    fn from(_: UnknownValue) -> Self {
        Self::InvalidRequest
    }
}
