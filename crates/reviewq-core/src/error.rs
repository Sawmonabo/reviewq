//! What went wrong, in the words a person or an agent reads, and how a reply answers it.

use std::borrow::Cow;
use std::fmt::{self, Display, Formatter};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use reviewq_protocol::ids::ProviderId;
use reviewq_protocol::labelled::UnknownValue;
use reviewq_protocol::reply::{ErrorBody, ErrorCode};
use reviewq_protocol::tools::field_errors::FieldError;
use reviewq_utils::WaitError;
use reviewq_utils::text::with_full_stop;

use crate::providers::ProviderTexts;

/// Store failures with the same reason less than this apart are one episode, logged once.
const EPISODE: Duration = Duration::from_secs(60);

/// The reason of the last store failure turned into `Internal`, and when it came.
static LAST_STORE_FAILURE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Core's error. Transport turns it into a reply: the status follows from [`Error::code`]
/// alone, and a provider's wait becomes the Retry-After header.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("Invalid request.")]
    InvalidRequest,
    /// Tool input fields the agent corrects in its open turn. Nothing was written. Return
    /// every error found; the transport caps the list where it writes the reply.
    #[error("Invalid tool input.")]
    InvalidFields(Vec<FieldError>),
    #[error("Authentication required.")]
    Unauthorized,
    #[error("Forbidden.")]
    Forbidden,
    #[error("Resource not found.")]
    NotFound,
    /// A session's transcript is not found because the host's session folder holds more
    /// entries than ReviewQ searches. Repeating the call finds no more, so it is not retryable.
    #[error(
        "ReviewQ could not find this session's transcript: the host's session folder holds more entries than ReviewQ searches. Move older sessions out of that folder, then try again."
    )]
    SessionFolderTooLarge,
    #[error("Resource conflict.")]
    Conflict,
    /// A target that names more than one review: the reply is `conflict` and lists their
    /// addresses as its `candidates`.
    #[error("Resource conflict.")]
    Ambiguous(Vec<String>),
    #[error("Source revision changed.")]
    StaleRevision,
    #[error("Submission ID already used for different input.")]
    IdempotencyConflict,
    #[error("Cursor expired.")]
    CursorExpired,
    #[error("Resource precondition failed.")]
    PreconditionFailed,
    /// A call the host's transcript records under another ReviewQ tool's name: the session
    /// still holds the tools of a plugin loaded before the current ones.
    #[error("The session holds an earlier version of ReviewQ's tools.")]
    OutdatedTool,
    #[error("Payload exceeds its limit.")]
    PayloadTooLarge,
    #[error("Requested range is unavailable.")]
    RangeNotSatisfiable,
    #[error("Service is busy.")]
    Busy,
    /// A tool call that got no running place, or passed its deadline. The reply is `busy`
    /// with the sentence as its message and its `toolText`, and the model reads the sentence
    /// alone as the tool's text.
    #[error("{0}")]
    Unanswered(&'static str),
    /// Also stands for what lasts, such as no Git host connection, no browser to draw with, or
    /// a host that lacks the feature, so it promises nothing about later.
    #[error("ReviewQ could not complete this request.")]
    Unavailable,
    /// Git could not start, so asking again gets the same answer. On the wire it is
    /// `unavailable` and not retryable.
    #[error("Git could not start. Check that Git is installed.")]
    GitUnusable,
    /// Git did not answer in time in a project checkout ReviewQ checks, as while the machine
    /// is busy. On the wire it is `unavailable` and retryable.
    #[error("Git did not answer in time in the project's checkout.")]
    GitUnanswered,
    /// A launch waited in ReviewQ's line for a day without starting, and left it.
    #[error(
        "The launch did not start within a day of entering ReviewQ's line, so it left the line. Start it again."
    )]
    NotStartedInTime,
    #[error("Internal service error.")]
    Internal,
    /// A problem with a provider, in the provider's own sentence.
    #[error("{0}")]
    Provider(ProviderProblem),
}

