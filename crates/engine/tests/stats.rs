//! Tests for the install stats (O4): the stats query, the install gauges of
//! the metrics listener, the text of `cronchk status`, and the provider
//! re-check.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::capture_logs;
use cronchk::config::Config;
use cronchk::dispatcher::check_providers;
use cronchk::logs::LogFormat;
use cronchk::provider_status::{CheckResult, ProviderStatus};
use cronchk::server::AppState;
use cronchk::stats;
use serde_json::{Value, json};
use sqlx::PgPool;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TELEGRAM_TOKEN: &str = "123456:test-token";

async fn organization(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("organization")
}

async fn ping(pool: &PgPool, organization: i64, body: Value) {
    let ping = cronchk::ping::parse_ping(body.to_string().as_bytes()).expect("valid ping");
    cronchk::runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping");
}

async fn run(pool: &PgPool, run_id: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM runs WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run")
}

async fn execute(pool: &PgPool, sql: &str, id: i64) {
    sqlx::query(sql)
        .bind(id)
        .execute(pool)
        .await
        .expect("update");
}

/// About `expected` seconds (the test takes some time too).
fn about(value: f64, expected: f64) -> bool {
    value >= expected && value < expected + 10.0
}

/// An install with:
/// - a Running run 120 s after its deadline, and a Running run before it;
/// - an open Late run whose repeat alarm was due 30 s ago;
/// - a Failed alert with two pending Telegram deliveries: one made 250 s
///   ago and due 60 s ago, one with a lease (in flight) due 500 s ago;
/// - a pending email delivery that waits for its retry.
async fn install(pool: &PgPool) -> i64 {
    let organization = organization(pool).await;
    for run_id in ["due", "early"] {
        ping(
            pool,
            organization,
            json!({"job": format!("job-{run_id}"), "expected_duration": 600, "run_id": run_id}),
        )
        .await;
    }
    let due = run(pool, "due").await;
    execute(
        pool,
        "UPDATE runs SET deadline = now() - interval '120 seconds' WHERE id = $1",
        due,
    )
    .await;
    ping(
        pool,
        organization,
        json!({"job": "job-late", "expected_duration": 60, "run_id": "late"}),
    )
    .await;
    let late = run(pool, "late").await;
    execute(
        pool,
        "UPDATE runs SET state = 'late', deadline = now() - interval '1 hour',
                         alarm_count = 1, last_alarm_at = now() - interval '90 seconds',
                         next_alarm_at = now() - interval '30 seconds'
         WHERE id = $1",
        late,
    )
    .await;
    for (name, provider, receiver) in [
        ("Ops", "telegram", "{1,2}"),
        ("Mail", "email", "{ops@example.com}"),
    ] {
        sqlx::query(
            "INSERT INTO channels (organization_id, name, provider, receivers)
             VALUES ($1, $2, $3, $4::text[])",
        )
        .bind(organization)
        .bind(name)
        .bind(provider)
        .bind(receiver)
        .execute(pool)
        .await
        .expect("channel");
    }
    ping(
        pool,
        organization,
        json!({"job": "job-fail", "event": "fail", "run_id": "f1"}),
    )
    .await;
    sqlx::query(
        "UPDATE deliveries SET created_at = now() - interval '250 seconds',
                               next_attempt_at = now() - interval '60 seconds'
         WHERE provider = 'telegram' AND receiver = '1'",
    )
    .execute(pool)
    .await
    .expect("due delivery");
    sqlx::query(
        "UPDATE deliveries SET next_attempt_at = now() - interval '500 seconds', attempts = 1,
                               lease_until = now() + interval '3 minutes'
         WHERE provider = 'telegram' AND receiver = '2'",
    )
    .execute(pool)
    .await
    .expect("leased delivery");
    sqlx::query(
        "UPDATE deliveries SET next_attempt_at = now() + interval '5 minutes', attempts = 1,
                               last_error = 'HTTP 502'
         WHERE provider = 'email'",
    )
    .execute(pool)
    .await
    .expect("retry delivery");
    organization
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_empty_install_has_no_queue_and_no_lag(pool: PgPool) {
    let stats = stats::read(&pool).await.expect("stats");
    assert_eq!((stats.due_deadline, stats.due_repeat), (0, 0));
    assert_eq!(
        (stats.deadline_lag_seconds, stats.repeat_lag_seconds),
        (0.0, 0.0)
    );
    assert_eq!((stats.open_running, stats.open_late), (0, 0));
    assert!(stats.providers.is_empty());
    assert_eq!(stats.dispatcher_lag_seconds, 0.0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_stats_give_the_due_runs_the_lags_and_the_queues(pool: PgPool) {
    install(&pool).await;
    let stats = stats::read(&pool).await.expect("stats");
    assert_eq!(stats.due_deadline, 1, "only the run after its deadline");
    assert_eq!(stats.due_repeat, 1);
    assert!(about(stats.deadline_lag_seconds, 120.0), "{stats:?}");
    assert!(about(stats.repeat_lag_seconds, 30.0), "{stats:?}");
    // job-due, job-early (running), job-late (late). The failed run is closed.
    assert_eq!((stats.open_running, stats.open_late), (2, 1));
    let telegram = &stats
        .providers
        .iter()
        .find(|q| q.provider == "telegram")
        .expect("telegram");
    assert_eq!(telegram.pending, 2);
    assert!(about(telegram.oldest_age_seconds, 250.0), "{stats:?}");
    let email = &stats
        .providers
        .iter()
        .find(|q| q.provider == "email")
        .expect("email");
    assert_eq!(email.pending, 1);
    // The leased delivery and the delivery that waits for its retry do not
    // count: the oldest due delivery with no lease waits 60 s.
    assert!(about(stats.dispatcher_lag_seconds, 60.0), "{stats:?}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_status_text_has_a_line_for_each_golden_signal(pool: PgPool) {
    install(&pool).await;
    let (stats, last_hour) = stats::read_status(&pool).await.expect("stats");
    assert_eq!(last_hour.unrouted_alerts, 0);
    assert_eq!(last_hour.retrying, 1);
    let text = stats::render(&stats, &last_hour);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with(&format!("cronchk {}: install status at ", cronchk::VERSION)));
    assert!(lines[0].ends_with("Z (database clock)"));
    for (place, signal) in [
        (1, "Checker     latency     lag: 2 min"),
        (
            2,
            "            traffic     alerts in the last hour: 0 late, 1 failed, 0 recovered, 0 test",
        ),
        (
            3,
            "            errors      alerts with no channel in the last hour: 0",
        ),
        (
            4,
            "            saturation  due runs: 1 (deadline), 1 (repeat)",
        ),
        (5, "Runs        open: 2 running, 1 late"),
        (6, "Dispatcher  latency     lag: 1 min"),
        (
            7,
            "            traffic     deliveries of the alerts of the last hour: 0 sent, 3 pending, 0 failed",
        ),
        (
            8,
            "            errors      failed: 0, pending after an error: 1",
        ),
        (
            9,
            "            saturation  provider   pending   oldest pending",
        ),
    ] {
        assert!(
            lines[place].starts_with(signal),
            "line {place}: {:?}\n{text}",
            lines[place]
        );
    }
    assert!(
        lines[10].contains("email") && lines[11].contains("telegram"),
        "{text}"
    );
    assert!(
        lines[11].contains(" 2 ") && lines[11].contains("4 min 1"),
        "{text}"
    );
}

fn metrics_state(pool: PgPool, database_url: &str) -> AppState {
    let config = Config::from_toml(
        &format!("database_url = \"{database_url}\"\npublic_url = \"https://c.example.com\"\n"),
        |_| None,
    )
    .expect("valid config");
    AppState::new(pool, config, cronchk_providers::Catalog::default())
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_scrape_has_the_install_gauges(pool: PgPool) {
    install(&pool).await;
    let state = metrics_state(pool.clone(), "postgres://x/y");
    state.metrics.refresh_install_stats(&state.pool).await;
    let text = state.metrics.encode();
    for series in [
        "cronchk_db_stats_up 1\n",
        "cronchk_checker_due_runs{kind=\"deadline\"} 1\n",
        "cronchk_checker_due_runs{kind=\"repeat\"} 1\n",
        "cronchk_runs_open{state=\"running\"} 2\n",
        "cronchk_runs_open{state=\"late\"} 1\n",
        "cronchk_deliveries_pending{provider=\"telegram\"} 2\n",
        "cronchk_deliveries_pending{provider=\"email\"} 1\n",
        "cronchk_checker_lag_seconds{kind=\"deadline\"} ",
        "cronchk_deliveries_oldest_pending_age_seconds{provider=\"telegram\"} ",
        "cronchk_dispatcher_lag_seconds ",
    ] {
        assert!(text.contains(series), "no {series:?} in:\n{text}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_database_that_does_not_answer_leaves_no_install_gauges(pool: PgPool) {
    // A working read first, then a pool to a closed port.
    let state = metrics_state(pool.clone(), "postgres://x/y");
    state.metrics.refresh_install_stats(&state.pool).await;
    assert!(state.metrics.encode().contains("cronchk_db_stats_up 1\n"));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    let dead = sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_secs(1))
        .connect_lazy(&format!("postgres://cronchk:cronchk@127.0.0.1:{port}/none"))
        .expect("lazy pool");
    let state = metrics_state(dead, "postgres://x/y");
    state.metrics.refresh_install_stats(&state.pool).await;
    let text = state.metrics.encode();
    assert!(text.contains("cronchk_db_stats_up 0\n"), "{text}");
    for name in [
        "cronchk_checker_due_runs{",
        "cronchk_checker_lag_seconds{",
        "cronchk_runs_open{",
        "cronchk_deliveries_pending{",
        "cronchk_deliveries_oldest_pending_age_seconds{",
        "cronchk_dispatcher_lag_seconds ",
    ] {
        assert!(!text.contains(name), "{name} is in:\n{text}");
    }
}

#[tokio::test]
async fn the_provider_check_logs_a_change_of_status_one_time() {
    let server = MockServer::start().await;
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
             [providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\napi_url = \"{}\"\n",
            server.uri()
        ),
        |_| None,
    )
    .expect("valid config");
    let catalog = Arc::new(config.catalog().expect("catalog"));
    let status = Arc::new(ProviderStatus::default());
    let get_me = format!("/bot{TELEGRAM_TOKEN}/getMe");
    let (logs, _guard) = capture_logs(LogFormat::Json, "debug");
    let answer = |status: u16, body: Value| {
        Mock::given(method("GET"))
            .and(path(get_me.clone()))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
    };

    // The first check: ok.
    let ok = json!({"ok": true, "result": {"id": 1, "is_bot": true}});
    let mounted = answer(200, ok.clone()).mount_as_scoped(&server).await;
    check_providers(catalog.clone(), status.clone()).await;
    assert_eq!(
        status.get("telegram").map(|c| c.result),
        Some(CheckResult::Ok)
    );
    drop(mounted);
    // The token stops working: one WARN line, also after two checks.
    let refused = json!({"ok": false, "error_code": 401, "description": "Unauthorized"});
    let mounted = answer(401, refused).mount_as_scoped(&server).await;
    check_providers(catalog.clone(), status.clone()).await;
    check_providers(catalog.clone(), status.clone()).await;
    assert_eq!(
        status.get("telegram").map(|c| c.result),
        Some(CheckResult::Failed)
    );
    drop(mounted);
    // It works again: one INFO line.
    let mounted = answer(200, ok).mount_as_scoped(&server).await;
    check_providers(catalog.clone(), status.clone()).await;
    assert_eq!(
        status.get("telegram").map(|c| c.result),
        Some(CheckResult::Ok)
    );
    drop(mounted);

    let lines: Vec<Value> = logs
        .text()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .filter(|line: &Value| line["provider"] == "telegram")
        .collect();
    let messages: Vec<(String, String)> = lines
        .iter()
        .filter(|line| line["level"] != "DEBUG")
        .map(|line| {
            (
                line["level"].as_str().unwrap_or_default().to_string(),
                line["message"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    assert_eq!(
        messages,
        [
            ("INFO".to_string(), "the provider settings work".to_string()),
            (
                "WARN".to_string(),
                "the provider settings check failed".to_string()
            ),
            (
                "INFO".to_string(),
                "the provider settings work again".to_string()
            ),
        ],
        "{lines:?}"
    );
    // The token is not in the log.
    assert!(!logs.text().contains(TELEGRAM_TOKEN));
}
