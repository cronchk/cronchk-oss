//! The ping API: `POST /api/v1/ping` and `POST /api/v1/ping/{key}`.
//!
//! The key comes from `Authorization: Bearer ck_…` or from the path. The body
//! is JSON with any `Content-Type`, at most 16 KB.

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, PathRejection};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::Extension;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use chrono::SecondsFormat;
use serde_json::json;

use crate::client_ip::{client_ip, limit_key};
use crate::keys;
use crate::metrics::{KeySource, PingOutcome};
use crate::ping::parse_ping;
use crate::runs::{self, StoreError};
use crate::server::AppState;

/// The largest ping body, in bytes.
pub const MAX_BODY_BYTES: usize = 16 * 1024;

/// The route of a ping with the key in the `Authorization` header.
pub const PING_ROUTE: &str = "/api/v1/ping";

/// The route of a ping with the key in the path.
pub const PING_KEY_ROUTE: &str = "/api/v1/ping/{key}";

/// The `Retry-After` seconds of a 429 for a limit of the organization (such
/// as its job limit): a person must act first, so a fast retry does not help.
const LIMIT_RETRY_AFTER: &str = "60";

/// The routes of the ping API.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(PING_ROUTE, post(ping_with_header))
        .route(PING_KEY_ROUTE, post(ping_with_path))
        // Unknown API paths and wrong methods also get the JSON error body.
        .route("/api", any(|| async { ApiError::NotFound }))
        .route("/api/", any(|| async { ApiError::NotFound }))
        .route("/api/{*rest}", any(|| async { ApiError::NotFound }))
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// True for a path of the ping API (`/api` and below).
pub fn is_api_path(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// An error answer of the ping API: `{"ok": false, "error": "…"}`.
#[derive(Debug)]
pub enum ApiError {
    /// 400: the body is not a valid ping.
    BadRequest(String),
    /// 401: no API key, or a key that is not valid.
    Unauthorized,
    /// 413: the body is larger than 16 KB.
    TooLarge,
    /// 429: the key sent too many requests.
    TooManyRequests,
    /// 429: the keys of the organization together sent too many requests.
    OrganizationTooManyRequests,
    /// 429: a limit of the organization (security F03) stops the ping, such
    /// as its job limit. The text names the limit. Waiting does not help
    /// soon, so `Retry-After` is longer.
    Limit(String),
    /// 429: the client address sent too many keys that are not in the cache.
    TooManyLookups,
    /// 503: try again soon.
    Busy,
    /// 500: an internal error. The details go to the log, not to the client.
    Internal,
    /// 404: no such API path.
    NotFound,
    /// 405: the path does not take this method.
    MethodNotAllowed,
}

impl ApiError {
    /// The outcome of a ping request with this error, for the metrics.
    fn ping_outcome(&self) -> Option<PingOutcome> {
        match self {
            ApiError::BadRequest(_) => Some(PingOutcome::BadRequest),
            ApiError::Unauthorized => Some(PingOutcome::Unauthorized),
            ApiError::TooLarge => Some(PingOutcome::TooLarge),
            ApiError::TooManyRequests => Some(PingOutcome::RateLimited),
            ApiError::OrganizationTooManyRequests => Some(PingOutcome::OrganizationRateLimited),
            ApiError::Limit(_) => Some(PingOutcome::LimitReached),
            ApiError::TooManyLookups => Some(PingOutcome::LookupLimited),
            ApiError::Busy => Some(PingOutcome::Busy),
            ApiError::Internal => Some(PingOutcome::Error),
            ApiError::NotFound | ApiError::MethodNotAllowed => None,
        }
    }
}

impl IntoResponse for ApiError {
    /// The JSON error body. The answer has the ping outcome of the error in
    /// its extensions, for the metrics.
    fn into_response(self) -> Response {
        let outcome = self.ping_outcome();
        let retry_after = match self {
            ApiError::Limit(_) => LIMIT_RETRY_AFTER,
            _ => "1",
        };
        let (status, message) = match self {
            ApiError::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            ApiError::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "a valid API key is required: send Authorization: Bearer ck_… \
                 or use the path /api/v1/ping/ck_…"
                    .to_string(),
            ),
            ApiError::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("the body must be {} KB or less", MAX_BODY_BYTES / 1024),
            ),
            ApiError::TooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many requests for this API key: wait and send the ping again".to_string(),
            ),
            ApiError::OrganizationTooManyRequests => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many requests for the organization of this API key (all its keys \
                 together): wait and send the ping again"
                    .to_string(),
            ),
            ApiError::Limit(message) => (StatusCode::TOO_MANY_REQUESTS, message),
            ApiError::TooManyLookups => (
                StatusCode::TOO_MANY_REQUESTS,
                "too many requests with unknown keys from this client address: wait and \
                 send the ping again"
                    .to_string(),
            ),
            ApiError::Busy => (
                StatusCode::SERVICE_UNAVAILABLE,
                "the server is busy: send the ping again with the same run_id, because the \
                 server can have recorded it"
                    .to_string(),
            ),
            ApiError::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal error: send the ping again".to_string(),
            ),
            ApiError::NotFound => (
                StatusCode::NOT_FOUND,
                "no such API path: use POST /api/v1/ping".to_string(),
            ),
            ApiError::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "this path takes POST only".to_string(),
            ),
        };
        let mut response =
            (status, axum::Json(json!({"ok": false, "error": message}))).into_response();
        if matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
        ) {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static(retry_after));
        }
        if let Some(outcome) = outcome {
            response.extensions_mut().insert(outcome);
        }
        response
    }
}

