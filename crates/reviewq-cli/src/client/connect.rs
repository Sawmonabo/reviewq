//! The one way ReviewQ's own clients reach the service: its hooks, the agent's bridge and the
//! CLI send every request through `send`.

use std::io::ErrorKind;
use std::net::IpAddr;
use std::time::Duration;

use reqwest::{Client, Request, Response};
use reviewq_daemon::endpoint::ControlEndpoint;

use super::Failure;

/// How many more rounds a request makes after every address refused its connection.
const REFUSED_RETRIES: u32 = 3;
/// The pause before the first retry. Each later one doubles, and each is moved by up to half
/// its length either way, so clients refused together do not come back together. The pauses
/// add at most 75 + 150 + 300 = 525 ms to one request.
const REFUSED_PAUSE: Duration = Duration::from_millis(50);

/// Sends `request`, which names the service's bridge address, there and, when that refuses the
/// connection, to its browser address on the same port: IPv6 loopback first when the service
/// listens there, then IPv4. A connection refused at every address sent nothing, so the
/// request is tried again after a short pause, `REFUSED_RETRIES` times; a request that reached
/// the service, or failed any other way, is never sent again. Each try keeps the client's own
/// limits, so a caller's time limit bounds the whole.
pub(super) async fn send(
    client: &Client,
    endpoint: &ControlEndpoint,
    request: Request,
) -> Result<Response, Failure> {
    let mut addresses = vec![endpoint.bridge_address().ip(), endpoint.browser().ip()];
    addresses.dedup();
    let mut pause = REFUSED_PAUSE;
    let mut tries = 0;
    loop {
        for address in &addresses {
            let mut sent = request
                .try_clone()
                .ok_or("ReviewQ's request could not be repeated.")?;
            sent.url_mut()
                .set_ip_host(*address)
                .map_err(|()| "ReviewQ's address is not an IP address.")?;
            match client.execute(sent).await {
                Err(error) if refused(&error) => {}
                result => return Ok(result?),
            }
        }
        if tries == REFUSED_RETRIES {
            return Err(format!("ReviewQ refused the connection at {}.", shown(&addresses)).into());
        }
        tries += 1;
        tokio::time::sleep(jittered(pause)).await;
        pause *= 2;
    }
}

/// Whether `error` is a connection the listener refused, before anything was sent.
fn refused(error: &reqwest::Error) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(cause) = source {
        if cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == ErrorKind::ConnectionRefused)
        {
            return true;
        }
        source = cause.source();
    }
    false
}

/// `pause` moved by a random amount of up to half its length either way.
fn jittered(pause: Duration) -> Duration {
    let mut random = [0; 2];
    if getrandom::fill(&mut random).is_err() {
        return pause;
    }
    // From 0.5 to 1.5 times the pause, in 65,536 steps.
    let factor = 0.5 + f64::from(u16::from_le_bytes(random)) / f64::from(u16::MAX);
    pause.mul_f64(factor)
}

fn shown(addresses: &[IpAddr]) -> String {
    addresses
        .iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(" and ")
}
