//! Tests for the metrics (O3): the metrics router (status, content type and
//! token), the value of each metric after a full flow, the Golden Signals
//! map, the number of series, and the privacy of the output.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use common::{PASSWORD, send};
use cronchk::checker;
use cronchk::config::Config;
use cronchk::dispatcher::{self, Dispatcher};
use cronchk::keys;
use cronchk::metrics::{self, CONTENT_TYPE};
use cronchk::ratelimit::RateLimiter;
use cronchk::server::{AppState, router};
use cronchk_providers::{Catalog, Message, Provider, ReceiverError, SendError};
use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// The values of the flow. None of them can be in the metrics.
const SLUG: &str = "secret-slug-acme";
const ORGANIZATION: &str = "Secret Organization Name";
const CHANNEL: &str = "secret-channel-name";
const LATE_JOB: &str = "secret-job-report";
const FAILED_JOB: &str = "secret-job-backup";
const OK_JOB: &str = "secret-job-daily";
const RUN_ID: &str = "secret-run-id-7";
const HOST: &str = "secret-host.example.net";
const RECEIVERS: [&str; 3] = [
    "secret-receiver-1",
    "secret-receiver-2",
    "secret-receiver-3",
];
const TEST_RECEIVER: &str = "secret-receiver-test";
const EMAIL: &str = "secret.user@example.org";
const USER_ORGANIZATION: &str = "Secret User Organization";
const USER_SLUG: &str = "secret-user-organization";
const WATCHDOG_HOST: &str = "secret-watchdog.example.net";
const WATCHDOG_KEY: &str = "secret-watchdog-key";
const UNKNOWN_KEY: &str = "ck_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER_UNKNOWN_KEY: &str = "ck_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// The token of `/metrics` in the flow.
const TOKEN: &str = "metrics-token-0123456789-abcdefghij";

/// A provider of the kind `telegram` that gives the results in its queue
/// (success when the queue is empty).
#[derive(Default)]
struct Fake {
    results: Mutex<VecDeque<Result<(), SendError>>>,
    /// Each send waits a long time (a provider that hangs).
    hangs: bool,
}

#[async_trait]
impl Provider for Fake {
    fn kind(&self) -> &'static str {
        "telegram"
    }
    async fn check_settings(&self) -> Result<(), SendError> {
        Ok(())
    }
    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError> {
        Ok(receiver.to_string())
    }
    async fn send(&self, _receiver: &str, _message: &Message) -> Result<(), SendError> {
        if self.hangs {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))
    }
}

/// A config with the base settings and `extra`.
fn config(extra: &str) -> Config {
    Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n{extra}"
        ),
        |_| None,
    )
    .expect("valid config")
}