/// The TCP peer of the connection. Tests that call the router directly have
/// none: they count as one client.
pub(crate) type Peer = Option<Extension<ConnectInfo<SocketAddr>>>;

pub(crate) fn requester(state: &AppState, peer: Peer, headers: &HeaderMap) -> IpAddr {
    let peer = match peer {
        Some(Extension(info)) => info.0.ip(),
        None => {
            // `serve` always gives the peer. Only tests should get here.
            use std::sync::atomic::{AtomicBool, Ordering};
            static WARNED: AtomicBool = AtomicBool::new(false);
            if !WARNED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "a request has no peer address: all such requests count as one client"
                );
            }
            IpAddr::V4(Ipv4Addr::UNSPECIFIED)
        }
    };
    warn_about_an_unknown_proxy(state, peer, headers);
    client_ip(peer, headers, &state.config.trusted_proxies)
}

/// Log a warning one time when requests seem to come through a reverse proxy
/// that `trusted_proxies` does not list. Then all clients share one limit.
fn warn_about_an_unknown_proxy(state: &AppState, peer: IpAddr, headers: &HeaderMap) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static WARNED: AtomicBool = AtomicBool::new(false);
    let local = match peer {
        IpAddr::V4(v4) => v4.is_private() || v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
    };
    if local
        && state.config.trusted_proxies.is_empty()
        && headers.contains_key("x-forwarded-for")
        && !WARNED.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            peer = %peer,
            "requests with X-Forwarded-For come from a local address, but trusted_proxies \
             is empty: all clients behind this proxy share one rate limit"
        );
    }
}

async fn ping_with_header(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let client = requester(&state, peer, &headers);
    let Some(key) = bearer_key(&headers) else {
        log_rejected_key(&state, client);
        return Err(ApiError::Unauthorized);
    };
    handle_ping(&state, &key, client, body).await
}

async fn ping_with_path(
    State(state): State<AppState>,
    peer: Peer,
    headers: HeaderMap,
    key: Result<Path<String>, PathRejection>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let client = requester(&state, peer, &headers);
    // A path segment that does not decode cannot be a key.
    let Ok(Path(key)) = key else {
        log_rejected_key(&state, client);
        return Err(ApiError::Unauthorized);
    };
    handle_ping(&state, &key, client, body).await
}

/// Log a refused API key (no key, a key that is not valid or revoked) at
/// most once each minute for each client address. The key is not logged.
fn log_rejected_key(state: &AppState, client: IpAddr) {
    if state
        .security_log_limiter
        .allow(format!("401:{}", limit_key(client)))
    {
        tracing::warn!(
            target: "security",
            event = "api_key_rejected",
            request_id = crate::request_id::current(),
            client = %client,
            "a ping with no valid API key"
        );
    }
}

