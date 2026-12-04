//! The outbound HTTP client handed to the Git hosting and issue tracker providers: shared
//! permits, retries within a deadline, and per-origin pauses.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::{Client, StatusCode, Url, header};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until, timeout_at};

pub use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName, HeaderValue};
pub use stream::ResponseReader;

use crate::Error;
use crate::error::ProblemKind;
use crate::providers::ProviderTexts;
use crate::settings::ConnectionLease;

mod limits;
mod stream;

#[cfg(test)]
mod tests;

const DEADLINE: Duration = Duration::from_secs(30);
const MAX_RETRIES: u8 = 2;
const MAX_ORIGINS: usize = 64;
const BODY_LIMIT: usize = 32 * 1024 * 1024;
/// The name ReviewQ gives every outside service, so the service can tell its requests apart.
const USER_AGENT: &str = concat!("ReviewQ/", env!("CARGO_PKG_VERSION"));

/// One GET to a provider's service.
pub struct Request<'a> {
    /// The provider's sentences for the problems the answer can show.
    pub texts: &'static ProviderTexts,
    pub url: Url,
    pub headers: header::HeaderMap,
    /// Checked before each try and after a bounded body is read.
    pub lease: Option<&'a ConnectionLease>,
    /// The host of an API gateway the provider reads through. A page or redirect from it is
    /// `GatewayPage`, not `WrongAddress`, because the saved address did not send it.
    pub gateway: Option<&'static str>,
}

/// Common concurrency, cooldown and connection pooling for provider reads and settings probes.
pub struct HttpClient {
    client: Client,
    loopback: Client,
    permits: Arc<Semaphore>,
    cooldowns: Mutex<HashMap<String, Cooldown>>,
}