/// Send a request to the metrics router. Give the status, the headers and
/// the body.
async fn scrape(
    app: &Router,
    method: &str,
    path: &str,
    authorization: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(value) = authorization {
        request = request.header(header::AUTHORIZATION, value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// The metrics text of a state, with the token of the flow.
async fn metrics_text(state: &AppState) -> String {
    let (status, _, body) = scrape(
        &metrics::router(state.clone()),
        "GET",
        "/metrics",
        Some(&format!("Bearer {TOKEN}")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The value of one series (the name with its labels, in their order), or
/// `None` when the output does not have it.
fn value(text: &str, series: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix(series)?.strip_prefix(' ')?;
        Some(rest.parse().expect("a number"))
    })
}

/// The value of a series that must be in the output.
fn must(text: &str, series: &str) -> f64 {
    value(text, series).unwrap_or_else(|| panic!("no series {series} in:\n{text}"))
}

/// The labels of a sample line, as (name, value) pairs. A label value of
/// the metrics has no quote, so the first quote ends it.
fn labels(line: &str) -> Vec<(&str, &str)> {
    let mut labels = Vec::new();
    let Some((_, mut rest)) = line.split_once('{') else {
        return labels;
    };
    while let Some((name, after)) = rest.split_once("=\"") {
        let end = after.find('"').expect("a closing quote");
        labels.push((name.trim_start_matches(','), &after[..end]));
        rest = &after[end + 1..];
        if rest.starts_with('}') {
            break;
        }
    }
    labels
}

/// The sample lines (one for each series).
fn samples(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// A ping to the main router. Give the status.
async fn ping(app: &Router, path: &str, key: Option<&str>, body: impl Into<Body>) -> StatusCode {
    let mut request = Request::post(path);
    if let Some(key) = key {
        request = request.header(header::AUTHORIZATION, format!("Bearer {key}"));
    }
    app.clone()
        .oneshot(request.body(body.into()).expect("request"))
        .await
        .expect("response")
        .status()
}

/// The full flow: pings with each outcome, a Late alarm with no channel, a
/// routed Failed alert that a fake provider sends, retries and fails, the
/// log-in outcomes and a channel test. Give the state and the secrets of
/// the flow.
async fn flow(pool: &PgPool) -> (AppState, Vec<String>) {
    let organization: i64 =
        sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $2) RETURNING id")
            .bind(SLUG)
            .bind(ORGANIZATION)
            .fetch_one(pool)
            .await
            .expect("insert organization");
    let key = keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash) VALUES ($1, 'k', $2, $3)",
    )
    .bind(organization)
    .bind(&key.shown)
    .bind(&key.hash)
    .execute(pool)
    .await
    .expect("insert key");
    let key = key.key;
    let fake = Arc::new(Fake::default());
    let mut catalog = Catalog::default();
    catalog.insert(fake.clone());
    let state = AppState::new(
        pool.clone(),
        config(&format!(
            "signup = \"open\"\n\
             watchdog_url = \"https://{WATCHDOG_HOST}/ping/{WATCHDOG_KEY}\"\n\
             metrics_listen = \"127.0.0.1:9464\"\n\
             metrics_token = \"{TOKEN}\"\n"
        )),
        catalog,
    );
    let app = router(state.clone());

    // A start, then the checker turns the run Late: the alarm has no
    // channel, because the organization has none yet.
    let start = json!({"job": LATE_JOB, "run_id": RUN_ID, "expected_duration": "1m", "host": HOST});
    assert_eq!(
        ping(&app, "/api/v1/ping", Some(&key), start.to_string()).await,
        StatusCode::ACCEPTED
    );
    sqlx::query("UPDATE runs SET deadline = clock_timestamp() - interval '1 second'")
        .execute(pool)
        .await
        .expect("pass the deadline");
    let health = state.checker_health.clone();
    let (stop, stopped) = tokio::sync::watch::channel(false);
    // The first cycle starts at once; the next one would come an hour later.
    let checker = tokio::spawn(checker::run(
        pool.clone(),
        Duration::from_secs(3600),
        cronchk::limits::Limits::default(),
        health.clone(),
        state.metrics.clone(),
        stopped,
    ));
    for _ in 0..1000 {
        if health.since_last_cycle().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop.send(true).expect("stop the checker");
    checker.await.expect("checker");

    // A default channel: the Failed alert has a delivery for each receiver.
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, $2, 'telegram', $3)",
    )
    .bind(organization)
    .bind(CHANNEL)
    .bind(&RECEIVERS[..])
    .execute(pool)
    .await
    .expect("insert channel");
    let fail = json!({"job": FAILED_JOB, "event": "fail", "exit_code": 2, "host": HOST});
    let path = format!("/api/v1/ping/{key}");
    assert_eq!(
        ping(&app, &path, None, fail.to_string()).await,
        StatusCode::ACCEPTED
    );
    let success = json!({"job": OK_JOB, "event": "success"});
    assert_eq!(
        ping(&app, "/api/v1/ping", Some(&key), success.to_string()).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ping(&app, "/api/v1/ping", Some(&key), vec![b' '; 17 * 1024]).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        ping(&app, "/api/v1/ping", None, "{}").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        ping(&app, "/api/v1/ping/not-a-key", None, "{}").await,
        StatusCode::UNAUTHORIZED
    );

    // Limits of one request.
    let mut tight = state.clone();
    tight.limiter = Arc::new(RateLimiter::per_minute(1));
    tight.lookup_limiter = Arc::new(RateLimiter::per_minute(1));
    tight.login_limiter = Arc::new(RateLimiter::per_minute(1));
    let tight_app = router(tight);
    assert_eq!(
        ping(&tight_app, "/api/v1/ping", Some(&key), "[]").await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        ping(&tight_app, "/api/v1/ping", Some(&key), "[]").await,
        StatusCode::TOO_MANY_REQUESTS
    );
    for (unknown, status) in [
        (UNKNOWN_KEY, StatusCode::UNAUTHORIZED),
        (OTHER_UNKNOWN_KEY, StatusCode::TOO_MANY_REQUESTS),
    ] {
        let path = format!("/api/v1/ping/{unknown}");
        assert_eq!(ping(&tight_app, &path, None, "{}").await, status);
    }

    // A pool with one connection, in use: busy. Then a closed pool: error.
    let small = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(200))
        .connect_with(pool.connect_options().as_ref().clone())
        .await
        .expect("small pool");
    let mut broken = state.clone();
    broken.pool = small.clone();
    let broken_app = router(broken);
    let held = small.acquire().await.expect("hold the connection");
    assert_eq!(
        ping(&broken_app, "/api/v1/ping", Some(&key), success.to_string()).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    drop(held);
    small.close().await;
    assert_eq!(
        ping(&broken_app, &path, None, success.to_string()).await,
        StatusCode::INTERNAL_SERVER_ERROR
    );

    // The fake provider sends one delivery, asks to retry one and fails one.
    dispatcher::check_providers(state.catalog.clone(), state.provider_status.clone()).await;
    fake.results.lock().unwrap().extend([
        Ok(()),
        Err(SendError::retry("try later")),
        Err(SendError::Permanent("refused".to_string())),
    ]);
    let dispatcher = Arc::new(
        Dispatcher::new(
            pool.clone(),
            state.catalog.clone(),
            "https://c.example.com".to_string(),
        )
        .with_metrics(state.metrics.clone()),
    );
    let (_keep, never) = tokio::sync::watch::channel(false);
    let report = dispatcher.run_cycle(&never).await.expect("dispatch");
    assert_eq!((report.sent, report.retried, report.failed), (1, 1, 1));

    // Log-in: a success and a limit (one attempt each minute), and a wrong
    // password.
    let user = common::sign_up(&app, EMAIL, USER_ORGANIZATION).await;
    let login = |password: &'static str| [("email", EMAIL), ("password", password)];
    let answer = send(
        &tight_app,
        "POST",
        "/login",
        &[],
        Some(&login(PASSWORD)),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    let answer = send(
        &tight_app,
        "POST",
        "/login",
        &[],
        Some(&login(PASSWORD)),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    let answer = send(
        &app,
        "POST",
        "/login",
        &[],
        Some(&login("wrong password")),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);

    // A channel test: a routed Test alert.
    let channel: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         SELECT id, $2, 'telegram', $3 FROM organizations WHERE slug = $1 RETURNING id",
    )
    .bind(USER_SLUG)
    .bind(CHANNEL)
    .bind(&[TEST_RECEIVER][..])
    .fetch_one(pool)
    .await
    .expect("insert channel of the user");
    let answer = user
        .post(
            &app,
            &format!("/o/{USER_SLUG}/channels/{channel}/test"),
            &[],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);

    let mut secrets: Vec<String> = [
        SLUG,
        ORGANIZATION,
        CHANNEL,
        LATE_JOB,
        FAILED_JOB,
        OK_JOB,
        RUN_ID,
        HOST,
        TEST_RECEIVER,
        EMAIL,
        USER_ORGANIZATION,
        USER_SLUG,
        WATCHDOG_HOST,
        WATCHDOG_KEY,
        UNKNOWN_KEY,
        OTHER_UNKNOWN_KEY,
        TOKEN,
        "not-a-key",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    secrets.extend(RECEIVERS.iter().map(ToString::to_string));
    secrets.push(key);
    (state, secrets)
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_metrics_router_serves_get_metrics_only(pool: PgPool) {
    let state = AppState::new(pool, config(""), Catalog::default());
    let app = metrics::router(state);
    let (status, headers, body) = scrape(&app, "GET", "/metrics", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], CONTENT_TYPE);
    // An HTTP family has no series before its first request.
    assert!(
        body.contains("# TYPE cronchk_ping_requests counter"),
        "{body}"
    );
    assert!(!body.contains("cronchk_http_requests_total"), "{body}");
    assert!(body.ends_with("# EOF\n"), "{body}");
    for path in ["/", "/metrics/", "/livez", "/api/v1/ping", "/other"] {
        let (status, _, _) = scrape(&app, "GET", path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    let (status, _, _) = scrape(&app, "POST", "/metrics", None).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, _, body) = scrape(&app, "HEAD", "/metrics", None).await;
    assert_eq!((status, body.as_str()), (StatusCode::OK, ""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_metrics_router_needs_the_token_when_one_is_set(pool: PgPool) {
    let state = AppState::new(
        pool,
        config(&format!(
            "metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{TOKEN}\"\n"
        )),
        Catalog::default(),
    );
    let app = metrics::router(state);
    let wrong = format!("Bearer {TOKEN}x");
    let basic = format!("Basic {TOKEN}");
    for authorization in [None, Some(wrong.as_str()), Some(basic.as_str())] {
        let (status, headers, body) = scrape(&app, "GET", "/metrics", authorization).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{authorization:?}");
        assert_eq!(headers[header::WWW_AUTHENTICATE], "Bearer");
        assert!(!body.contains("cronchk_"), "{body}");
    }
    let (status, headers, body) =
        scrape(&app, "GET", "/metrics", Some(&format!("Bearer {TOKEN}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], CONTENT_TYPE);
    assert!(body.ends_with("# EOF\n"), "{body}");
    let (status, _, _) = scrape(&app, "GET", "/other", Some(&format!("Bearer {TOKEN}"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_flow_sets_each_metric(pool: PgPool) {
    let (state, _) = flow(&pool).await;
    let text = metrics_text(&state).await;

    // 1 and 2: the versions and the start time.
    assert_eq!(
        must(
            &text,
            &format!(
                "cronchk_build_info{{version=\"{}\",providers_version=\"{}\"}}",
                cronchk::VERSION,
                cronchk_providers::VERSION
            )
        ),
        1.0
    );
    let started = must(&text, "process_start_time_seconds");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .as_secs_f64();
    assert!(started > now - 600.0 && started <= now, "{started}");

    // 3 and 4: the HTTP requests, by route pattern.
    for (series, expected) in [
        ("route=\"/api/v1/ping\",method=\"POST\",status=\"202\"", 2.0),
        (
            "route=\"/api/v1/ping/{key}\",method=\"POST\",status=\"202\"",
            1.0,
        ),
        ("route=\"/api/v1/ping\",method=\"POST\",status=\"503\"", 1.0),
        (
            "route=\"/api/v1/ping/{key}\",method=\"POST\",status=\"500\"",
            1.0,
        ),
        (
            "route=\"/api/v1/ping/{key}\",method=\"POST\",status=\"401\"",
            2.0,
        ),
        ("route=\"/login\",method=\"POST\",status=\"429\"", 1.0),
        ("route=\"/signup\",method=\"POST\",status=\"303\"", 1.0),
    ] {
        assert_eq!(
            must(&text, &format!("cronchk_http_requests_total{{{series}}}")),
            expected,
            "{series}"
        );
    }
    for (route, expected) in [
        ("/api/v1/ping", 7.0),
        ("/api/v1/ping/{key}", 5.0),
        ("/login", 3.0),
    ] {
        assert_eq!(
            must(
                &text,
                &format!("cronchk_http_request_duration_seconds_count{{route=\"{route}\"}}")
            ),
            expected,
            "{route}"
        );
    }

    // 5: each ping outcome.
    let mut outcomes = vec![
        ("accepted", "header", 2.0),
        ("accepted", "path", 1.0),
        ("bad_request", "header", 1.0),
        ("unauthorized", "header", 1.0),
        ("unauthorized", "path", 2.0),
        ("too_large", "header", 1.0),
        ("rate_limited", "header", 1.0),
        ("lookup_limited", "path", 1.0),
        ("busy", "header", 1.0),
        ("error", "path", 1.0),
    ];
    for outcome in metrics::PingOutcome::ALL {
        for auth in ["header", "path"] {
            if !outcomes
                .iter()
                .any(|(name, place, _)| *name == outcome.as_str() && *place == auth)
            {
                outcomes.push((outcome.as_str(), auth, 0.0));
            }
        }
    }
    assert_eq!(outcomes.len(), 2 * metrics::PingOutcome::ALL.len());
    for (outcome, auth, expected) in outcomes {
        assert_eq!(
            must(
                &text,
                &format!("cronchk_ping_requests_total{{outcome=\"{outcome}\",auth=\"{auth}\"}}")
            ),
            expected,
            "{outcome} {auth}"
        );
    }

    // 6 to 8.
    for (series, expected) in [
        ("cronchk_ping_events_total{event=\"start\"}", 1.0),
        ("cronchk_ping_events_total{event=\"success\"}", 1.0),
        ("cronchk_ping_events_total{event=\"fail\"}", 1.0),
        ("cronchk_api_key_lookups_total{source=\"cache\"}", 7.0),
        ("cronchk_api_key_lookups_total{source=\"database\"}", 2.0),
        ("cronchk_login_attempts_total{outcome=\"ok\"}", 1.0),
        (
            "cronchk_login_attempts_total{outcome=\"bad_credentials\"}",
            1.0,
        ),
        (
            "cronchk_login_attempts_total{outcome=\"rate_limited\"}",
            1.0,
        ),
    ] {
        assert_eq!(must(&text, series), expected, "{series}");
    }

    // 9 to 14: the checker and the alerts.
    for (series, expected) in [
        ("cronchk_checker_cycles_total{result=\"completed\"}", 1.0),
        ("cronchk_checker_cycles_total{result=\"budget_used\"}", 0.0),
        ("cronchk_checker_cycles_total{result=\"stopped\"}", 0.0),
        ("cronchk_checker_cycles_total{result=\"failed\"}", 0.0),
        ("cronchk_checker_cycles_total{result=\"panicked\"}", 0.0),
        ("cronchk_checker_cycle_duration_seconds_count", 1.0),
        ("cronchk_checker_runs_late_total", 1.0),
        ("cronchk_checker_job_errors_total", 0.0),
        (
            "cronchk_alerts_written_total{kind=\"late\",routed=\"true\"}",
            0.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"late\",routed=\"false\"}",
            1.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"failed\",routed=\"true\"}",
            1.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"failed\",routed=\"false\"}",
            0.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"recovered\",routed=\"true\"}",
            0.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"recovered\",routed=\"false\"}",
            0.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"test\",routed=\"true\"}",
            1.0,
        ),
        (
            "cronchk_alerts_written_total{kind=\"test\",routed=\"false\"}",
            0.0,
        ),
    ] {
        assert_eq!(must(&text, series), expected, "{series}");
    }
    let age = must(&text, "cronchk_checker_last_cycle_age_seconds");
    assert!((0.0..60.0).contains(&age), "{age}");

    // 15 to 18 and 29: the dispatcher.
    for (outcome, expected) in [
        ("sent", 1.0),
        ("retry", 1.0),
        ("failed", 1.0),
        ("not_recorded", 0.0),
        ("released", 0.0),
    ] {
        assert_eq!(
            must(
                &text,
                &format!(
                    "cronchk_delivery_attempts_total{{provider=\"telegram\",outcome=\"{outcome}\"}}"
                )
            ),
            expected,
            "{outcome}"
        );
    }
    for provider in cronchk_providers::KINDS.iter().copied().chain(["other"]) {
        let sends = if provider == "telegram" { 3.0 } else { 0.0 };
        let sent = if provider == "telegram" { 1.0 } else { 0.0 };
        let label = format!("{{provider=\"{provider}\"}}");
        assert_eq!(
            must(
                &text,
                &format!("cronchk_delivery_send_duration_seconds_count{label}")
            ),
            sends
        );
        assert_eq!(
            must(
                &text,
                &format!("cronchk_alert_delivery_delay_seconds_count{label}")
            ),
            sent
        );
        assert_eq!(
            must(&text, &format!("cronchk_deliveries_in_flight{label}")),
            0.0
        );
    }
    let delay = must(
        &text,
        "cronchk_alert_delivery_delay_seconds_sum{provider=\"telegram\"}",
    );
    assert!((0.0..60.0).contains(&delay), "{delay}");
    for &provider in cronchk_providers::KINDS {
        let current = if provider == "telegram" {
            "ok"
        } else {
            "not_configured"
        };
        for status in ["ok", "failed", "not_configured", "unchecked"] {
            let series =
                format!("cronchk_provider_status{{provider=\"{provider}\",status=\"{status}\"}}");
            let expected = if status == current { 1.0 } else { 0.0 };
            assert_eq!(must(&text, &series), expected, "{series}");
        }
    }

    // 19: the watchdog did not turn yet.
    for result in ["pinged", "skipped", "failed"] {
        let series = format!("cronchk_watchdog_turns_total{{result=\"{result}\"}}");
        assert_eq!(must(&text, &series), 0.0, "{series}");
    }

    // 20, 21 and 30: the saturation gauges.
    let max = f64::from(state.pool.options().get_max_connections());
    assert_eq!(must(&text, "cronchk_db_pool_max_connections"), max);
    let idle = must(&text, "cronchk_db_pool_connections{state=\"idle\"}");
    let in_use = must(&text, "cronchk_db_pool_connections{state=\"in_use\"}");
    assert!(
        idle >= 0.0 && in_use >= 0.0 && idle + in_use <= max,
        "{idle} {in_use}"
    );
    assert_eq!(must(&text, "cronchk_argon2_jobs{state=\"in_use\"}"), 0.0);
    let argon2 = must(&text, "cronchk_argon2_jobs{state=\"max\"}");
    assert!((1.0..=4.0).contains(&argon2), "{argon2}");
}

/// The Golden Signals map of PLAN.md (O3): for each part and signal, the
/// series that answer it. The cells marked (O4) are not here.
const GOLDEN_SIGNALS: &[(&str, &str, &[&str])] = &[
    (
        "HTTP server and ping API",
        "latency",
        &["cronchk_http_request_duration_seconds_count{route=\"/api/v1/ping\"}"],
    ),
    (
        "HTTP server and ping API",
        "traffic",
        &[
            "cronchk_http_requests_total{route=\"/api/v1/ping\",method=\"POST\",status=\"202\"}",
            "cronchk_ping_events_total{event=\"start\"}",
        ],
    ),
    (
        "HTTP server and ping API",
        "errors",
        &[
            "cronchk_http_requests_total{route=\"/api/v1/ping\",method=\"POST\",status=\"503\"}",
            "cronchk_ping_requests_total{outcome=\"busy\",auth=\"header\"}",
            "cronchk_ping_requests_total{outcome=\"error\",auth=\"path\"}",
            "cronchk_ping_requests_total{outcome=\"rate_limited\",auth=\"header\"}",
        ],
    ),
    (
        "HTTP server and ping API",
        "saturation",
        &[
            "cronchk_db_pool_connections{state=\"in_use\"}",
            "cronchk_db_pool_max_connections",
        ],
    ),
    (
        "Checker",
        "latency",
        &[
            "cronchk_checker_cycle_duration_seconds_count",
            // O4: the install gauges.
            "cronchk_checker_lag_seconds{kind=\"deadline\"}",
            "cronchk_checker_lag_seconds{kind=\"repeat\"}",
        ],
    ),
    (
        "Checker",
        "traffic",
        &[
            "cronchk_checker_runs_late_total",
            "cronchk_alerts_written_total{kind=\"late\",routed=\"true\"}",
        ],
    ),
    (
        "Checker",
        "errors",
        &[
            "cronchk_checker_job_errors_total",
            "cronchk_checker_cycles_total{result=\"failed\"}",
            "cronchk_checker_cycles_total{result=\"panicked\"}",
            "cronchk_alerts_written_total{kind=\"late\",routed=\"false\"}",
        ],
    ),
    (
        "Checker",
        "saturation",
        &[
            "cronchk_checker_cycles_total{result=\"budget_used\"}",
            // O4: the install gauges.
            "cronchk_checker_due_runs{kind=\"deadline\"}",
            "cronchk_checker_due_runs{kind=\"repeat\"}",
        ],
    ),
    (
        "Dispatcher",
        "latency",
        &[
            "cronchk_delivery_send_duration_seconds_count{provider=\"telegram\"}",
            "cronchk_alert_delivery_delay_seconds_count{provider=\"telegram\"}",
            // O4: the install gauge.
            "cronchk_dispatcher_lag_seconds",
        ],
    ),
    (
        "Dispatcher",
        "traffic",
        &["cronchk_delivery_attempts_total{provider=\"telegram\",outcome=\"sent\"}"],
    ),
    (
        "Dispatcher",
        "errors",
        &[
            "cronchk_delivery_attempts_total{provider=\"telegram\",outcome=\"retry\"}",
            "cronchk_delivery_attempts_total{provider=\"telegram\",outcome=\"failed\"}",
            "cronchk_provider_status{provider=\"telegram\",status=\"failed\"}",
        ],
    ),
    (
        "Dispatcher",
        "saturation",
        &[
            "cronchk_deliveries_in_flight{provider=\"telegram\"}",
            // O4: the install gauges.
            "cronchk_deliveries_pending{provider=\"telegram\"}",
            "cronchk_deliveries_oldest_pending_age_seconds{provider=\"telegram\"}",
        ],
    ),
    (
        "Log-in",
        "latency",
        &["cronchk_http_request_duration_seconds_count{route=\"/login\"}"],
    ),
    (
        "Log-in",
        "traffic",
        &["cronchk_login_attempts_total{outcome=\"ok\"}"],
    ),
    (
        "Log-in",
        "errors",
        &["cronchk_login_attempts_total{outcome=\"rate_limited\"}"],
    ),
    (
        "Log-in",
        "saturation",
        &[
            "cronchk_argon2_jobs{state=\"in_use\"}",
            "cronchk_argon2_jobs{state=\"max\"}",
        ],
    ),
];

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_golden_signal_is_in_the_output(pool: PgPool) {
    let (state, _) = flow(&pool).await;
    let text = metrics_text(&state).await;
    let parts = [
        "HTTP server and ping API",
        "Checker",
        "Dispatcher",
        "Log-in",
    ];
    for part in parts {
        for signal in ["latency", "traffic", "errors", "saturation"] {
            let cell = GOLDEN_SIGNALS
                .iter()
                .find(|(p, s, _)| *p == part && *s == signal)
                .unwrap_or_else(|| panic!("no cell for {part} {signal}"));
            for series in cell.2 {
                assert!(
                    value(&text, series).is_some(),
                    "{part} {signal}: no series {series}"
                );
            }
        }
    }
    assert_eq!(GOLDEN_SIGNALS.len(), parts.len() * 4);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_output_has_no_private_data(pool: PgPool) {
    let (state, secrets) = flow(&pool).await;
    let text = metrics_text(&state).await;
    for secret in &secrets {
        assert!(
            !text.contains(secret.as_str()),
            "the metrics contain {secret:?}:\n{text}"
        );
    }
    // Also no part of the key, and no email address or URL.
    assert!(!text.contains("ck_"), "{text}");
    assert!(!text.contains('@'), "{text}");
    assert!(!text.contains("https://"), "{text}");
}

/// The `in_flight` series of the provider of the tests.
const IN_FLIGHT: &str = "cronchk_deliveries_in_flight{provider=\"telegram\"}";

/// A dispatcher task with a provider that hangs, and two sends in flight.
/// Give the state (its metrics), the stop sender and the task.
async fn hanging_sends(
    pool: &PgPool,
) -> (
    AppState,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
) {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization");
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'ops', 'telegram', ARRAY['first', 'second'])",
    )
    .bind(organization)
    .execute(pool)
    .await
    .expect("insert channel");
    let mut catalog = Catalog::default();
    catalog.insert(Arc::new(Fake {
        hangs: true,
        ..Fake::default()
    }));
    let state = AppState::new(pool.clone(), config(""), catalog);
    let ping = cronchk::ping::parse_ping(br#"{"job": "backup", "event": "fail"}"#).expect("ping");
    cronchk::runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping");
    let (stopper, stop) = tokio::sync::watch::channel(false);
    let running = tokio::spawn(dispatcher::run(
        Arc::new(
            Dispatcher::new(
                pool.clone(),
                state.catalog.clone(),
                "https://c.example.com".to_string(),
            )
            .with_metrics(state.metrics.clone()),
        ),
        stop,
        Arc::new(std::sync::OnceLock::new()),
        Duration::from_millis(100),
    ));
    let mut started = false;
    for _ in 0..1000 {
        if value(&metrics_text_with_no_token(&state).await, IN_FLIGHT) == Some(2.0) {
            started = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(started, "the two sends did not start");
    (state, stopper, running)
}

/// Check the delivery attempts of the provider of the tests.
fn assert_attempts(text: &str, expected: &[(&str, f64)]) {
    for (outcome, count) in expected {
        let series = format!(
            "cronchk_delivery_attempts_total{{provider=\"telegram\",outcome=\"{outcome}\"}}"
        );
        assert_eq!(must(text, &series), *count, "{series}");
    }
}

/// At the stop, the dispatcher gives back the lease of a send in progress
/// (`released`). A send whose lease ended and that another claim owns is not
/// given back (`not_recorded`).
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_stop_counts_the_sends_that_it_gives_back(pool: PgPool) {
    let (state, stopper, running) = hanging_sends(&pool).await;
    // The lease of one send ends, and another claim takes its row.
    sqlx::query("UPDATE deliveries SET attempts = attempts + 1 WHERE receiver = 'second'")
        .execute(&pool)
        .await
        .expect("another claim");
    stopper.send(true).expect("stop");
    running.await.expect("dispatcher task");
    let text = metrics_text_with_no_token(&state).await;
    assert_eq!(must(&text, IN_FLIGHT), 0.0);
    assert_attempts(
        &text,
        &[("released", 1.0), ("not_recorded", 1.0), ("sent", 0.0)],
    );
}

/// An abort of the dispatcher task (the stop grace of `serve` ended) leaves
/// no send in the in-flight gauge.
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_aborted_dispatcher_leaves_no_send_in_flight(pool: PgPool) {
    let (state, _stopper, running) = hanging_sends(&pool).await;
    running.abort();
    assert!(running.await.expect_err("aborted").is_cancelled());
    let text = metrics_text_with_no_token(&state).await;
    assert_eq!(must(&text, IN_FLIGHT), 0.0);
    assert_attempts(&text, &[("not_recorded", 2.0), ("released", 0.0)]);
}

/// The metrics text of a state with no token.
async fn metrics_text_with_no_token(state: &AppState) -> String {
    let (status, _, body) = scrape(&metrics::router(state.clone()), "GET", "/metrics", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// A random hex text of `bytes` bytes.
fn random_text(bytes: usize) -> String {
    let mut random = vec![0u8; bytes];
    getrandom::fill(&mut random).expect("random bytes");
    random.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn random_paths_and_methods_keep_the_series_few(pool: PgPool) {
    let state = AppState::new(pool, config(""), Catalog::default());
    let app = router(state.clone());
    let methods = [
        "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "BREW", "PROPFIND",
    ];
    let mut tokens = Vec::new();
    for index in 0..50 {
        let token = random_text(6);
        let method = if index % 7 == 6 {
            // A method that nobody knows.
            format!("X{}", random_text(3).to_uppercase())
        } else {
            methods[index % methods.len()].to_string()
        };
        let path = match index % 6 {
            0 => format!("/{token}"),
            1 => format!("/o/{token}"),
            2 => format!("/o/{token}/jobs/{}", index * 7),
            3 => format!("/api/{token}/x"),
            4 => format!("/api/v1/ping/{token}"),
            _ => format!("/static/{token}.js"),
        };
        let request = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).expect("method"))
            .uri(&path)
            .body(Body::empty())
            .expect("request");
        app.clone().oneshot(request).await.expect("response");
        tokens.push(token);
    }
    let (_, _, text) = scrape(&metrics::router(state), "GET", "/metrics", None).await;
    let series = samples(&text);
    assert!(series.len() < 2000, "{} series", series.len());
    for token in &tokens {
        assert!(!text.contains(token.as_str()), "{token} in:\n{text}");
    }
    let known_methods = [
        "GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "other",
    ];
    let mut routes = std::collections::BTreeSet::new();
    for line in series {
        for (name, value) in labels(line) {
            match name {
                "method" => assert!(known_methods.contains(&value), "{line}"),
                "route" => {
                    assert!(
                        value == "(no route)" || (value.starts_with('/') && !value.contains(' ')),
                        "{line}"
                    );
                    routes.insert(value);
                }
                "status" if line.starts_with("cronchk_http_requests_total") => {
                    assert!(value.len() == 3 && value.parse::<u16>().is_ok(), "{line}");
                }
                _ => {}
            }
        }
    }
    // Each route is a pattern of the router, not a path.
    assert!(routes.contains("(no route)"), "{routes:?}");
    assert!(routes.contains("/api/v1/ping/{key}"), "{routes:?}");
    assert!(routes.contains("/o/{slug}"), "{routes:?}");
}