impl Error {
    /// The reply's code. Every code has one status, so the status follows from it alone.
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::InvalidRequest | Self::InvalidFields(_) => ErrorCode::InvalidRequest,
            Self::Unauthorized => ErrorCode::Unauthorized,
            Self::Forbidden => ErrorCode::Forbidden,
            Self::NotFound | Self::SessionFolderTooLarge => ErrorCode::NotFound,
            Self::Conflict | Self::Ambiguous(_) => ErrorCode::Conflict,
            Self::StaleRevision => ErrorCode::StaleRevision,
            Self::IdempotencyConflict => ErrorCode::IdempotencyConflict,
            Self::CursorExpired => ErrorCode::CursorExpired,
            Self::PreconditionFailed => ErrorCode::PreconditionFailed,
            Self::OutdatedTool => ErrorCode::OutdatedTool,
            Self::PayloadTooLarge => ErrorCode::PayloadTooLarge,
            Self::RangeNotSatisfiable => ErrorCode::RangeNotSatisfiable,
            Self::Busy | Self::Unanswered(_) => ErrorCode::Busy,
            Self::Unavailable | Self::GitUnusable | Self::GitUnanswered => ErrorCode::Unavailable,
            Self::NotStartedInTime => ErrorCode::Expired,
            Self::Internal => ErrorCode::Internal,
            Self::Provider(problem) => problem.kind.code(),
        }
    }

    /// Whether the same request can succeed later without the person changing anything:
    /// ReviewQ, the host or a provider was busy or unreachable for now. It is the reply's
    /// retry flag, and a launch that failed this way before anything reached the host waits
    /// in line and tries again. Any other failure is final, as for a part that answers the
    /// same way each time.
    pub fn retryable(&self) -> bool {
        match self {
            Self::Busy | Self::Unanswered(_) | Self::Unavailable | Self::GitUnanswered => true,
            Self::Provider(problem) => problem.kind.retryable(),
            _ => false,
        }
    }

    /// How long the provider asked ReviewQ to wait, when it named a wait.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Provider(problem) => problem.retry_after,
            _ => None,
        }
    }

    /// The provider problem's kind, if this is one.
    pub fn kind(&self) -> Option<ProblemKind> {
        match self {
            Self::Provider(problem) => Some(problem.kind),
            _ => None,
        }
    }

    /// A provider refused access: a 401, a 403 from its API, or a 403 web page that may be
    /// the provider refusing the token.
    pub fn refuses_access(&self) -> bool {
        matches!(self, Self::Unauthorized | Self::Forbidden)
            || matches!(
                self.kind(),
                Some(ProblemKind::Refused | ProblemKind::RefusedPage)
            )
    }

    /// This error, with a refusal from a provider's API named as that provider's.
    pub fn refused_by(self, texts: &'static ProviderTexts) -> Self {
        match self {
            Self::Unauthorized | Self::Forbidden => {
                Self::Provider(texts.problem(ProblemKind::Refused, None))
            }
            error => error,
        }
    }

    /// A provider read that gave no data this time, for a caller that shows what it has
    /// without that part instead of failing: missing, refused, unreachable, or answered by a
    /// page that is not the API. A wait is not one, so the caller can honour it.
    pub fn source_unreadable(&self) -> bool {
        matches!(
            self,
            Self::Unavailable | Self::NotFound | Self::Unauthorized | Self::Forbidden
        ) || matches!(
            self.kind(),
            Some(
                ProblemKind::Rejected
                    | ProblemKind::WrongAddress
                    | ProblemKind::GatewayPage
                    | ProblemKind::BotCheck
                    | ProblemKind::RefusedPage
                    | ProblemKind::Refused
            )
        )
    }
}

impl From<WaitError> for Error {
    /// The answers the wait helpers gave before they returned their own error.
    fn from(error: WaitError) -> Self {
        match error {
            WaitError::Deadline => Self::Busy,
            WaitError::Closed => Self::Unavailable,
            WaitError::Internal => Self::Internal,
        }
    }
}

impl From<rusqlite::Error> for Error {
    /// A failed SQLite call: a busy or locked database is busy, anything else is internal.
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
                Self::Busy
            }
            _ => internal(&error),
        }
    }
}

impl From<reviewq_store::Error> for Error {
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
            | reviewq_store::Error::Io(_) => internal(&error),
        }
    }
}

impl From<UnknownValue> for Error {
    /// A stored or requested text outside its value list.
    fn from(_: UnknownValue) -> Self {
        Self::InvalidRequest
    }
}