impl HttpClient {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            client: client(false)?,
            loopback: client(true)?,
            permits: Arc::new(Semaphore::new(4)),
            cooldowns: Mutex::new(HashMap::new()),
        })
    }

    /// Sends `request` and reads its whole body, at most `max` bytes.
    pub async fn bounded(
        &self,
        request: Request<'_>,
        max: usize,
    ) -> Result<(header::HeaderMap, Vec<u8>), Error> {
        let lease = request.lease;
        let mut response = self.get(request).await?;
        let max = max.min(BODY_LIMIT);
        if response
            .inner
            .content_length()
            .is_some_and(|length| length > max as u64)
        {
            return Err(Error::PayloadTooLarge);
        }
        let metadata = response.headers().clone();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > max - bytes.len() {
                return Err(Error::PayloadTooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        if let Some(lease) = lease {
            lease.check().await?;
        }
        Ok((metadata, bytes))
    }

    /// Sends one GET to the provider the request's texts name, retrying a transient failure
    /// within the call's deadline.
    /// That deadline runs from when the call holds its first permit: permits are taken in
    /// arrival order with no deadline of their own, and every holder ends by its own deadline,
    /// so a call is never refused for waiting behind others.
    ///
    /// Before each try it waits out the origin's pause, or fails at once when the pause
    /// outlasts the deadline: `ProblemKind::RateLimited` when the service asked for it. A 429 waits
    /// for `Retry-After`, else the rate-limit reset, else a jittered backoff; a 408 or 5xx
    /// waits for `Retry-After`, else the backoff. A 200 that spends the window's last request
    /// pauses the origin until the reset. Any 401 and a JSON 403 fail as `Forbidden`; other
    /// answers that are not the API's fail as `not_api` names them, with a web page from
    /// the gateway the request names, which the saved address did not send, as
    /// `ProblemKind::GatewayPage`.
    pub async fn get(&self, request: Request<'_>) -> Result<Response, Error> {
        let Request {
            texts,
            url,
            headers,
            lease,
            gateway,
        } = request;
        let origin = url.origin().ascii_serialization();
        let gateway = gateway.is_some_and(|host| url.host_str() == Some(host));
        let client = if is_loopback(&url) {
            &self.loopback
        } else {
            &self.client
        };
        let mut deadline = None;
        for retry in 0..=MAX_RETRIES {
            let permit = self.permit(texts, &origin, deadline).await?;
            let deadline = *deadline.get_or_insert_with(|| Instant::now() + DEADLINE);
            if let Some(lease) = lease {
                timeout_at(deadline, lease.check())
                    .await
                    .map_err(|_| Error::Busy)??;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::Unavailable);
            }
            match client
                .get(url.clone())
                .headers(headers.clone())
                .timeout(remaining)
                .send()
                .await
            {
                Ok(response) => {
                    let status = response.status();
                    if let Some(kind) = not_api(status, response.headers()) {
                        let kind = match kind {
                            ProblemKind::WrongAddress if gateway => ProblemKind::GatewayPage,
                            kind => kind,
                        };
                        return Err(Error::Provider(texts.problem(kind, None)));
                    }
                    match status {
                        StatusCode::OK => {
                            if let Some(wait) = limits::spent(response.headers()) {
                                // A full cooldown table loses only this early pause.
                                let _ = self.cooldown(&origin, wait, true);
                            }
                            return Ok(Response {
                                inner: response,
                                _permit: permit,
                                seen: 0,
                            });
                        }
                        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                            return Err(Error::Forbidden);
                        }
                        StatusCode::NOT_FOUND => return Err(Error::NotFound),
                        _ => {}
                    }
                    let limited = status == StatusCode::TOO_MANY_REQUESTS;
                    let transient = limited
                        || status == StatusCode::REQUEST_TIMEOUT
                        || status.is_server_error();
                    if transient {
                        let asked = limits::retry_after(response.headers()).or_else(|| {
                            limited.then(|| limits::reset(response.headers())).flatten()
                        });
                        self.cooldown(
                            &origin,
                            asked.unwrap_or_else(|| backoff(retry, limited)),
                            asked.is_some() || limited,
                        )?;
                    }
                    drop(response);
                    drop(permit);
                    // Any other status, such as 400, 409 or 422, refuses the request itself:
                    // the same request gets the same answer.
                    if !transient {
                        return Err(Error::Provider(texts.problem(ProblemKind::Rejected, None)));
                    }
                    if retry == MAX_RETRIES {
                        return Err(if limited {
                            self.wait(texts, &origin)
                        } else {
                            Error::Unavailable
                        });
                    }
                }
                Err(_) => {
                    drop(permit);
                    if retry == MAX_RETRIES {
                        return Err(Error::Unavailable);
                    }
                    self.cooldown(&origin, backoff(retry, false), false)?;
                }
            }
        }
        Err(Error::Unavailable)
    }

    /// How long the service at `origin` still asks ReviewQ to wait, or zero.
    pub fn paused_for(&self, origin: &Url) -> Duration {
        self.asked_pause(&origin.origin().ascii_serialization())
    }

    /// The failure for a call the provider `texts` names asked to wait, carrying the wait left
    /// at `origin`.
    fn wait(&self, texts: &ProviderTexts, origin: &str) -> Error {
        let left = self.asked_pause(origin);
        Error::Provider(texts.problem(ProblemKind::RateLimited, (!left.is_zero()).then_some(left)))
    }

    fn asked_pause(&self, origin: &str) -> Duration {
        self.cooldown_until(origin)
            .ok()
            .flatten()
            .filter(|cooldown| cooldown.asked)
            .map_or(Duration::ZERO, |cooldown| {
                cooldown.until.saturating_duration_since(Instant::now())
            })
    }

    async fn permit(
        &self,
        texts: &ProviderTexts,
        origin: &str,
        deadline: Option<Instant>,
    ) -> Result<OwnedSemaphorePermit, Error> {
        loop {
            if let Some(Cooldown { until, asked }) = self.cooldown_until(origin)?
                && until > Instant::now()
            {
                if until >= deadline.unwrap_or_else(|| Instant::now() + DEADLINE) {
                    return Err(if asked {
                        self.wait(texts, origin)
                    } else {
                        Error::Unavailable
                    });
                }
                sleep_until(until).await;
            }
            let waited = self.permits.clone().acquire_owned();
            // A retry's wait counts toward the deadline of the try that failed before it.
            let permit = match deadline {
                Some(deadline) => timeout_at(deadline, waited)
                    .await
                    .map_err(|_| Error::Unavailable)?,
                None => waited.await,
            }
            .map_err(|_| Error::Unavailable)?;
            if self
                .cooldown_until(origin)?
                .is_none_or(|cooldown| cooldown.until <= Instant::now())
            {
                return Ok(permit);
            }
        }
    }

    fn cooldown_until(&self, origin: &str) -> Result<Option<Cooldown>, Error> {
        Ok(self
            .cooldowns
            .lock()
            .map_err(|_| Error::Internal)?
            .get(origin)
            .copied())
    }

    /// Pauses `origin` for `pause`, keeping a longer pause already set.
    fn cooldown(&self, origin: &str, pause: Duration, asked: bool) -> Result<(), Error> {
        let now = Instant::now();
        let next = Cooldown {
            until: now.checked_add(pause).ok_or(Error::Busy)?,
            asked,
        };
        let mut entries = self.cooldowns.lock().map_err(|_| Error::Internal)?;
        entries.retain(|_, prior| prior.until > now);
        if entries.len() >= MAX_ORIGINS && !entries.contains_key(origin) {
            return Err(Error::Busy);
        }
        let prior = entries.entry(origin.into()).or_insert(next);
        if next.until > prior.until {
            *prior = next;
        }
        Ok(())
    }
}

