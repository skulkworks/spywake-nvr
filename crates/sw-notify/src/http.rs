use std::error::Error as StdError;
use std::io;
use std::time::Duration;

use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response};

use crate::types::{ConfigError, Delivered, Reason, SendError};

/// Default TCP/TLS connect timeout.
pub(crate) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Default whole-request timeout.
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// Generic user-agent header sent on all requests.
pub(crate) const USER_AGENT: &str = "nvr-notify/1";
/// Maximum response body bytes read and discarded per request.
pub(crate) const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024;

/// Builds the shared HTTP client with timeouts, no proxy, no redirects, no retries, and the fixed User-Agent.
pub(crate) fn build_client(
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, ConfigError> {
    Client::builder()
        .no_proxy()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .user_agent(USER_AGENT)
        .build()
        .map_err(|_| ConfigError::HttpClient)
}

/// Outcome of a single HTTP exchange, including the count of response body bytes read.
pub(crate) struct HttpOutcome {
    pub(crate) result: Result<Delivered, SendError>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) response_bytes_read: usize,
}

/// Sends a prepared request, drains at most 64 KiB of response body, and maps the result.
pub(crate) async fn execute_request(request: RequestBuilder, is_https: bool) -> HttpOutcome {
    let response = match request.send().await {
        Ok(resp) => resp,
        Err(err) => {
            return HttpOutcome {
                result: Err(classify_reqwest_error(&err, is_https)),
                response_bytes_read: 0,
            };
        }
    };

    let status = response.status().as_u16();
    let retry_after = parse_retry_after(response.headers());
    let response_bytes_read = drain_response_body(response).await;

    let result = classify_status(status, retry_after);
    HttpOutcome {
        result,
        response_bytes_read,
    }
}

/// Reads and discards chunks from `response` until at least `MAX_RESPONSE_BODY_BYTES` (64 KiB)
/// have been read, then drops the response. Because chunks arrive at the transport's granularity,
/// the total bytes read are bounded by 64 KiB plus at most one transport chunk.
async fn drain_response_body(mut response: Response) -> usize {
    let mut read = 0usize;
    while read < MAX_RESPONSE_BODY_BYTES {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                read = read.saturating_add(chunk.len());
            }
            Ok(None) | Err(_) => break,
        }
    }
    drop(response);
    read
}

/// Maps an HTTP status code and optional parsed `Retry-After` to a delivery outcome.
fn classify_status(status: u16, retry_after: Option<u32>) -> Result<Delivered, SendError> {
    match status {
        200..=299 => Ok(Delivered { status }),
        300..=399 => Err(SendError::Permanent {
            reason: Reason::Redirect,
        }),
        408 | 429 | 500..=599 => Err(SendError::Retryable {
            reason: Reason::Status(status),
            retry_after,
        }),
        400..=499 => Err(SendError::Permanent {
            reason: Reason::Status(status),
        }),
        _ => Err(SendError::Permanent {
            reason: Reason::Protocol,
        }),
    }
}

/// Parses a `Retry-After` header: whole seconds, or an HTTP-date as the seconds from now until it (0 when it has
/// passed). Malformed values return `None`.
pub(crate) fn parse_retry_after(headers: &HeaderMap) -> Option<u32> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?;
    retry_after_at(raw, std::time::SystemTime::now())
}

/// The wait a `Retry-After` value asks for at `now`, in whole seconds.
pub(crate) fn retry_after_at(raw: &str, now: std::time::SystemTime) -> Option<u32> {
    let raw = raw.trim();
    if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        // All digits: only overflow can fail, and a wait too long to count is the longest wait.
        return Some(raw.parse::<u32>().unwrap_or(u32::MAX));
    }
    let at = http_date(raw)?;
    let now = i64::try_from(now.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs()).ok()?;
    Some(u32::try_from(at.saturating_sub(now).max(0)).unwrap_or(u32::MAX))
}