impl From<&Error> for ErrorBody {
    /// The reply's error object: its code, its text and its retry flag.
    fn from(error: &Error) -> Self {
        Self {
            code: error.code(),
            message: error.to_string(),
            retryable: error.retryable(),
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// A provider's problem. The provider writes the sentence, so core names no provider.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderProblem {
    /// The provider's stored name, its ID, so a stored failure can be shown in that
    /// provider's words later.
    pub provider: ProviderId,
    pub kind: ProblemKind,
    pub message: Cow<'static, str>,
    /// Only with [`ProblemKind::RateLimited`], when the provider named how long to wait.
    pub retry_after: Option<Duration>,
}

impl Display for ProviderProblem {
    fn fmt(&self, output: &mut Formatter<'_>) -> fmt::Result {
        output.write_str(&self.message)
    }
}

/// What kind of provider problem it is: it decides the reply and what callers do with it.
/// One kind per sentence a provider writes, so each sentence keeps its own kind.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProblemKind {
    /// Settings cannot save the address: it is not `https://` and a host alone.
    InvalidAddress,
    /// The saved address answered with a redirect, which ReviewQ never follows, or with a
    /// web page where the API answers JSON.
    WrongAddress,
    /// The API gateway a provider reads through answered with a redirect or a web page.
    GatewayPage,
    /// A bot check in front of the provider answered instead of its API.
    BotCheck,
    /// The provider's API refused access during a queue refresh: a 401, or a 403 in its
    /// JSON. The refresh names the provider, as a plain `Forbidden` cannot.
    Refused,
    /// A 403 web page refused the request: the provider, or something in front of it.
    RefusedPage,
    /// The provider asked ReviewQ to wait, for its rate limit or with `Retry-After`, longer
    /// than the call can.
    RateLimited,
    /// The provider refused the request itself, so asking again gets the same answer.
    Rejected,
    /// An agent host could not start, or answered with an error or a reply ReviewQ cannot
    /// read, so asking again gets the same answer.
    Unusable,
    /// Settings hold no token, so nothing that reads the provider can run until one is saved.
    NotConnected,
    /// Work that reads the provider a part at a time ran out of its time or its pages before
    /// it was done. What it read is saved, so the same request goes on from there.
    Unfinished,
    /// A lookup ran out of time before it saved history that the same request would go on
    /// from.
    TooSlow,
    /// A ticket key in a merge request could not be verified.
    TicketUnverified,
    /// A refresh read as many pages of a project's history as one refresh reads. What it
    /// read is saved, and the next refresh goes on from there.
    CatchingUp,
}

impl ProblemKind {
    fn code(self) -> ErrorCode {
        match self {
            Self::InvalidAddress => ErrorCode::InvalidRequest,
            Self::Refused | Self::RefusedPage => ErrorCode::Forbidden,
            Self::RateLimited => ErrorCode::Busy,
            Self::NotConnected => ErrorCode::NotConnected,
            Self::TicketUnverified => ErrorCode::TicketUnverified,
            Self::WrongAddress
            | Self::GatewayPage
            | Self::BotCheck
            | Self::Rejected
            | Self::Unusable
            | Self::Unfinished
            | Self::TooSlow
            | Self::CatchingUp => ErrorCode::Unavailable,
        }
    }

    fn retryable(self) -> bool {
        matches!(
            self,
            Self::GatewayPage
                | Self::BotCheck
                | Self::RateLimited
                | Self::Unfinished
                | Self::TooSlow
                | Self::CatchingUp
        )
    }
}

/// A wait in plain words: minutes rounded up under two hours, so the person does not try too
/// early, and the nearest hour beyond: "in about a minute", "in about 12 minutes", "in about
/// 3 hours".
pub fn in_words(wait: Duration) -> String {
    let minutes = wait.as_secs().div_ceil(60).max(1);
    match minutes {
        1 => "in about a minute".into(),
        60 => "in about an hour".into(),
        2..120 => format!("in about {minutes} minutes"),
        _ => format!("in about {} hours", (minutes + 30) / 60),
    }
}

/// `Internal` for a store failure, whose own reason goes to standard error, which the service's
/// log keeps: for the first failure, for a failure whose reason differs from the last one, and
/// for one more than `EPISODE` after the last one.
fn internal(reason: &dyn Display) -> Error {
    let reason = reason.to_string();
    let now = Instant::now();
    if let Ok(mut last) = LAST_STORE_FAILURE.lock() {
        let same_episode = last
            .as_ref()
            .is_some_and(|(previous, at)| *previous == reason && now.duration_since(*at) < EPISODE);
        if !same_episode {
            eprintln!("{}", with_full_stop(&reason));
        }
        *last = Some((reason, now));
    }
    Error::Internal
}
