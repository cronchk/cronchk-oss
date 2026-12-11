//! Tests for the limits for each organization (security F03): the status
//! and the error text of each limit, and requests at the same time that
//! must not pass a limit together.

mod common;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{capture_logs, sign_up, state_with_providers};
use cronchk::config::Config;
use cronchk::keys;
use cronchk::limits::Limits;
use cronchk::logs::LogFormat;
use cronchk::ping::parse_ping;
use cronchk::runs::{self, StoreError};
use cronchk::server::{AppState, router};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;

/// A Telegram provider that the tests never call.
const TELEGRAM: &str =
    "[providers.telegram]\nbot_token = \"123456:test-token\"\napi_url = \"http://127.0.0.1:9\"\n";

async fn organization(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $1) RETURNING id")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("insert organization")
}

/// A live API key of the organization.
async fn api_key(pool: &PgPool, organization: i64) -> String {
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
    key.key
}

/// The router with the settings in `extra`, an organization "acme" and a
/// key of it.
async fn api(pool: &PgPool, extra: &str) -> (Router, i64, String) {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n{extra}"
        ),
        |_| None,
    )
    .expect("valid config");
    let organization = organization(pool, "acme").await;
    let key = api_key(pool, organization).await;
    let app = router(AppState::new(
        pool.clone(),
        config,
        cronchk_providers::Catalog::default(),
    ));
    (app, organization, key)
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
}

