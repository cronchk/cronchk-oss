//! The health endpoints and the client of `cronchk healthcheck`.
//!
//! - `GET /livez` (liveness) checks only that the process answers. It does
//!   not use the database: a database outage must not make an orchestrator
//!   restart all instances.
//! - `GET /readyz` (readiness) checks the database with `SELECT 1` and the
//!   stop state. It answers 503 when the database does not answer in
//!   `READY_TIMEOUT`, or after the stop signal. The wait for a pool
//!   connection is part of this time, so a pool with no free connection for
//!   `READY_TIMEOUT` also gives 503.
//! - `GET /healthz` gives the same answer as `/readyz`.
//!
//! Readiness does not check the checker, the providers or the watchdog. If
//! it did, a problem there would make the load balancer remove all
//! instances, and the pings would be lost. The metrics and the watchdog
//! report these problems.
//!
//! The endpoints are public. So the bodies are plain text, with no version
//! and no error detail, and an instance runs at most one database check each
//! `READY_CACHE` (security review, F13).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use cronchk_providers::reqwest;
use sqlx::PgPool;
use tokio::sync::Mutex;

use crate::server::AppState;

/// The paths of the health endpoints.
pub const PATHS: &[&str] = &["/livez", "/readyz", "/healthz"];

/// The time limit of the database check of `/readyz`: the wait for a
/// connection and the query together. It is shorter than the wait for a
/// pool connection (10 s), so that a probe gets an answer in time.
pub const READY_TIMEOUT: Duration = Duration::from_secs(2);

/// The time that `/readyz` keeps the result of a database check. Requests
/// in this time get the same result with no query.
pub const READY_CACHE: Duration = Duration::from_secs(1);

/// The time limit of `cronchk healthcheck`: the connection and the answer.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// The most bytes of the answer body that `cronchk healthcheck` reads.
const MAX_CHECK_BODY: usize = 256;

/// The most characters of the answer body in a `cronchk healthcheck`
/// message.
const MAX_CHECK_DETAIL: usize = 100;

/// The state of the health endpoints. `AppState` shares one value.
#[derive(Debug, Default)]
pub struct Health {
    /// True after the stop signal.
    stopping: AtomicBool,
    /// The end time and the result of the last database check.
    last_check: std::sync::Mutex<Option<(Instant, bool)>>,
    /// Held during a database check, so that only one check runs at a time.
    check_lock: Mutex<()>,
}

impl Health {
    /// Record the stop signal. From now on, `/readyz` answers 503. `serve`
    /// calls it. The server also stops taking new connections at the
    /// signal, so only a connection that is still open gets this answer
    /// (PLAN.md, "Open problems").
    pub fn set_stopping(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }

    /// True after the stop signal.
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }

    /// The result of the last database check, if it is younger than
    /// `READY_CACHE`.
    fn cached(&self) -> Option<bool> {
        let last_check = *self.last_check.lock().unwrap_or_else(|e| e.into_inner());
        last_check
            .filter(|(at, _)| at.elapsed() < READY_CACHE)
            .map(|(_, ready)| ready)
    }
}

/// True when the database answers `SELECT 1` in `READY_TIMEOUT`. A result
/// younger than `READY_CACHE` is used again. Requests that come during a
/// check wait for its result. The check runs in its own task, so it saves
/// its result also when the request that started it goes away (for example
/// a probe with a 1 s limit).
async fn database_ready(health: &Arc<Health>, pool: &PgPool) -> bool {
    if let Some(ready) = health.cached() {
        return ready;
    }
    let health = Arc::clone(health);
    let pool = pool.clone();
    let task = tokio::spawn(async move {
        let _check = health.check_lock.lock().await;
        // Another request can have done a check during the wait.
        if let Some(ready) = health.cached() {
            return ready;
        }
        let ready = check_database(&pool).await;
        *health.last_check.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), ready));
        ready
    });
    task.await.unwrap_or(false)
}

/// True for the path of a health endpoint.
pub fn is_health_path(path: &str) -> bool {
    PATHS.contains(&path)
}

/// The routes of the health endpoints. `GET` also answers `HEAD`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/livez", get(livez))
        .route("/readyz", get(readyz))
        .route("/healthz", get(readyz))
}

/// `GET /livez`: 200 when the process answers.
async fn livez() -> &'static str {
    "ok\n"
}

/// `GET /readyz` and `GET /healthz`: 200 when the database answers and the
/// stop signal did not come, else 503.
async fn readyz(State(state): State<AppState>) -> Response {
    if state.health.is_stopping() {
        return not_ready("not ready: stopping\n");
    }
    let database_ready = database_ready(&state.health, &state.pool).await;
    // The stop signal can come during the wait for the database check.
    if state.health.is_stopping() {
        not_ready("not ready: stopping\n")
    } else if database_ready {
        "ok\n".into_response()
    } else {
        not_ready("not ready: database\n")
    }
}

/// Run `SELECT 1` with the time limit `READY_TIMEOUT`.
async fn check_database(pool: &PgPool) -> bool {
    let query = sqlx::query_scalar!(r#"SELECT 1 AS "one!""#).fetch_one(pool);
    match tokio::time::timeout(READY_TIMEOUT, query).await {
        Ok(Ok(_)) => true,
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "the readiness check cannot reach the database");
            false
        }
        Err(_) => {
            tracing::warn!(
                limit_seconds = READY_TIMEOUT.as_secs(),
                "the database did not answer the readiness check in time"
            );
            false
        }
    }
}