/// The key of an `Authorization: Bearer <key>` header.
pub(crate) fn bearer_key(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, key) = value.split_once(char::is_whitespace)?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| key.trim().to_string())
}

async fn handle_ping(
    state: &AppState,
    key: &str,
    client: IpAddr,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let (key_id, organization_id) = authenticate(state, key, client).await?;
    let body = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::TooLarge
        } else {
            ApiError::BadRequest(format!("cannot read the body: {rejection}"))
        }
    })?;
    let ping = parse_ping(&body).map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let result = runs::record_ping(&state.pool, organization_id, &ping, &state.config.limits)
        .await
        .map_err(|error| match error {
            StoreError::Invalid(message) => ApiError::BadRequest(message),
            StoreError::Busy => ApiError::Busy,
            // A key of a deleted organization, from the cache: the key is
            // gone from the database, so the next ping reads it again and
            // gets 401 too.
            StoreError::UnknownOrganization => {
                state.key_cache.forget(key_id);
                log_rejected_key(state, client);
                ApiError::Unauthorized
            }
            StoreError::TooManyJobs { limit } => {
                log_limit_reached(state, organization_id, "jobs", limit);
                ApiError::Limit(error.to_string())
            }
            StoreError::TooManyOpenRuns { limit } => {
                log_limit_reached(state, organization_id, "open_runs_per_job", limit);
                ApiError::Limit(error.to_string())
            }
            StoreError::Database(error) => database_error(&error, "cannot record a ping"),
            other => {
                tracing::error!(error = %other, "cannot record a ping");
                ApiError::Internal
            }
        })?;
    // `record_ping` committed: count the ping and its alert.
    state.metrics.ping_event(ping.event);
    if let Some(alert) = &result.alert {
        state.metrics.alert_written(alert);
    }
    let answer = json!({
        "ok": true,
        "job": ping.job,
        "run_id": result.run_id,
        "status": result.state.as_str(),
        "deadline": result.deadline.to_rfc3339_opts(SecondsFormat::Secs, true),
    });
    let mut response = (StatusCode::ACCEPTED, axum::Json(answer)).into_response();
    response.extensions_mut().insert(PingOutcome::Accepted);
    Ok(response)
}

/// Log that a ping reached a limit of its organization (security F03), at
/// most once each minute for each organization and limit.
fn log_limit_reached(state: &AppState, organization_id: i64, limit: &'static str, max: i64) {
    if state
        .security_log_limiter
        .allow(format!("limit:{limit}:{organization_id}"))
    {
        tracing::warn!(
            target: "security",
            event = "organization_limit_reached",
            request_id = crate::request_id::current(),
            limit,
            organization_id,
            max,
            "an organization reached one of its limits"
        );
    }
}

/// True for database errors that end when the load goes down: no free
/// connection in the pool, a deadlock, a serialization failure or a lock that
/// is not available. The client can send the ping again.
pub fn is_busy(error: &sqlx::Error) -> bool {
    match error {
        sqlx::Error::PoolTimedOut => true,
        sqlx::Error::Database(error) => {
            matches!(error.code().as_deref(), Some("40P01" | "40001" | "55P03"))
        }
        _ => false,
    }
}

/// Map a database error to 503 (busy) or 500 (internal), and log it.
fn database_error(error: &sqlx::Error, context: &str) -> ApiError {
    if is_busy(error) {
        tracing::warn!(error = %error, "{context}: the database is busy");
        ApiError::Busy
    } else {
        tracing::error!(error = %error, "{context}");
        ApiError::Internal
    }
}