/// Seconds since the epoch of an HTTP-date in any of its three forms (RFC 9110 section 5.6.7): IMF-fixdate
/// (`Sun, 06 Nov 1994 08:49:37 GMT`), RFC 850 (`Sunday, 06-Nov-94 08:49:37 GMT`) and asctime
/// (`Sun Nov  6 08:49:37 1994`).
fn http_date(raw: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = |m: &str| MONTHS.iter().position(|n| *n == m).map(|i| i as u32 + 1);
    let number = |s: &str, digits: usize| -> Option<i64> {
        (s.len() == digits && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    let (day, month, year, time) = if let Some((weekday, rest)) = raw.split_once(", ") {
        if !weekday.bytes().all(|b| b.is_ascii_alphabetic()) {
            return None;
        }
        match rest.split(' ').collect::<Vec<_>>().as_slice() {
            [d, m, y, t, "GMT"] => (number(d, 2)?, month(m)?, number(y, 4)?, *t),
            [dmy, t, "GMT"] => {
                let mut it = dmy.split('-');
                let (d, m, y) = (it.next()?, it.next()?, it.next()?);
                if it.next().is_some() {
                    return None;
                }
                // A two-digit year is read as the nearest one: 70 to 99 in the 1900s, the rest in the 2000s.
                let y = number(y, 2)?;
                (
                    number(d, 2)?,
                    month(m)?,
                    if y >= 70 { 1900 + y } else { 2000 + y },
                    *t,
                )
            }
            _ => return None,
        }
    } else {
        match raw.split_whitespace().collect::<Vec<_>>().as_slice() {
            [weekday, m, d, t, y] if weekday.bytes().all(|b| b.is_ascii_alphabetic()) => {
                let d = if d.len() == 1 {
                    number(d, 1)?
                } else {
                    number(d, 2)?
                };
                (d, month(m)?, number(y, 4)?, *t)
            }
            _ => return None,
        }
    };
    let mut hms = time.split(':');
    let (h, m, s) = (
        number(hms.next()?, 2)?,
        number(hms.next()?, 2)?,
        number(hms.next()?, 2)?,
    );
    if hms.next().is_some() || !(1..=31).contains(&day) || h > 23 || m > 59 || s > 60 {
        return None;
    }
    // Days from 1970-01-01 to the date (the proleptic Gregorian calendar).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((month + 9) % 12);
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3_600 + m * 60 + s)
}

/// Classifies a transport-level `reqwest::Error` by walking its `source()` chain and downcasting
/// to concrete error types (`io::Error` and `hyper::Error`), never matching on error text and
/// never retaining any error message or URL.
///
/// A send failure that is not a timeout, not a connect failure, not a redirect, and whose source
/// chain contains none of the recognized error types falls through to
/// `Permanent { reason: Reason::Protocol }`: only the causes known to pass (a refused or broken
/// connection, a timeout) are worth trying again.
pub(crate) fn classify_reqwest_error(err: &reqwest::Error, is_https: bool) -> SendError {
    if err.is_timeout() {
        return SendError::Retryable {
            reason: Reason::Timeout,
            retry_after: None,
        };
    }

    if err.is_connect() {
        if is_https && has_io_error_kind(err, |k| k == io::ErrorKind::InvalidData) {
            return SendError::Permanent {
                reason: Reason::Tls,
            };
        }
        return SendError::Retryable {
            reason: Reason::Connect,
            retry_after: None,
        };
    }

    if err.is_redirect() {
        return SendError::Permanent {
            reason: Reason::Redirect,
        };
    }

    let mut current = err.source();
    while let Some(source) = current {
        if let Some(hyper_err) = source.downcast_ref::<hyper::Error>() {
            if hyper_err.is_parse() {
                return SendError::Permanent {
                    reason: Reason::Protocol,
                };
            }
            if hyper_err.is_incomplete_message() || hyper_err.is_closed() || hyper_err.is_canceled()
            {
                return SendError::Retryable {
                    reason: Reason::Protocol,
                    retry_after: None,
                };
            }
        }

        if let Some(io_err) = source.downcast_ref::<io::Error>() {
            if is_https && has_io_error_kind(io_err, |k| k == io::ErrorKind::InvalidData) {
                return SendError::Permanent {
                    reason: Reason::Tls,
                };
            }
            if has_io_error_kind(io_err, |k| {
                matches!(
                    k,
                    io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                )
            }) {
                return SendError::Retryable {
                    reason: Reason::Protocol,
                    retry_after: None,
                };
            }
        }

        current = source.source();
    }

    SendError::Permanent {
        reason: Reason::Protocol,
    }
}

/// Returns true if any `io::Error` in `err`'s `source()` or `io::Error::get_ref()` chain
/// satisfies `pred`. `std::io::Error::source()` skips its own `get_ref()` wrapper, so walking
/// `get_ref()` is required to see `io::ErrorKind::InvalidData` wrapped by `hyper-rustls`'s
/// `io::Error::other(...)`.
fn has_io_error_kind(err: &(dyn StdError + 'static), pred: impl Fn(io::ErrorKind) -> bool) -> bool {
    fn walk(err: &(dyn StdError + 'static), pred: &impl Fn(io::ErrorKind) -> bool) -> bool {
        let mut current = Some(err);
        while let Some(source) = current {
            if let Some(io_err) = source.downcast_ref::<io::Error>() {
                if pred(io_err.kind()) {
                    return true;
                }
                if let Some(inner) = io_err.get_ref()
                    && walk(inner, pred)
                {
                    return true;
                }
            }
            current = source.source();
        }
        false
    }
    walk(err, &pred)
}