/// A 503 answer with a plain text body.
fn not_ready(body: &'static str) -> Response {
    (StatusCode::SERVICE_UNAVAILABLE, body).into_response()
}

/// The URL of `/readyz` on the local machine for the `listen` address. An
/// address for all interfaces (`0.0.0.0` or `[::]`) changes to the loopback
/// address of the same family.
pub fn default_url(listen: SocketAddr) -> String {
    let mut address = listen;
    if address.ip().is_unspecified() {
        address.set_ip(match address.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    format!("http://{address}/readyz")
}

/// The HTTP client of `cronchk healthcheck`. It uses the HTTP library and
/// the TLS settings of the provider catalog (rustls with `ring` and the
/// certificate store of the system), but no proxy: a proxy cannot reach the
/// loopback address of this machine. It follows no redirects.
fn check_client() -> Result<reqwest::Client, String> {
    // The catalog builds reqwest with no crypto provider of its own, so the
    // client uses the default provider of the process.
    crate::server::install_crypto_provider();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CHECK_TIMEOUT)
        .user_agent(concat!("cronchk-healthcheck/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.without_url().to_string())
}

/// Send `GET url` (the `cronchk healthcheck` command). `Ok` for HTTP 200.
/// The error text tells the status and the start of the body, or why no
/// answer came. The time limit is `CHECK_TIMEOUT`.
pub async fn check(url: &str) -> Result<(), String> {
    let client = check_client().map_err(|error| format!("cannot make the HTTP client: {error}"))?;
    let shown = shown_url(url);
    let mut response = client.get(url).send().await.map_err(|error| {
        if error.is_timeout() {
            format!("no answer from {shown} in {} s", CHECK_TIMEOUT.as_secs())
        } else if error.is_builder() {
            format!("{shown} is not a valid URL: {}", error_text(error))
        } else {
            format!("no answer from {shown}: {}", error_text(error))
        }
    })?;
    let status = response.status();
    if status == reqwest::StatusCode::OK {
        return Ok(());
    }
    // The start of the body, for example "not ready: database". The time
    // limit of the request also applies to the body. A body error is not
    // important: the status is the result.
    let mut body = Vec::new();
    while body.len() < MAX_CHECK_BODY {
        match response.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) | Err(_) => break,
        }
    }
    let detail = body_detail(&body);
    if detail.is_empty() {
        Err(format!("{shown} answered HTTP {}", status.as_u16()))
    } else {
        Err(format!(
            "{shown} answered HTTP {}: {detail}",
            status.as_u16()
        ))
    }
}

/// The URL for a message, with its user and password replaced by `***`.
/// A container keeps the output of its health check.
fn shown_url(url: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(url)
        && matches!(parsed.scheme(), "http" | "https")
    {
        if parsed.username().is_empty() && parsed.password().is_none() {
            return url.to_string();
        }
        let _ = parsed.set_password(None);
        let _ = parsed.set_username("***");
        return parsed.to_string();
    }
    // A text that is not an http URL can still hold a user and a password
    // before an `@`. The end of the user part is not known, so hide all the
    // text up to the last `@`.
    match url.rfind('@') {
        Some(at) => {
            let start = url.find("://").map_or(0, |scheme| scheme + 3).min(at);
            format!("{}***@{}", &url[..start], &url[at + 1..])
        }
        None => url.to_string(),
    }
}

/// The first line of a body, with no control characters, cut to
/// `MAX_CHECK_DETAIL` characters.
fn body_detail(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(&body[..body.len().min(MAX_CHECK_BODY)]);
    text.lines()
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CHECK_DETAIL)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The text of a request error and its causes, such as "connection
/// refused". The URL is not in the text: the message gives it once.
fn error_text(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_url_uses_the_loopback_address_for_all_interfaces() {
        let url = |listen: &str| default_url(listen.parse().expect("address"));
        assert_eq!(url("0.0.0.0:8080"), "http://127.0.0.1:8080/readyz");
        assert_eq!(url("[::]:9000"), "http://[::1]:9000/readyz");
        assert_eq!(url("10.1.2.3:80"), "http://10.1.2.3:80/readyz");
        assert_eq!(url("[fd00::5]:8080"), "http://[fd00::5]:8080/readyz");
    }

    #[test]
    fn the_body_detail_is_one_short_line() {
        assert_eq!(body_detail(b"not ready: database\n"), "not ready: database");
        assert_eq!(body_detail(b"first\r\nsecond"), "first");
        assert_eq!(body_detail(b"a\x1b[31mb"), "a[31mb");
        assert_eq!(body_detail(b""), "");
        let long = "x".repeat(500);
        assert_eq!(body_detail(long.as_bytes()).len(), MAX_CHECK_DETAIL);
    }

    #[test]
    fn a_shown_url_has_no_password() {
        assert_eq!(
            shown_url("http://admin:secret@127.0.0.1:8080/readyz"),
            "http://***@127.0.0.1:8080/readyz"
        );
        assert_eq!(
            shown_url("http://token@127.0.0.1:8080/readyz"),
            "http://***@127.0.0.1:8080/readyz"
        );
        assert_eq!(
            shown_url("http://127.0.0.1:8080/readyz"),
            "http://127.0.0.1:8080/readyz"
        );
        assert_eq!(shown_url("not a url"), "not a url");
        assert_eq!(
            shown_url("http://admin:secret@127.0.0.1:99999/readyz"),
            "http://***@127.0.0.1:99999/readyz"
        );
        assert_eq!(shown_url("admin:secret@host"), "***@host");
    }

    #[test]
    fn the_check_client_starts() {
        assert!(check_client().is_ok());
    }
}