/// Find the organization of a live API key, and apply its rate limit.
///
/// A key in the cache needs no query. A key that is not in the cache needs a
/// lookup, and the lookups of each client (an IPv4 address, or an IPv6 /64
/// network) have a limit. So random keys from one client cannot use up the
/// database connections or block the keys of other clients. Behind a reverse
/// proxy, this is true only when `trusted_proxies` lists the proxy.
async fn authenticate(state: &AppState, key: &str, client: IpAddr) -> Result<(i64, i64), ApiError> {
    if !keys::is_key_format(key) {
        log_rejected_key(state, client);
        return Err(ApiError::Unauthorized);
    }
    let hash = keys::hash(key);
    let (key_id, organization_id) = match state.key_cache.get(&hash) {
        Some(cached) => {
            state.metrics.key_lookup(KeySource::Cache);
            (cached.key_id, cached.organization_id)
        }
        None => {
            if !state.lookup_limiter.allow(limit_key(client)) {
                if state
                    .security_log_limiter
                    .allow(format!("lookups:{}", limit_key(client)))
                {
                    tracing::warn!(
                        target: "security",
                        event = "api_lookup_limited",
                        request_id = crate::request_id::current(),
                        client = %client,
                        "too many unknown API keys from one client address"
                    );
                }
                return Err(ApiError::TooManyLookups);
            }
            state.metrics.key_lookup(KeySource::Database);
            let found = sqlx::query!(
                "SELECT id, organization_id FROM api_keys
                 WHERE key_hash = $1 AND revoked_at IS NULL",
                hash,
            )
            .fetch_optional(&state.pool)
            .await
            .map_err(|error| database_error(&error, "cannot read the API keys"))?;
            let Some(found) = found else {
                log_rejected_key(state, client);
                return Err(ApiError::Unauthorized);
            };
            state.key_cache.put(hash, found.id, found.organization_id);
            (found.id, found.organization_id)
        }
    };
    // The rate limit of the key and of its organization (all its keys
    // together, security F03). A limit that refuses the ping uses no token
    // of the other one. Accepted race: two pings of one key at the same time
    // can both pass `would_allow`; then one of them uses a token of the
    // organization and still gets 429.
    let keys = &state.limiter;
    let organizations = &state.org_ping_limiter;
    let key_refused = || ("key", format!("key:{key_id}"), ApiError::TooManyRequests);
    let refused = if !keys.would_allow(&key_id) {
        Some(key_refused())
    } else if !organizations.allow(organization_id) {
        Some((
            "organization",
            format!("organization:{organization_id}"),
            ApiError::OrganizationTooManyRequests,
        ))
    } else if !keys.allow(key_id) {
        Some(key_refused())
    } else {
        None
    };
    if let Some((reason, log_key, error)) = refused {
        if state.security_log_limiter.allow(log_key) {
            tracing::warn!(
                target: "security",
                event = "api_rate_limited",
                request_id = crate::request_id::current(),
                reason,
                key_id,
                organization_id,
                "an API key or its organization is above the rate limit"
            );
        }
        return Err(error);
    }
    // Record the use at most once a minute for each key, in a background
    // task, so that it adds no wait to the ping. An error is only logged.
    if state.key_cache.should_record_use(key_id) {
        let pool = state.pool.clone();
        let cache = state.key_cache.clone();
        tokio::spawn(async move {
            if let Err(error) = sqlx::query!(
                "UPDATE api_keys SET last_used_at = clock_timestamp() WHERE id = $1",
                key_id,
            )
            .execute(&pool)
            .await
            {
                // At the stop, the pool closes: then the record is lost, with no warning.
                if !matches!(error, sqlx::Error::PoolClosed) {
                    tracing::warn!(error = %error, "cannot record the use of an API key");
                }
                cache.forget_use(key_id);
            }
        });
    }
    Ok((key_id, organization_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, value.parse().expect("header value"));
        headers
    }

    #[test]
    fn a_pool_timeout_is_busy() {
        assert!(is_busy(&sqlx::Error::PoolTimedOut));
        assert!(!is_busy(&sqlx::Error::RowNotFound));
    }

    #[test]
    fn bearer_key_reads_the_authorization_header() {
        assert_eq!(bearer_key(&headers("Bearer ck_x")).as_deref(), Some("ck_x"));
        assert_eq!(
            bearer_key(&headers("bearer  ck_x ")).as_deref(),
            Some("ck_x")
        );
        assert_eq!(
            bearer_key(&headers("Bearer\tck_x")).as_deref(),
            Some("ck_x")
        );
        assert_eq!(bearer_key(&headers("Basic abc")), None);
        assert_eq!(bearer_key(&headers("ck_x")), None);
        assert_eq!(bearer_key(&HeaderMap::new()), None);
    }
}