async fn ping(app: &Router, key: &str, body: Value) -> Answer {
    let request = Request::post("/api/v1/ping")
        .header(header::AUTHORIZATION, format!("Bearer {key}"))
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    Answer {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

fn parsed(body: Value) -> cronchk::ping::Ping {
    parse_ping(body.to_string().as_bytes()).expect("ping")
}

// ------------------------------------------------------------------- Jobs

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_ping_for_a_new_job_above_the_job_limit_gets_429(pool: PgPool) {
    let (app, _, key) = api(&pool, "max_jobs_per_organization = 2\n").await;
    for job in ["a", "b"] {
        let answer = ping(&app, &key, json!({"job": job, "expected_duration": 60})).await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
    }
    // Each event of a new job counts: a start, a success and a fail.
    for event in ["start", "success", "fail"] {
        let body = json!({"job": "c", "event": event, "expected_duration": 60});
        let answer = ping(&app, &key, body).await;
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS, "{event}");
        assert_eq!(answer.body["ok"], json!(false));
        assert_eq!(
            answer.body["error"],
            "the organization has 2 jobs, the limit of this install. Delete a job that you do \
             not use, or ask the operator to raise max_jobs_per_organization"
        );
        assert_eq!(answer.headers[header::RETRY_AFTER], "60");
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM jobs").await, 2);
    // The jobs that exist still take pings.
    let answer = ping(&app, &key, json!({"job": "a", "event": "success"})).await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    // After a delete, a new job fits.
    sqlx::query("DELETE FROM jobs WHERE name = 'a'")
        .execute(&pool)
        .await
        .expect("delete job");
    let answer = ping(&app, &key, json!({"job": "c", "event": "success"})).await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_job_limit_is_for_each_organization(pool: PgPool) {
    let (app, _, key) = api(&pool, "max_jobs_per_organization = 1\n").await;
    let other = organization(&pool, "other").await;
    let other_key = api_key(&pool, other).await;
    for key in [&key, &other_key] {
        let answer = ping(&app, key, json!({"job": "backup", "expected_duration": 60})).await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
    }
    let answer = ping(
        &app,
        &key,
        json!({"job": "report", "expected_duration": 60}),
    )
    .await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn pings_at_the_same_time_cannot_pass_the_job_limit(pool: PgPool) {
    let organization = organization(&pool, "acme").await;
    let limits = Limits {
        jobs_per_organization: 3,
        ..Limits::default()
    };
    let tasks: Vec<_> = (0..10)
        .map(|n| {
            let pool = pool.clone();
            let ping = parsed(json!({"job": format!("job-{n}"), "expected_duration": 60}));
            tokio::spawn(
                async move { runs::record_ping(&pool, organization, &ping, &limits).await },
            )
        })
        .collect();
    let (mut accepted, mut refused) = (0, 0);
    for task in tasks {
        match task.await.expect("task") {
            Ok(_) => accepted += 1,
            Err(StoreError::TooManyJobs { limit: 3 }) => refused += 1,
            Err(error) => panic!("unexpected error: {error}"),
        }
    }
    assert_eq!((accepted, refused), (3, 7));
    assert_eq!(count(&pool, "SELECT count(*) FROM jobs").await, 3);
}

// -------------------------------------------------------------- Open runs

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_start_above_the_open_run_limit_gets_429(pool: PgPool) {
    let (app, _, key) = api(&pool, "max_open_runs_per_job = 2\n").await;
    for run_id in ["r1", "r2"] {
        let answer = ping(
            &app,
            &key,
            json!({"job": "backup", "expected_duration": 60, "run_id": run_id}),
        )
        .await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
    }
    let start = json!({"job": "backup", "expected_duration": 60, "run_id": "r3"});
    let answer = ping(&app, &key, start.clone()).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        answer.body["error"],
        "the job has 2 open runs, the limit of this install. Send a success or a fail for its \
         runs, or remove them on the job page"
    );
    assert_eq!(answer.headers[header::RETRY_AFTER], "60");
    assert_eq!(count(&pool, "SELECT count(*) FROM runs").await, 2);
    // A start of a known run changes nothing, and a fail of an unknown run
    // makes a closed run: both still work.
    let again = json!({"job": "backup", "expected_duration": 60, "run_id": "r1"});
    assert_eq!(ping(&app, &key, again).await.status, StatusCode::ACCEPTED);
    let fail = json!({"job": "backup", "event": "fail", "run_id": "x1"});
    assert_eq!(ping(&app, &key, fail).await.status, StatusCode::ACCEPTED);
    // Another job has its own limit.
    let other = json!({"job": "report", "expected_duration": 60});
    assert_eq!(ping(&app, &key, other).await.status, StatusCode::ACCEPTED);
    // A success closes the open runs: then a start works.
    let success = json!({"job": "backup", "event": "success"});
    assert_eq!(ping(&app, &key, success).await.status, StatusCode::ACCEPTED);
    assert_eq!(ping(&app, &key, start).await.status, StatusCode::ACCEPTED);
}

// -------------------------------------------------------------- Rate limit

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_rate_limit_applies_to_all_keys_of_an_organization_together(pool: PgPool) {
    let (logs, _guard) = capture_logs(LogFormat::Json, "info");
    let (app, organization, first) = api(&pool, "rate_limit_per_second = 2\n").await;
    let second = api_key(&pool, organization).await;
    let other = organization_key(&pool).await;
    let body = || json!({"job": "backup", "expected_duration": 60});
    assert_eq!(
        ping(&app, &first, body()).await.status,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        ping(&app, &second, body()).await.status,
        StatusCode::ACCEPTED
    );
    // Each key has one more ping in its own limit, but the organization has
    // none.
    for key in [&first, &second] {
        let answer = ping(&app, key, body()).await;
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            answer.body["error"],
            "too many requests for the organization of this API key (all its keys together): \
             wait and send the ping again"
        );
        assert_eq!(answer.headers[header::RETRY_AFTER], "1");
    }
    // Another organization has its own limit.
    assert_eq!(
        ping(&app, &other, body()).await.status,
        StatusCode::ACCEPTED
    );
    let text = logs.text();
    let events: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["event"] == "api_rate_limited")
        .collect();
    // One line each minute for each organization.
    assert_eq!(events.len(), 1, "{text}");
    assert_eq!(events[0]["reason"], "organization");
    assert_eq!(events[0]["organization_id"], organization);
    assert_eq!(events[0]["target"], "security");
}

/// A key of a second organization "other".
async fn organization_key(pool: &PgPool) -> String {
    let other = organization(pool, "other").await;
    api_key(pool, other).await
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_key_above_its_own_limit_gets_the_key_error(pool: PgPool) {
    let (app, organization, first) = api(&pool, "rate_limit_per_second = 2\n").await;
    let second = api_key(&pool, organization).await;
    let body = || json!({"job": "backup", "expected_duration": 60});
    // The first key uses its two tokens and the two of the organization:
    // the limit of the key answers first.
    for _ in 0..2 {
        assert_eq!(
            ping(&app, &first, body()).await.status,
            StatusCode::ACCEPTED
        );
    }
    let answer = ping(&app, &first, body()).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        answer.body["error"],
        "too many requests for this API key: wait and send the ping again"
    );
    // The organization is at its limit too.
    let answer = ping(&app, &second, body()).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
}

// --------------------------------------------------------------- Channels

/// A channel form with the two checkboxes on.
fn channel_form<'a>(name: &'a str, receivers: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("name", name),
        ("provider", "telegram"),
        ("receivers", receivers),
        ("is_default", "on"),
        ("enabled", "on"),
    ]
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_channel_create_above_the_channel_limit_gets_a_form_error(pool: PgPool) {
    let (logs, _guard) = capture_logs(LogFormat::Json, "info");
    let state = state_with_providers(
        &pool,
        &format!("max_channels_per_organization = 2\n{TELEGRAM}"),
    );
    let app = router(state);
    let owner = sign_up(&app, "owner@example.com", "Acme").await;
    for (name, receiver) in [("Ops", "@ops_alerts"), ("Dev", "@dev_alerts")] {
        let answer = owner
            .post(&app, "/o/acme/channels", &channel_form(name, receiver))
            .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    }
    let answer = owner
        .post(
            &app,
            "/o/acme/channels",
            &channel_form("Night", "@night_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer.body.contains(
            "The organization has 2 channels, the limit of this install. Delete a channel that \
             you do not use."
        ),
        "{}",
        answer.body
    );
    // The form keeps the values, and nothing is written.
    assert!(answer.body.contains("Night"));
    assert_eq!(count(&pool, "SELECT count(*) FROM channels").await, 2);
    let event = logs
        .text()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["event"] == "organization_limit_reached")
        .expect("limit event");
    assert_eq!(event["limit"], "channels");
    assert_eq!(event["max"], 2);
    assert!(event["request_id"].is_string(), "{event}");
    // A change of a channel is not a create: it still works.
    let id: i64 = sqlx::query_scalar("SELECT id FROM channels WHERE name = 'Ops'")
        .fetch_one(&pool)
        .await
        .expect("channel");
    let answer = owner
        .post(
            &app,
            &format!("/o/acme/channels/{id}"),
            &channel_form("Ops", "@ops_alerts\n@more_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    // After a delete, a new channel fits.
    let answer = owner
        .post(&app, &format!("/o/acme/channels/{id}/delete"), &[])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let answer = owner
        .post(
            &app,
            "/o/acme/channels",
            &channel_form("Night", "@night_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_channel_limit_text_is_in_portuguese_too(pool: PgPool) {
    let state = state_with_providers(
        &pool,
        &format!("max_channels_per_organization = 1\n{TELEGRAM}"),
    );
    let app = router(state);
    let owner = common::sign_up_in(&app, "owner@example.com", "Acme", "pt-BR").await;
    let answer = owner
        .post(
            &app,
            "/o/acme/channels",
            &channel_form("Ops", "@ops_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let answer = owner
        .post(
            &app,
            "/o/acme/channels",
            &channel_form("Dev", "@dev_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer
            .body
            .contains("A organização já tem 1 canal, o limite desta instalação."),
        "{}",
        answer.body
    );
}

// ------------------------------------------------------------- Deliveries

/// A default channel of the organization with these receivers.
async fn channel(pool: &PgPool, organization: i64, name: &str, receivers: &[&str]) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, $2, 'telegram', $3) RETURNING id",
    )
    .bind(organization)
    .bind(name)
    .bind(receivers)
    .fetch_one(pool)
    .await
    .expect("insert channel")
}

/// The number of deliveries and the `delivery_limited` flag of each alert,
/// in alert order.
async fn alerts(pool: &PgPool) -> Vec<(i64, bool)> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM deliveries d WHERE d.alert_id = a.id), a.delivery_limited
         FROM alerts a ORDER BY a.id",
    )
    .fetch_all(pool)
    .await
    .expect("alerts")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_alert_above_the_daily_delivery_limit_writes_no_delivery(pool: PgPool) {
    let (logs, _guard) = capture_logs(LogFormat::Json, "info");
    let organization = organization(&pool, "acme").await;
    channel(&pool, organization, "ops", &["@ops_alerts", "@dev_alerts"]).await;
    let limits = Limits {
        deliveries_per_organization_per_day: 3,
        ..Limits::default()
    };
    let fail = |job: &str| parsed(json!({"job": job, "event": "fail"}));
    runs::record_ping(&pool, organization, &fail("one"), &limits)
        .await
        .expect("ping");
    assert_eq!(alerts(&pool).await, [(2, false)]);
    // Deliveries that the receiver rules refused count too: they are rows.
    sqlx::query(
        "UPDATE deliveries SET status = 'failed', last_error = 'the receiver is not confirmed'",
    )
    .execute(&pool)
    .await
    .expect("refuse");
    // 2 + 2 is more than 3: the alert writes no delivery at all.
    runs::record_ping(&pool, organization, &fail("two"), &limits)
        .await
        .expect("ping");
    assert_eq!(alerts(&pool).await, [(2, false), (0, true)]);
    // A Late alarm of the checker obeys the limit too.
    let start = parsed(json!({"job": "three", "expected_duration": 60, "run_id": "r1"}));
    runs::record_ping(&pool, organization, &start, &limits)
        .await
        .expect("ping");
    sqlx::query(
        "UPDATE runs SET deadline = clock_timestamp() - interval '1 second' WHERE run_id = 'r1'",
    )
    .execute(&pool)
    .await
    .expect("make the run due");
    let report = cronchk::checker::run_cycle(&pool, 10, &limits)
        .await
        .expect("checker cycle");
    assert_eq!(report.alarms, 1);
    assert_eq!(alerts(&pool).await, [(2, false), (0, true), (0, true)]);
    // The run itself changed as usual.
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM runs WHERE state = 'late' AND alarm_count = 1"
        )
        .await,
        1
    );
    // Deliveries older than 24 hours do not count.
    sqlx::query("UPDATE deliveries SET created_at = created_at - interval '25 hours'")
        .execute(&pool)
        .await
        .expect("age deliveries");
    runs::record_ping(&pool, organization, &fail("four"), &limits)
        .await
        .expect("ping");
    assert_eq!(
        alerts(&pool).await,
        [(2, false), (0, true), (0, true), (2, false)]
    );
    // One warning for the two stopped alerts: at most one each hour.
    let text = logs.text();
    let events: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["event"] == "organization_limit_reached")
        .collect();
    assert_eq!(events.len(), 1, "{text}");
    assert_eq!(events[0]["level"], "WARN");
    assert_eq!(events[0]["target"], "security");
    assert_eq!(events[0]["limit"], "deliveries_per_day");
    assert_eq!(events[0]["organization_id"], organization);
    assert_eq!(events[0]["max"], 3);
    assert!(!text.contains("ops_alerts"), "{text}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn alerts_at_the_same_time_cannot_pass_the_delivery_limit(pool: PgPool) {
    let organization = organization(&pool, "acme").await;
    channel(&pool, organization, "ops", &["@ops_alerts"]).await;
    let limits = Limits {
        deliveries_per_organization_per_day: 5,
        ..Limits::default()
    };
    // Make the jobs first: a new job takes the job-create lock, which would
    // put the pings in sequence.
    for n in 0..10 {
        let start = parsed(json!({"job": format!("job-{n}"), "expected_duration": 60}));
        runs::record_ping(&pool, organization, &start, &limits)
            .await
            .expect("start");
    }
    let tasks: Vec<_> = (0..10)
        .map(|n| {
            let pool = pool.clone();
            let fail = parsed(json!({"job": format!("job-{n}"), "event": "fail"}));
            tokio::spawn(
                async move { runs::record_ping(&pool, organization, &fail, &limits).await },
            )
        })
        .collect();
    for task in tasks {
        task.await.expect("task").expect("fail ping");
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM deliveries").await, 5);
    assert_eq!(
        count(&pool, "SELECT count(*) FROM alerts WHERE delivery_limited").await,
        5
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_webapp_shows_the_delivery_limit(pool: PgPool) {
    let (logs, _guard) = capture_logs(LogFormat::Json, "info");
    let state = state_with_providers(
        &pool,
        &format!("max_deliveries_per_organization_per_day = 1\n{TELEGRAM}"),
    );
    let limits = state.config.limits;
    let app = router(state);
    let owner = sign_up(&app, "owner@example.com", "Acme").await;
    let answer = owner
        .post(
            &app,
            "/o/acme/channels",
            &channel_form("Ops", "@ops_alerts\n@dev_alerts"),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    let id: i64 = sqlx::query_scalar("SELECT id FROM channels")
        .fetch_one(&pool)
        .await
        .expect("channel");
    // Two receivers are more than the limit of 1: the test cannot go, and
    // writes nothing.
    let answer = owner
        .post(&app, &format!("/o/acme/channels/{id}/test"), &[])
        .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer.body.contains(
            "This test would pass the daily delivery limit of the organization: 1 delivery in \
             24 hours. The test cannot go. Try again later."
        ),
        "{}",
        answer.body
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM alerts").await, 0);
    // A job alert stays in the alert log, with the reason.
    let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(&pool)
        .await
        .expect("organization");
    let fail = parsed(json!({"job": "backup", "event": "fail"}));
    runs::record_ping(&pool, organization, &fail, &limits)
        .await
        .expect("ping");
    let page = owner.get(&app, "/o/acme/alerts").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("Not sent: the organization reached its daily delivery limit"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("No channel"));
    // Two events: the test send (from the web handler: the test alert does
    // not stay) and the job alert, with its id.
    let events: Vec<Value> = logs
        .text()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["event"] == "organization_limit_reached")
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["limit"], "deliveries_per_day");
    assert!(events[0]["actor_id"].is_number(), "{}", events[0]);
    assert!(events[0]["alert_id"].is_null(), "{}", events[0]);
    assert_eq!(events[1]["limit"], "deliveries_per_day");
    let alert_id: i64 = sqlx::query_scalar("SELECT id FROM alerts")
        .fetch_one(&pool)
        .await
        .expect("alert");
    assert_eq!(events[1]["alert_id"], alert_id);
}

/// The value of a metric line `<series> <value>` in the metrics text.
fn metric_value(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn limit_answers_have_their_own_ping_outcomes(pool: PgPool) {
    let config = |extra: &str| {
        Config::from_toml(
            &format!(
                "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n{extra}"
            ),
            |_| None,
        )
        .expect("valid config")
    };
    let organization = organization(&pool, "acme").await;
    let first = api_key(&pool, organization).await;
    let second = api_key(&pool, organization).await;
    let series = |outcome: &str| {
        format!("cronchk_ping_requests_total{{outcome=\"{outcome}\",auth=\"header\"}}")
    };

    // The job limit: limit_reached.
    let state = AppState::new(
        pool.clone(),
        config("max_jobs_per_organization = 1\n"),
        cronchk_providers::Catalog::default(),
    );
    let app = router(state.clone());
    let start = |job: &str| json!({"job": job, "expected_duration": 60});
    assert_eq!(
        ping(&app, &first, start("a")).await.status,
        StatusCode::ACCEPTED
    );
    let answer = ping(&app, &first, start("b")).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    let text = state.metrics.encode();
    assert_eq!(
        metric_value(&text, &series("limit_reached")),
        Some(1.0),
        "{text}"
    );
    assert_eq!(
        metric_value(&text, &series("organization_rate_limited")),
        Some(0.0)
    );
    assert_eq!(metric_value(&text, &series("rate_limited")), Some(0.0));

    // The rate limit of the organization: organization_rate_limited.
    let state = AppState::new(
        pool.clone(),
        config("rate_limit_per_second = 1\n"),
        cronchk_providers::Catalog::default(),
    );
    let app = router(state.clone());
    assert_eq!(
        ping(&app, &first, start("a")).await.status,
        StatusCode::ACCEPTED
    );
    // The second key has its own key limit, but the organization has none.
    let answer = ping(&app, &second, start("a")).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    let text = state.metrics.encode();
    assert_eq!(
        metric_value(&text, &series("organization_rate_limited")),
        Some(1.0),
        "{text}"
    );
    assert_eq!(metric_value(&text, &series("rate_limited")), Some(0.0));
}