/// When an origin may next be called, and whether the service itself asked for the wait.
#[derive(Clone, Copy)]
struct Cooldown {
    until: Instant,
    asked: bool,
}

/// A provider's answer, holding one of the shared permits until it is dropped.
pub struct Response {
    inner: reqwest::Response,
    _permit: OwnedSemaphorePermit,
    seen: usize,
}

impl Response {
    pub fn headers(&self) -> &header::HeaderMap {
        self.inner.headers()
    }

    pub fn check_body_length(&self) -> Result<(), Error> {
        if self
            .content_length()
            .is_some_and(|size| size > BODY_LIMIT as u64)
        {
            return Err(Error::PayloadTooLarge);
        }
        Ok(())
    }

    /// The next part of a body read whole, which may hold at most 32 MiB in all.
    pub async fn chunk(
        &mut self,
    ) -> Result<Option<impl AsRef<[u8]> + std::ops::Deref<Target = [u8]>>, Error> {
        let chunk = self.next_chunk().await?;
        if let Some(chunk) = &chunk {
            if chunk.len() > BODY_LIMIT - self.seen {
                return Err(Error::PayloadTooLarge);
            }
            self.seen += chunk.len();
        }
        Ok(chunk)
    }

    /// The next part of the body, with no cap; a body cut off or past the deadline is
    /// `Unavailable`.
    async fn next_chunk(&mut self) -> Result<Option<bytes::Bytes>, Error> {
        self.inner.chunk().await.map_err(|_| Error::Unavailable)
    }

    fn content_length(&self) -> Option<u64> {
        self.inner.content_length()
    }
}

/// Whether `url` names a loopback address, which is reached without a proxy.
pub(crate) fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

fn client(loopback: bool) -> Result<Client, Error> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(DEADLINE)
        .user_agent(USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if loopback {
        builder = builder.no_proxy();
    }
    builder.build().map_err(|_| Error::Internal)
}

/// What answered when it was not the API, or `None` for an API answer.
///
/// A 401 is refused access whatever it carries: some services answer it with a web page.
/// Cloudflare marks every challenge and block with `cf-mitigated`. A 403 web page refused
/// the request, from the service or from something in front of it. A redirect, which
/// ReviewQ never follows, or a web page on a success or another 4xx answered where the API
/// answers JSON, its errors too. An HTML 408, 429 or 5xx stays a transient fault.
/// [Cloudflare](https://developers.cloudflare.com/cloudflare-challenges/challenge-types/challenge-pages/detect-response/)
fn not_api(status: StatusCode, headers: &header::HeaderMap) -> Option<ProblemKind> {
    if status == StatusCode::UNAUTHORIZED {
        return None;
    }
    if headers.contains_key("cf-mitigated") {
        return Some(ProblemKind::BotCheck);
    }
    let html = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.as_bytes().get(..9))
        .is_some_and(|start| start.eq_ignore_ascii_case(b"text/html"));
    if html && status == StatusCode::FORBIDDEN {
        return Some(ProblemKind::RefusedPage);
    }
    let page = status.is_success()
        || (status.is_client_error()
            && !matches!(
                status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            ));
    (status.is_redirection() || (html && page)).then_some(ProblemKind::WrongAddress)
}

/// The wait before retry number `retry + 1` when the service named none. A rate-limit answer
/// waits 2 seconds, doubled for each retry, times a factor from 0.7 to 1.3. A connection
/// error, 408 or 5xx is a blip, retried quickly: 100 ms doubled for each retry, plus up to
/// 102 ms of jitter.
fn backoff(retry: u8, limited: bool) -> Duration {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.subsec_nanos());
    Duration::from_millis(if limited {
        (2_000 << retry) * (700 + u64::from(nanos % 601)) / 1_000
    } else {
        (100 << retry) + u64::from(nanos % 103)
    })
}
