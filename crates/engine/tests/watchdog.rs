//! Watchdog tests with a local server (wiremock), and with a second cronchk
//! install as the target.

use std::time::{Duration, Instant};

use cronchk::checker::CheckerHealth;
use cronchk::config::Config;
use cronchk::http_server;
use cronchk::keys;
use cronchk::server::{AppState, router};
use cronchk::watchdog::{Target, Turn, Watchdog};
use serde_json::json;
use sqlx::PgPool;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A key in the format of an API key, for the wiremock tests.
const KEY: &str = "ck_abcdefghijklmnopqrstuvwxyz234567abcdefgh";

/// The public URL of the watched install.
const PUBLIC_URL: &str = "https://watched.example.com";

/// The job of the watched install on the other install.
const JOB: &str = "cronchk watched.example.com";

fn client() -> cronchk_providers::reqwest::Client {
    cronchk_providers::http_client().expect("HTTP client")
}

fn heartbeat(url: String) -> Watchdog {
    Watchdog::new(client(), Target::Heartbeat { url })
}

/// A watchdog for another cronchk install, with no wait between the
/// requests of a turn.
fn cronchk(target: Target) -> Watchdog {
    Watchdog::new(client(), target).with_request_gap(Duration::ZERO)
}

fn current_checker() -> CheckerHealth {
    let health = CheckerHealth::default();
    health.record_cycle();
    health
}

async fn server(expected_pings: u64, status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ping/ck_secret"))
        .respond_with(ResponseTemplate::new(status))
        .expect(expected_pings)
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn a_current_checker_gets_a_ping() {
    let server = server(1, 200).await;
    let url = format!("{}/ping/ck_secret", server.uri());
    assert_eq!(heartbeat(url).turn(&current_checker()).await, Turn::Pinged);
}

#[tokio::test]
async fn an_old_checker_cycle_gets_no_ping() {
    let server = server(0, 200).await;
    let health = CheckerHealth::default();
    // `Instant` cannot go before the start of the clock (a machine that
    // started less than 31 seconds ago): then skip the test.
    let Some(old) = Instant::now().checked_sub(Duration::from_secs(31)) else {
        return;
    };
    health.record_cycle_at(old);
    let url = format!("{}/ping/ck_secret", server.uri());
    assert_eq!(heartbeat(url).turn(&health).await, Turn::Skipped);
}

#[tokio::test]
async fn no_checker_cycle_gets_no_ping() {
    let server = server(0, 200).await;
    let url = format!("{}/ping/ck_secret", server.uri());
    assert_eq!(
        heartbeat(url).turn(&CheckerHealth::default()).await,
        Turn::Skipped
    );
}

#[tokio::test]
async fn an_error_status_is_a_failed_ping() {
    let server = server(1, 500).await;
    let url = format!("{}/ping/ck_secret", server.uri());
    assert_eq!(
        heartbeat(url).turn(&current_checker()).await,
        Turn::Failed("HTTP 500".into())
    );
}

#[tokio::test]
async fn a_network_error_does_not_show_the_url() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    for mut watchdog in [
        heartbeat(format!("http://{address}/ping/ck_secret")),
        cronchk(Target::new(
            &format!("http://{address}/api/v1/ping/{KEY}"),
            PUBLIC_URL,
        )),
    ] {
        match watchdog.turn(&current_checker()).await {
            Turn::Failed(error) => {
                assert!(!error.contains("ck_"), "{error}");
                assert!(!error.contains(&address.to_string()), "{error}");
            }
            other => panic!("expected a failed ping, got {other:?}"),
        }
    }
}

/// A wiremock server for the ping API with the key in the path, and a
/// watchdog for it. Each answer gives the run state `run_state`.
async fn ping_api(status: u16, run_state: &str, expected: u64) -> (MockServer, Watchdog) {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/ping/{KEY}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(json!({"status": run_state})))
        .expect(expected)
        .mount(&server)
        .await;
    let target = Target::new(&format!("{}/api/v1/ping/{KEY}", server.uri()), PUBLIC_URL);
    (server, cronchk(target))
}

/// The JSON bodies that the server got, in order.
async fn bodies(server: &MockServer) -> Vec<serde_json::Value> {
    server
        .received_requests()
        .await
        .expect("recorded requests")
        .iter()
        .map(|request| serde_json::from_slice(&request.body).expect("JSON body"))
        .collect()
}

