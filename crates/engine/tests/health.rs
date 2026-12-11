//! HTTP tests for the health endpoints: `/livez`, `/readyz` and `/healthz`.

use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use cronchk::config::Config;
use cronchk::server::{AppState, router};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

/// The state for a pool.
fn state(pool: PgPool) -> AppState {
    let config = Config::from_toml(
        "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n",
        |_| None,
    )
    .expect("valid config");
    AppState::new(pool, config, cronchk_providers::Catalog::default())
}

/// A free TCP port on the local machine: nothing listens on it.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("address").port()
}

/// A pool to a database that does not answer: nothing listens on its port.
fn dead_pool() -> PgPool {
    PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(500))
        .connect_lazy(&format!(
            "postgres://cronchk@127.0.0.1:{}/cronchk",
            closed_port()
        ))
        .expect("lazy pool")
}

struct Answer {
    status: StatusCode,
    content_type: String,
    body: String,
}

async fn send(app: &Router, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    Answer {
        status,
        content_type,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

#[tokio::test]
async fn livez_answers_ok_when_the_database_does_not_answer() {
    let app = router(state(dead_pool()));
    let answer = send(&app, "GET", "/livez", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body, "ok\n");
    assert!(answer.content_type.starts_with("text/plain"));
}

#[tokio::test]
async fn livez_does_not_read_the_session_cookie() {
    // A session cookie makes the webapp read the database. The health
    // endpoints do not use sessions.
    let app = router(state(dead_pool()));
    let answer = send(&app, "GET", "/livez", &[("cookie", "cronchk_session=abc")]).await;
    assert_eq!(answer.status, StatusCode::OK);
    let answer = send(&app, "GET", "/readyz", &[("cookie", "cronchk_session=abc")]).await;
    assert_eq!(answer.body, "not ready: database\n");
}

#[tokio::test]
async fn readyz_and_healthz_are_not_ready_when_the_database_does_not_answer() {
    let app = router(state(dead_pool()));
    for path in ["/readyz", "/healthz"] {
        let answer = send(&app, "GET", path, &[]).await;
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(answer.body, "not ready: database\n", "{path}");
        assert!(answer.content_type.starts_with("text/plain"), "{path}");
    }
}

/// A pool to a server that accepts connections and never answers. The pool
/// waits 30 s for a connection. Abort the task at the end of the test.
async fn silent_pool() -> (PgPool, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    let silent = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            open.push(stream);
        }
    });
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(30))
        .connect_lazy(&format!("postgres://cronchk@127.0.0.1:{port}/cronchk"))
        .expect("lazy pool");
    (pool, silent)
}

#[tokio::test]
async fn readyz_has_its_own_time_limit() {
    // The readiness check stops after 2 s, not after the 30 s of the pool.
    let (pool, silent) = silent_pool().await;
    let app = router(state(pool));
    let started = Instant::now();
    let answer = send(&app, "GET", "/readyz", &[]).await;
    let elapsed = started.elapsed();
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body, "not ready: database\n");
    assert!(elapsed >= cronchk::health::READY_TIMEOUT, "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    silent.abort();
}

#[tokio::test]
async fn a_check_saves_its_result_when_its_request_goes_away() {
    let (pool, silent) = silent_pool().await;
    let app = router(state(pool));
    // A probe that stops waiting after 0.5 s. Its check goes on to the end
    // (2 s after its start) and saves the result.
    let probe = tokio::time::timeout(
        Duration::from_millis(500),
        send(&app, "GET", "/readyz", &[]),
    )
    .await;
    assert!(probe.is_err(), "the probe stopped early");
    tokio::time::sleep(Duration::from_secs(1)).await;
    // This request waits for the end of the first check and gets its result.
    // It does not start a new check of 2 s.
    let started = Instant::now();
    let answer = send(&app, "GET", "/readyz", &[]).await;
    let elapsed = started.elapsed();
    assert_eq!(answer.body, "not ready: database\n");
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
    silent.abort();
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn readyz_is_ready_with_a_database_and_not_ready_after_the_stop(pool: PgPool) {
    let state = state(pool);
    let app = router(state.clone());
    for path in ["/readyz", "/healthz", "/livez"] {
        let answer = send(&app, "GET", path, &[]).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.body, "ok\n", "{path}");
    }

    state.health.set_stopping();
    for path in ["/readyz", "/healthz"] {
        let answer = send(&app, "GET", path, &[]).await;
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(answer.body, "not ready: stopping\n", "{path}");
    }
    // The process still answers.
    let answer = send(&app, "GET", "/livez", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn readyz_keeps_the_result_of_a_check_for_one_second(pool: PgPool) {
    let app = router(state(pool.clone()));
    let answer = send(&app, "GET", "/readyz", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    // A closed pool fails each query. A request in the cache time gets the
    // last result with no query.
    pool.close().await;
    let answer = send(&app, "GET", "/healthz", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    tokio::time::sleep(cronchk::health::READY_CACHE).await;
    let answer = send(&app, "GET", "/readyz", &[]).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body, "not ready: database\n");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn head_works_on_the_health_paths(pool: PgPool) {
    let live = state(pool);
    let app = router(live.clone());
    for path in cronchk::health::PATHS {
        let answer = send(&app, "HEAD", path, &[]).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.body, "", "{path}");
    }
    live.health.set_stopping();
    let answer = send(&app, "HEAD", "/readyz", &[]).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body, "");

    let app = router(state(dead_pool()));
    let answer = send(&app, "HEAD", "/livez", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    for path in ["/readyz", "/healthz"] {
        let answer = send(&app, "HEAD", path, &[]).await;
        assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert_eq!(answer.body, "", "{path}");
    }
}

#[tokio::test]
async fn a_wrong_method_on_a_health_path_gets_plain_text() {
    let app = router(state(dead_pool()));
    for path in cronchk::health::PATHS {
        for headers in [&[][..], &[("sec-fetch-site", "cross-site")][..]] {
            let answer = send(&app, "POST", path, headers).await;
            assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
            assert_eq!(answer.body, "method not allowed", "{path}");
        }
    }
}
