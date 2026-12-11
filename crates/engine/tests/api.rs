//! HTTP tests for the ping API and the health check.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use cronchk::config::Config;
use cronchk::keys;
use cronchk::server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

fn config(rate: u32) -> Config {
    Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
             rate_limit_per_second = {rate}\n"
        ),
        |_| None,
    )
    .expect("valid config")
}

/// The router, an organization and a live API key of it.
async fn app(pool: &PgPool, rate: u32) -> (Router, i64, String) {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization");
    let key = keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash) VALUES ($1, 'test', $2, $3)",
    )
    .bind(organization)
    .bind(&key.shown)
    .bind(&key.hash)
    .execute(pool)
    .await
    .expect("insert key");
    (
        router(AppState::new(
            pool.clone(),
            config(rate),
            cronchk_providers::Catalog::default(),
        )),
        organization,
        key.key,
    )
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn post(
    app: &Router,
    uri: &str,
    authorization: Option<&str>,
    body: impl Into<Body>,
) -> Answer {
    let mut request = Request::post(uri);
    if let Some(value) = authorization {
        request = request.header(header::AUTHORIZATION, value);
    }
    let response = app
        .clone()
        .oneshot(request.body(body.into()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Answer {
        status,
        headers,
        body,
    }
}

fn bearer(key: &str) -> String {
    format!("Bearer {key}")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_and_success(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let start = post(
        &app,
        "/api/v1/ping",
        Some(&bearer(&key)),
        json!({"job": "backup", "expected_duration": "15m", "run_id": "r1"}).to_string(),
    )
    .await;
    assert_eq!(start.status, StatusCode::ACCEPTED);
    assert_eq!(start.body["ok"], json!(true));
    assert_eq!(start.body["job"], json!("backup"));
    assert_eq!(start.body["run_id"], json!("r1"));
    assert_eq!(start.body["status"], json!("running"));
    let deadline = start.body["deadline"].as_str().expect("deadline");
    assert!(
        chrono::DateTime::parse_from_rfc3339(deadline).is_ok(),
        "{deadline}"
    );
    assert!(deadline.ends_with('Z'), "{deadline}");

    let success = post(
        &app,
        "/api/v1/ping",
        Some(&bearer(&key)),
        json!({"job": "backup", "event": "success", "run_id": "r1"}).to_string(),
    )
    .await;
    assert_eq!(success.status, StatusCode::ACCEPTED);
    assert_eq!(success.body["status"], json!("ok"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_key_can_be_in_the_path(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let answer = post(
        &app,
        &format!("/api/v1/ping/{key}"),
        None,
        json!({"job": "backup", "expected_duration": 60}).to_string(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn any_content_type_is_accepted(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let request = Request::post("/api/v1/ping")
        .header(header::AUTHORIZATION, bearer(&key))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(r#"{"job":"backup","expected_duration":60}"#))
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_400_for_a_body_that_is_not_valid(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let answer = post(&app, "/api/v1/ping", Some(&bearer(&key)), r#"{"job": 5}"#).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert_eq!(answer.body["ok"], json!(false));
    let error = answer.body["error"].as_str().expect("error");
    assert!(error.contains("job: must be a string"), "{error}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_400_for_an_unknown_engine_run_name(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let answer = post(
        &app,
        "/api/v1/ping",
        Some(&bearer(&key)),
        json!({"job": "backup", "event": "success", "run_id": "auto-77"}).to_string(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_401_without_a_valid_key(pool: PgPool) {
    let (app, organization, key) = app(&pool, 20).await;
    let body = json!({"job": "backup", "expected_duration": 60}).to_string();
    let unknown = keys::generate_key().key;
    let revoked = keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash, revoked_at)
         VALUES ($1, 'old', $2, $3, now())",
    )
    .bind(organization)
    .bind(&revoked.shown)
    .bind(&revoked.hash)
    .execute(&pool)
    .await
    .expect("insert key");
    for authorization in [
        None,
        Some("Bearer not-a-key".to_string()),
        Some(bearer(&unknown)),
        Some(bearer(&revoked.key)),
        Some(format!("Basic {key}")),
    ] {
        let answer = post(&app, "/api/v1/ping", authorization.as_deref(), body.clone()).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{authorization:?}");
        assert_eq!(answer.body["ok"], json!(false));
    }
    let path = post(&app, &format!("/api/v1/ping/{unknown}"), None, body).await;
    assert_eq!(path.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_key_is_checked_before_the_body(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let answer = post(&app, "/api/v1/ping", None, "not json").await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_413_for_a_body_larger_than_16_kb(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let body = json!({"job": "backup", "expected_duration": 60, "message": "m".repeat(17 * 1024)});
    let answer = post(&app, "/api/v1/ping", Some(&bearer(&key)), body.to_string()).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(answer.body["ok"], json!(false));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn status_429_above_the_rate_limit(pool: PgPool) {
    let (app, _, key) = app(&pool, 2).await;
    let body = json!({"job": "backup", "expected_duration": 60}).to_string();
    for _ in 0..2 {
        let answer = post(&app, "/api/v1/ping", Some(&bearer(&key)), body.clone()).await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
    }
    let answer = post(&app, "/api/v1/ping", Some(&bearer(&key)), body).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(answer.headers[header::RETRY_AFTER], "1");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_ping_records_the_use_of_the_key(pool: PgPool) {
    let (app, _, key) = app(&pool, 20).await;
    let answer = post(
        &app,
        "/api/v1/ping",
        Some(&bearer(&key)),
        json!({"job": "backup", "expected_duration": 60}).to_string(),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    // A background task records the use. Wait for it, at most 2 seconds.
    let mut used = false;
    for _ in 0..40 {
        used = sqlx::query_scalar("SELECT last_used_at IS NOT NULL FROM api_keys")
            .fetch_one(&pool)
            .await
            .expect("read key");
        if used {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(used);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn get_is_not_allowed_on_the_ping_route(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let request = Request::get("/api/v1/ping")
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn healthz_answers_ok(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let request = Request::get("/healthz")
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(&body[..], b"ok\n");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_path_that_does_not_decode_gives_a_json_401(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let answer = post(&app, "/api/v1/ping/%FF", None, "{}").await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    assert_eq!(answer.body["ok"], json!(false));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn random_keys_reach_the_lookup_limit_but_a_cached_key_still_works(pool: PgPool) {
    let (app, _, key) = app(&pool, 1_000).await;
    let body = json!({"job": "backup", "expected_duration": 60}).to_string();
    // The first ping puts the real key in the cache.
    let first = post(&app, "/api/v1/ping", Some(&bearer(&key)), body.clone()).await;
    assert_eq!(first.status, StatusCode::ACCEPTED);
    let mut limited = false;
    for _ in 0..80 {
        let random = keys::generate_key().key;
        let answer = post(&app, "/api/v1/ping", Some(&bearer(&random)), body.clone()).await;
        if answer.status == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
    }
    assert!(limited, "random keys must reach the lookup limit");
    let again = post(&app, "/api/v1/ping", Some(&bearer(&key)), body).await;
    assert_eq!(again.status, StatusCode::ACCEPTED);
}

/// Send a ping from a client IP address (the TCP peer of the connection).
async fn post_from(app: &Router, peer: &str, key: &str, body: &str) -> StatusCode {
    let mut request = Request::post("/api/v1/ping")
        .header(header::AUTHORIZATION, bearer(key))
        .body(Body::from(body.to_string()))
        .expect("request");
    let address: std::net::SocketAddr = format!("{peer}:4000").parse().expect("address");
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(address));
    app.clone()
        .oneshot(request)
        .await
        .expect("response")
        .status()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_client_address_has_its_own_lookup_limit(pool: PgPool) {
    let (app, organization, _) = app(&pool, 1_000).await;
    let second = keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash) VALUES ($1, 'b', $2, $3)",
    )
    .bind(organization)
    .bind(&second.shown)
    .bind(&second.hash)
    .execute(&pool)
    .await
    .expect("insert key");
    let body = json!({"job": "backup", "expected_duration": 60}).to_string();
    let mut limited = false;
    for _ in 0..80 {
        let random = keys::generate_key().key;
        if post_from(&app, "198.51.100.1", &random, &body).await == StatusCode::TOO_MANY_REQUESTS {
            limited = true;
            break;
        }
    }
    assert!(limited, "the first client must reach its lookup limit");
    // A key that is not in the cache still works from another client.
    assert_eq!(
        post_from(&app, "203.0.113.7", &second.key, &body).await,
        StatusCode::ACCEPTED
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_wrong_method_gets_a_json_405(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let request = Request::get("/api/v1/ping")
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body: Value = serde_json::from_slice(&bytes).expect("JSON body");
    assert_eq!(body["ok"], json!(false));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_unknown_api_path_gets_a_json_404(pool: PgPool) {
    let (app, _, _) = app(&pool, 20).await;
    let answer = post(&app, "/api/v1/pings", None, "{}").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(answer.body["ok"], json!(false));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_cached_key_of_a_deleted_organization_gets_401(pool: PgPool) {
    let (app, organization, key) = app(&pool, 20).await;
    let authorization = format!("Bearer {key}");
    let ping = || {
        post(
            &app,
            "/api/v1/ping",
            Some(&authorization),
            r#"{"job":"backup","expected_duration":"10m"}"#,
        )
    };
    // The first ping puts the key in the cache of the instance.
    assert_eq!(ping().await.status, StatusCode::ACCEPTED);
    // An operator deletes the organization in another process.
    assert!(
        cronchk::orgs::delete_organization(&pool, organization)
            .await
            .expect("delete")
    );
    // The key is still in the cache: the ping finds no organization, and
    // gets 401, not 500.
    let answer = ping().await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{:?}", answer.body);
    // The cache forgot the key: the next ping reads it from the database.
    assert_eq!(ping().await.status, StatusCode::UNAUTHORIZED);
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .expect("count jobs");
    assert_eq!(jobs, 0);
}