#[tokio::test]
async fn a_cronchk_target_gets_a_start_then_the_success_of_the_run_before() {
    let (server, mut watchdog) = ping_api(202, "running", 4).await;
    let health = current_checker();
    // The first turn after the start of the engine: a start only.
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    // The next turn: a start, the success of the first run, and the start
    // again, which gives the state of the new run.
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    let bodies = bodies(&server).await;
    for start in [&bodies[0], &bodies[1]] {
        assert_eq!(start["job"], JOB);
        assert_eq!(start["event"], "start");
        assert_eq!(start["expected_duration"], "5m");
        let run_id = start["run_id"].as_str().expect("run_id");
        assert!(run_id.starts_with("watchdog-"), "{run_id}");
    }
    assert_ne!(bodies[0]["run_id"], bodies[1]["run_id"]);
    assert_eq!(
        bodies[2],
        json!({"job": JOB, "event": "success", "run_id": bodies[0]["run_id"]})
    );
    assert_eq!(bodies[3], bodies[1]);
}

#[tokio::test]
async fn a_new_run_that_the_success_closed_gets_a_fresh_start() {
    // Each answer says that the run is closed, as after a success of a run
    // that the other install does not know.
    let (server, mut watchdog) = ping_api(202, "ok", 9).await;
    let health = current_checker();
    for _ in 0..3 {
        assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    }
    let bodies = bodies(&server).await;
    // Turn 2: start b, success a, start b again (closed), start c.
    assert_eq!(bodies[3], bodies[1]);
    assert_eq!(bodies[4]["event"], "start");
    assert_ne!(bodies[4]["run_id"], bodies[1]["run_id"]);
    // Turn 3 closes c, the fresh run.
    assert_eq!(bodies[6]["event"], "success");
    assert_eq!(bodies[6]["run_id"], bodies[4]["run_id"]);
}

#[tokio::test]
async fn a_refused_start_sends_no_success() {
    let server = MockServer::start().await;
    // The first start works, then the server refuses each ping.
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(202))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(2)
        .mount(&server)
        .await;
    let target = Target::new(&format!("{}/api/v1/ping/{KEY}", server.uri()), PUBLIC_URL);
    let mut watchdog = cronchk(target);
    let health = current_checker();
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(
        watchdog.turn(&health).await,
        Turn::Failed("the start ping: HTTP 503".into())
    );
    // No success after the refused start: the first run stays open.
    let bodies = bodies(&server).await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["event"], "start");
}

#[tokio::test]
async fn a_failed_check_of_the_new_run_gets_a_fresh_start() {
    let server = MockServer::start().await;
    let running = || ResponseTemplate::new(202).set_body_json(json!({"status": "running"}));
    // Turn 1 and the start and the success of turn 2 work. The check of the
    // new run fails once. Then each ping works.
    Mock::given(method("POST"))
        .respond_with(running())
        .up_to_n_times(3)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(running())
        .with_priority(3)
        .mount(&server)
        .await;
    let target = Target::new(&format!("{}/api/v1/ping/{KEY}", server.uri()), PUBLIC_URL);
    let mut watchdog = cronchk(target);
    let health = current_checker();
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    let bodies = bodies(&server).await;
    // Turn 2: start b, success a, start b (failed), start c.
    assert_eq!(bodies.len(), 5);
    assert_eq!(bodies[3], bodies[1]);
    assert_eq!(bodies[4]["event"], "start");
    assert_ne!(bodies[4]["run_id"], bodies[1]["run_id"]);
}

#[tokio::test]
async fn the_open_run_limit_closes_the_runs_before_the_start() {
    let server = MockServer::start().await;
    let running = || ResponseTemplate::new(202).set_body_json(json!({"status": "running"}));
    // The start of turn 1 works. The start of turn 2 gets the 429 of the
    // open-run limit once. Then each ping works.
    Mock::given(method("POST"))
        .respond_with(running())
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(body_partial_json(json!({"event": "start"})))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "60"))
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(running())
        .with_priority(3)
        .mount(&server)
        .await;
    let target = Target::new(&format!("{}/api/v1/ping/{KEY}", server.uri()), PUBLIC_URL);
    let mut watchdog = cronchk(target);
    let health = current_checker();
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    let bodies = bodies(&server).await;
    // Turn 2: the refused start of b, the success of a, the start of b.
    assert_eq!(bodies.len(), 4);
    assert_eq!(bodies[1]["event"], "start");
    assert_eq!(
        bodies[2],
        json!({"job": JOB, "event": "success", "run_id": bodies[0]["run_id"]})
    );
    assert_eq!(bodies[3], bodies[1]);
}

#[tokio::test]
async fn a_turn_waits_between_its_requests() {
    let (_server, watchdog) = ping_api(202, "running", 4).await;
    let mut watchdog = watchdog.with_request_gap(Duration::from_millis(100));
    let health = current_checker();
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    // Three requests: two waits.
    let started = Instant::now();
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert!(started.elapsed() >= Duration::from_millis(200));
}

