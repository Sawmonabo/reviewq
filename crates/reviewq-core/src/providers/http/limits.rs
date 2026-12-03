//! Reads the retry and rate-limit headers a provider's service sends, for every caller.
//!
//! `RateLimit-Remaining` or `X-RateLimit-Remaining` counts the requests left in the window.
//! `RateLimit-Reset` or `X-RateLimit-Reset` names when the window resets: Unix seconds, a
//! count of seconds or an ISO 8601 time. `Retry-After` names a wait in seconds or as an HTTP
//! date. The quota header `RateLimit` names, per quota, the requests left and the seconds to
//! reset: `"global-app-quota";r=0;t=50`. The `Beta-RateLimit` form is not read: it is sent for
//! information only and nothing is enforced by it, so pausing on it would stop reads the
//! service still serves.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::header::{self, HeaderMap};

/// The longest wait ReviewQ takes on `Retry-After`: a day, the longest a service's daily
/// limit asks for.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// The longest wait ReviewQ takes on a reset time: rate-limit windows are a minute or an
/// hour, so a later reset is a skewed clock or a nonsense value.
const MAX_RESET: Duration = Duration::from_secs(60 * 60);
/// An integer reset at or past this many seconds is a Unix time; a smaller one is a count of
/// seconds, as earlier IETF `RateLimit` drafts defined it.
const UNIX_TIME_FLOOR: u64 = 1_000_000_000;
const REMAINING: [&str; 2] = ["ratelimit-remaining", "x-ratelimit-remaining"];
const RESET: [&str; 2] = ["ratelimit-reset", "x-ratelimit-reset"];
/// The enforced quota field.
const QUOTA: &str = "ratelimit";

/// The wait `Retry-After` asks for, in seconds or as an HTTP date. `None` when it is absent,
/// zero, already past or unreadable.
pub(super) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let text = headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = match text.parse::<u64>() {
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => until(httpdate::parse_http_date(text).ok()?, headers)?,
    };
    (!wait.is_zero()).then(|| wait.min(MAX_RETRY_AFTER))
}

/// The wait until the service's rate-limit window resets, else until a used-up quota resets.
/// Read only for a rate-limit answer: some services send their reset on every answer,
/// whatever the status.
pub(super) fn reset(headers: &HeaderMap) -> Option<Duration> {
    window_reset(headers).or_else(|| quota_spent(headers))
}

/// The wait a successful answer asks for when it spent the window's or a quota's last
/// request: until that reset. `None` while requests remain or when it names no reset.
pub(super) fn spent(headers: &HeaderMap) -> Option<Duration> {
    let window = REMAINING
        .iter()
        .find_map(|name| headers.get(*name))
        .and_then(|value| value.to_str().ok()?.trim().parse::<u64>().ok())
        .filter(|remaining| *remaining == 0)
        .and_then(|_| window_reset(headers));
    window.or_else(|| quota_spent(headers))
}

fn window_reset(headers: &HeaderMap) -> Option<Duration> {
    let text = RESET
        .iter()
        .find_map(|name| headers.get(*name))?
        .to_str()
        .ok()?
        .trim();
    let wait = match text.parse::<u64>() {
        Ok(time) if time >= UNIX_TIME_FLOOR => {
            until(UNIX_EPOCH.checked_add(Duration::from_secs(time))?, headers)?
        }
        Ok(seconds) => Duration::from_secs(seconds),
        Err(_) => {
            let seconds = text.parse::<jiff::Timestamp>().ok()?.as_second();
            let time = UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))?;
            until(time, headers)?
        }
    };
    (!wait.is_zero()).then(|| wait.min(MAX_RESET))
}

/// The longest wait a used-up quota names: entries are `"name";r=<left>;t=<seconds>`, comma
/// separated, on one or more lines, in any order. An entry without `r` is well within its
/// quota, so only `r=0` with a `t` counts.
fn quota_spent(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get_all(QUOTA)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|text| text.split(','))
        .filter_map(|entry| {
            let (mut left, mut reset) = (None, None);
            for parameter in entry.split(';').skip(1) {
                let (key, value) = parameter.split_once('=')?;
                let value = value.trim().parse::<u64>().ok();
                match key.trim() {
                    "r" => left = value,
                    "t" => reset = value,
                    _ => {}
                }
            }
            (left? == 0).then_some(Duration::from_secs(reset?))
        })
        .filter(|wait| !wait.is_zero())
        .max()
        .map(|wait| wait.min(MAX_RESET))
}

/// The time from the answer's own clock to `time`, so a skewed local clock does not stretch
/// or cut the wait: the answer's `Date`, else this machine's clock. `None` when already past.
fn until(time: SystemTime, headers: &HeaderMap) -> Option<Duration> {
    let now = headers
        .get(header::DATE)
        .and_then(|value| httpdate::parse_http_date(value.to_str().ok()?).ok())
        .unwrap_or_else(SystemTime::now);
    time.duration_since(now).ok()
}