#[tokio::test]
async fn an_old_checker_cycle_sends_no_cronchk_ping() {
    let (_server, mut watchdog) = ping_api(202, "running", 0).await;
    assert_eq!(
        watchdog.turn(&CheckerHealth::default()).await,
        Turn::Skipped
    );
}

/// Start a cronchk install on a local port with an organization and an API
/// key. Give the watchdog target of the watched install on it.
async fn second_install(pool: &PgPool) -> (Target, tokio::task::JoinHandle<()>) {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('watch', 'Watch') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization");
    let key = keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash) \
         VALUES ($1, 'watchdog', $2, $3)",
    )
    .bind(organization)
    .bind(&key.shown)
    .bind(&key.hash)
    .execute(pool)
    .await
    .expect("insert key");
    let config = Config::from_toml(
        "database_url = \"postgres://x/y\"\npublic_url = \"https://watch.example.net\"\n",
        |_| None,
    )
    .expect("valid config");
    let app = router(AppState::new(
        pool.clone(),
        config,
        cronchk_providers::Catalog::default(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let server = tokio::spawn(http_server::serve(
        listener,
        app,
        http_server::Limits::default(),
        std::future::pending(),
    ));
    let url = format!("http://{address}/api/v1/ping/{}", key.key);
    (Target::new(&url, PUBLIC_URL), server)
}

/// The state of each run of the watchdog job, in run order, and the kinds of
/// its alerts.
async fn runs_and_alerts(pool: &PgPool) -> (Vec<String>, Vec<String>) {
    let runs = sqlx::query_scalar(
        "SELECT r.state FROM runs r JOIN jobs j ON j.id = r.job_id \
         WHERE j.name = $1 ORDER BY r.id",
    )
    .bind(JOB)
    .fetch_all(pool)
    .await
    .expect("runs");
    let alerts = sqlx::query_scalar("SELECT kind FROM alerts ORDER BY id")
        .fetch_all(pool)
        .await
        .expect("alerts");
    (runs, alerts)
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_second_install_sends_a_late_alarm_when_the_pings_stop(pool: PgPool) {
    let (target, server) = second_install(&pool).await;
    let health = current_checker();

    // Each turn opens a new run, then closes the run of the turn before.
    let mut watchdog = cronchk(target.clone());
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(runs_and_alerts(&pool).await.0, ["running"]);
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    let (runs, alerts) = runs_and_alerts(&pool).await;
    assert_eq!(runs, ["ok", "running"]);
    assert!(alerts.is_empty(), "{alerts:?}");
    let duration: i32 =
        sqlx::query_scalar("SELECT expected_duration_seconds FROM runs WHERE ended_at IS NULL")
            .fetch_one(&pool)
            .await
            .expect("open run");
    assert_eq!(duration, 300);

    // A restart: the new watchdog does not know the open run. Its first turn
    // opens a run; its second turn closes the runs from before the restart.
    let mut watchdog = cronchk(target);
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(runs_and_alerts(&pool).await.0, ["ok", "running", "running"]);
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(
        runs_and_alerts(&pool).await.0,
        ["ok", "ok", "ok", "running"]
    );

    // The job is deleted on the second install. The next turn makes it
    // again; the success of the unknown run closes the new run, so the turn
    // starts another run.
    sqlx::query("DELETE FROM jobs WHERE name = $1")
        .bind(JOB)
        .execute(&pool)
        .await
        .expect("delete the job");
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    assert_eq!(runs_and_alerts(&pool).await.0, ["ok", "ok", "running"]);

    // The pings stop: the open run passes its deadline, and the checker of
    // the second install sends the Late alarm.
    sqlx::query("UPDATE runs SET deadline = now() - interval '1 second' WHERE ended_at IS NULL")
        .execute(&pool)
        .await
        .expect("move the deadline");
    cronchk::checker::run_cycle(&pool, 10, &cronchk::limits::Limits::default())
        .await
        .expect("checker cycle");
    let (runs, alerts) = runs_and_alerts(&pool).await;
    assert_eq!(runs, ["ok", "ok", "late"]);
    assert_eq!(alerts, ["late"]);

    // The install comes back: its next turn opens a new run, then closes the
    // Late run with a Recovered alert.
    assert_eq!(watchdog.turn(&health).await, Turn::Pinged);
    let (runs, alerts) = runs_and_alerts(&pool).await;
    assert_eq!(runs, ["ok", "ok", "late", "running"]);
    assert_eq!(alerts, ["late", "recovered"]);
    server.abort();
}
