//! Tests for the run lifecycle (PLAN.md, "Run state rules").
//!
//! Each test gets a new database. Tests move deadlines into the past and make
//! runs Late with SQL, because the checker comes in a later task.

use cronchk::ping::{Ping, parse_ping};
use cronchk::runs::{self, PingResult, RunState, StoreError};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

async fn organization(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $1) RETURNING id")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("insert organization")
}

fn ping(body: Value) -> Ping {
    parse_ping(body.to_string().as_bytes()).expect("valid ping")
}

async fn send(pool: &PgPool, organization: i64, body: Value) -> PingResult {
    runs::record_ping(
        pool,
        organization,
        &ping(body),
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping")
}

fn start(run_id: &str) -> Value {
    json!({"job": "backup", "expected_duration": 60, "run_id": run_id})
}

fn success(run_id: &str) -> Value {
    json!({"job": "backup", "event": "success", "run_id": run_id})
}

fn fail(run_id: &str) -> Value {
    json!({"job": "backup", "event": "fail", "run_id": run_id, "exit_code": 3, "message": "disk full"})
}

/// The state, the end reason and the incident of a run.
#[derive(Debug, PartialEq, Eq)]
struct RunView {
    state: String,
    open: bool,
    end_reason: Option<String>,
    incident_resolved: bool,
}

async fn view(pool: &PgPool, run_number: i64) -> RunView {
    let row = sqlx::query(
        "SELECT state, ended_at IS NULL AS open, end_reason, incident_resolved_at IS NOT NULL AS resolved
         FROM runs WHERE id = $1",
    )
    .bind(run_number)
    .fetch_one(pool)
    .await
    .expect("read run");
    RunView {
        state: row.get("state"),
        open: row.get("open"),
        end_reason: row.get("end_reason"),
        incident_resolved: row.get("resolved"),
    }
}

fn open(state: &str) -> RunView {
    RunView {
        state: state.to_string(),
        open: true,
        end_reason: None,
        incident_resolved: false,
    }
}

fn closed(state: &str, reason: &str, incident_resolved: bool) -> RunView {
    RunView {
        state: state.to_string(),
        open: false,
        end_reason: Some(reason.to_string()),
        incident_resolved,
    }
}

async fn job_status(pool: &PgPool, organization: i64, name: &str) -> String {
    sqlx::query_scalar("SELECT status FROM jobs WHERE organization_id = $1 AND name = $2")
        .bind(organization)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("read job")
}

async fn job_id(pool: &PgPool, organization: i64, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM jobs WHERE organization_id = $1 AND name = $2")
        .bind(organization)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("read job")
}

/// The alerts of an organization, oldest first: (kind, run number).
async fn alerts(pool: &PgPool, organization: i64) -> Vec<(String, Option<i64>)> {
    sqlx::query_as("SELECT kind, run_number FROM alerts WHERE organization_id = $1 ORDER BY id")
        .bind(organization)
        .fetch_all(pool)
        .await
        .expect("read alerts")
}

async fn pass_deadline(pool: &PgPool, run_number: i64) {
    sqlx::query("UPDATE runs SET deadline = now() - interval '1 second' WHERE id = $1")
        .bind(run_number)
        .execute(pool)
        .await
        .expect("move the deadline");
}

/// Do what the checker does: make an open run Late with `alarm_count` alarms.
async fn make_late(pool: &PgPool, run_number: i64, alarm_count: i32) {
    let sql = if alarm_count == 0 {
        // A paused job: no alarm yet.
        "UPDATE runs SET state = 'late', deadline = now() - interval '1 second' WHERE id = $1"
    } else {
        "UPDATE runs SET state = 'late', deadline = now() - interval '1 second',
                         alarm_count = $2, last_alarm_at = now(),
                         next_alarm_at = now() + interval '1 minute'
         WHERE id = $1"
    };
    sqlx::query(sql)
        .bind(run_number)
        .bind(alarm_count)
        .execute(pool)
        .await
        .expect("make the run Late");
    sqlx::query(
        "UPDATE jobs SET status = 'late' WHERE id = (SELECT job_id FROM runs WHERE id = $1)",
    )
    .bind(run_number)
    .execute(pool)
    .await
    .expect("set the job status");
}

// --- Start ---------------------------------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_creates_the_job_and_opens_a_running_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let result = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": "15m", "grace": 30, "run_id": "r1", "host": "db-1"}),
    )
    .await;
    assert_eq!(result.run_id, "r1");
    assert_eq!(result.state, RunState::Running);
    assert_eq!(view(&pool, result.run_number).await, open("running"));
    let seconds: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM deadline - started_at)::float8 FROM runs WHERE id = $1",
    )
    .bind(result.run_number)
    .fetch_one(&pool)
    .await
    .expect("read deadline");
    assert_eq!(seconds, 930.0);
    assert_eq!(job_status(&pool, org, "backup").await, "running");
    let expected: i32 =
        sqlx::query_scalar("SELECT expected_duration_seconds FROM jobs WHERE id = $1")
            .bind(result.job_id)
            .fetch_one(&pool)
            .await
            .expect("read job");
    assert_eq!(expected, 900);
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_with_a_known_run_id_changes_nothing(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let first = send(&pool, org, start("r1")).await;
    let second = send(&pool, org, start("r1")).await;
    assert_eq!(first, second);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM runs")
        .fetch_one(&pool)
        .await
        .expect("count runs");
    assert_eq!(count, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_never_closes_another_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let first = send(&pool, org, start("r1")).await;
    let second = send(&pool, org, start("r2")).await;
    assert_eq!(view(&pool, first.run_number).await, open("running"));
    assert_eq!(view(&pool, second.run_number).await, open("running"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_with_no_run_id_gets_a_name(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let result = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 60}),
    )
    .await;
    assert_eq!(result.run_id, format!("auto-{}", result.run_number));
}

// --- Success -------------------------------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_before_the_deadline_closes_the_run_as_ok(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    let result = send(&pool, org, success("r1")).await;
    assert_eq!(result.run_number, run.run_number);
    assert_eq!(result.state, RunState::Ok);
    assert_eq!(
        view(&pool, run.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "ok");
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_after_the_deadline_closes_the_run_as_late_with_no_incident(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    pass_deadline(&pool, run.run_number).await;
    let result = send(&pool, org, success("r1")).await;
    assert_eq!(result.state, RunState::Late);
    assert_eq!(
        view(&pool, run.run_number).await,
        closed("late", "success", false)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "ok");
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_of_a_late_run_resolves_its_incident(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    make_late(&pool, run.run_number, 1).await;
    send(&pool, org, success("r1")).await;
    assert_eq!(
        view(&pool, run.run_number).await,
        closed("late", "success", true)
    );
    let next_alarm: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT next_alarm_at FROM runs WHERE id = $1")
            .bind(run.run_number)
            .fetch_one(&pool)
            .await
            .expect("read run");
    assert_eq!(next_alarm, None);
    assert_eq!(
        alerts(&pool, org).await,
        vec![("recovered".to_string(), Some(run.run_number))]
    );
    assert_eq!(job_status(&pool, org, "backup").await, "ok");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_closes_earlier_open_runs_only(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, start("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    let r3 = send(&pool, org, start("r3")).await;
    let r4 = send(&pool, org, start("r4")).await;
    make_late(&pool, r2.run_number, 2).await;
    pass_deadline(&pool, r1.run_number).await;
    send(&pool, org, success("r3")).await;
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("late", "later_success", false)
    );
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("late", "later_success", true)
    );
    assert_eq!(
        view(&pool, r3.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(view(&pool, r4.run_number).await, open("running"));
    assert_eq!(job_status(&pool, org, "backup").await, "running");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_resolves_the_incidents_of_earlier_failed_runs_only(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, fail("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    let r3 = send(&pool, org, fail("r3")).await;
    send(&pool, org, success("r2")).await;
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("failed", "fail", true)
    );
    assert_eq!(
        view(&pool, r3.run_number).await,
        closed("failed", "fail", false)
    );
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "failed");
    assert_eq!(
        alerts(&pool, org).await,
        vec![
            ("failed".to_string(), Some(r1.run_number)),
            ("failed".to_string(), Some(r3.run_number)),
            ("recovered".to_string(), Some(r2.run_number)),
        ]
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_with_no_run_id_closes_every_open_run_and_resolves_every_failed_incident(
    pool: PgPool,
) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, start("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    let r3 = send(&pool, org, fail("r3")).await;
    let result = send(&pool, org, json!({"job": "backup", "event": "success"})).await;
    assert_eq!(result.run_number, r2.run_number);
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("ok", "later_success", false)
    );
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(
        view(&pool, r3.run_number).await,
        closed("failed", "fail", true)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "ok");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_with_no_run_id_and_no_open_run_records_a_closed_ok_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let failed = send(&pool, org, fail("r1")).await;
    let result = send(&pool, org, json!({"job": "backup", "event": "success"})).await;
    assert_ne!(result.run_number, failed.run_number);
    assert_eq!(result.state, RunState::Ok);
    assert_eq!(result.run_id, format!("auto-{}", result.run_number));
    assert_eq!(
        view(&pool, result.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(
        view(&pool, failed.run_number).await,
        closed("failed", "fail", true)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_with_an_unknown_run_id_is_later_than_every_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, start("r1")).await;
    let r2 = send(&pool, org, fail("r2")).await;
    let result = send(&pool, org, success("r9")).await;
    assert_eq!(result.run_id, "r9");
    assert_eq!(result.state, RunState::Ok);
    assert!(result.run_number > r2.run_number);
    assert_eq!(
        view(&pool, result.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("ok", "later_success", false)
    );
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("failed", "fail", true)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_for_a_closed_run_changes_nothing(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(&pool, org, start("r1")).await;
    let first = send(&pool, org, success("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    let again = send(&pool, org, success("r1")).await;
    assert_eq!(first, again);
    assert_eq!(view(&pool, r2.run_number).await, open("running"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_keeps_the_end_details(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    send(
        &pool,
        org,
        json!({"job": "backup", "event": "success", "run_id": "r1", "exit_code": 0,
               "message": "3 files", "metadata": {"files": 3}}),
    )
    .await;
    let row = sqlx::query("SELECT exit_code, message, metadata FROM runs WHERE id = $1")
        .bind(run.run_number)
        .fetch_one(&pool)
        .await
        .expect("read run");
    assert_eq!(row.get::<Option<i32>, _>("exit_code"), Some(0));
    assert_eq!(row.get::<String, _>("message"), "3 files");
    assert_eq!(
        row.get::<Option<Value>, _>("metadata"),
        Some(json!({"files": 3}))
    );
}

// --- Fail ----------------------------------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn fail_closes_the_run_as_failed_with_an_open_incident(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    let result = send(&pool, org, fail("r1")).await;
    assert_eq!(result.state, RunState::Failed);
    assert_eq!(
        view(&pool, run.run_number).await,
        closed("failed", "fail", false)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "failed");
    assert_eq!(
        alerts(&pool, org).await,
        vec![("failed".to_string(), Some(run.run_number))]
    );
    let details: Value = sqlx::query_scalar("SELECT details FROM alerts")
        .fetch_one(&pool)
        .await
        .expect("read alert");
    assert_eq!(details["exit_code"], json!(3));
    assert_eq!(details["message"], json!("disk full"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn fail_of_a_late_run_stops_its_repeat_alarms(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    make_late(&pool, run.run_number, 1).await;
    send(&pool, org, fail("r1")).await;
    assert_eq!(
        view(&pool, run.run_number).await,
        closed("failed", "fail", false)
    );
    let next_alarm: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT next_alarm_at FROM runs WHERE id = $1")
            .bind(run.run_number)
            .fetch_one(&pool)
            .await
            .expect("read run");
    assert_eq!(next_alarm, None);
    assert_eq!(job_status(&pool, org, "backup").await, "failed");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn fail_with_no_run_id_uses_the_latest_open_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, start("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    let result = send(&pool, org, json!({"job": "backup", "event": "fail"})).await;
    assert_eq!(result.run_number, r2.run_number);
    assert_eq!(view(&pool, r1.run_number).await, open("running"));
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("failed", "fail", false)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn fail_with_no_matching_open_run_records_a_closed_failed_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let unknown = send(&pool, org, fail("r7")).await;
    assert_eq!(unknown.run_id, "r7");
    assert_eq!(
        view(&pool, unknown.run_number).await,
        closed("failed", "fail", false)
    );
    let no_name = send(&pool, org, json!({"job": "backup", "event": "fail"})).await;
    assert_eq!(no_name.run_id, format!("auto-{}", no_name.run_number));
    assert_eq!(
        view(&pool, no_name.run_number).await,
        closed("failed", "fail", false)
    );
    assert_eq!(alerts(&pool, org).await.len(), 2);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn fail_for_a_closed_run_changes_nothing(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(&pool, org, start("r1")).await;
    send(&pool, org, success("r1")).await;
    let result = send(&pool, org, fail("r1")).await;
    assert_eq!(result.state, RunState::Ok);
    assert!(alerts(&pool, org).await.is_empty());
}

// --- Remove --------------------------------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn remove_closes_an_open_run_with_no_alert(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let running = send(&pool, org, start("r1")).await;
    let late = send(&pool, org, start("r2")).await;
    make_late(&pool, late.run_number, 2).await;
    runs::remove_run(&pool, org, late.run_number)
        .await
        .expect("remove");
    assert_eq!(
        view(&pool, late.run_number).await,
        closed("removed", "removed", true)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "running");
    runs::remove_run(&pool, org, running.run_number)
        .await
        .expect("remove");
    assert_eq!(
        view(&pool, running.run_number).await,
        closed("removed", "removed", false)
    );
    assert_eq!(job_status(&pool, org, "backup").await, "new");
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn remove_refuses_closed_unknown_and_foreign_runs(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let other = organization(&pool, "other").await;
    let run = send(&pool, org, start("r1")).await;
    assert!(matches!(
        runs::remove_run(&pool, other, run.run_number).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        runs::remove_run(&pool, org, run.run_number + 100).await,
        Err(StoreError::NotFound)
    ));
    send(&pool, org, success("r1")).await;
    assert!(matches!(
        runs::remove_run(&pool, org, run.run_number).await,
        Err(StoreError::RunClosed)
    ));
}

// --- Notes ---------------------------------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn note_1_one_success_sends_one_recovered_alert(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(&pool, org, fail("r1")).await;
    let r2 = send(&pool, org, start("r2")).await;
    make_late(&pool, r2.run_number, 1).await;
    let r3 = send(&pool, org, start("r3")).await;
    send(&pool, org, success("r3")).await;
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("failed", "fail", true)
    );
    assert_eq!(
        view(&pool, r2.run_number).await,
        closed("late", "later_success", true)
    );
    let recovered: Vec<_> = alerts(&pool, org)
        .await
        .into_iter()
        .filter(|(kind, _)| kind == "recovered")
        .collect();
    assert_eq!(
        recovered,
        vec![("recovered".to_string(), Some(r3.run_number))]
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn note_1_no_recovered_alert_when_the_recovery_notice_is_off(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(&pool, org, fail("r1")).await;
    sqlx::query("UPDATE jobs SET recovery_notice = false")
        .execute(&pool)
        .await
        .expect("turn off the notice");
    send(&pool, org, success("r2")).await;
    let kinds: Vec<String> = alerts(&pool, org)
        .await
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    assert_eq!(kinds, vec!["failed"]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn note_5_success_and_fail_create_the_job(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let success = send(&pool, org, json!({"job": "new-a", "event": "success"})).await;
    let fail = send(&pool, org, json!({"job": "new-b", "event": "fail"})).await;
    assert_eq!(job_status(&pool, org, "new-a").await, "ok");
    assert_eq!(job_status(&pool, org, "new-b").await, "failed");
    for run in [success.run_number, fail.run_number] {
        let expected: i32 =
            sqlx::query_scalar("SELECT expected_duration_seconds FROM runs WHERE id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .expect("read run");
        assert_eq!(expected, 0);
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn note_6_job_status_order(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    // Running.
    let r1 = send(&pool, org, start("r1")).await;
    assert_eq!(job_status(&pool, org, "backup").await, "running");
    // Failed is above Running.
    send(&pool, org, fail("r2")).await;
    assert_eq!(job_status(&pool, org, "backup").await, "failed");
    // Late is above Failed.
    make_late(&pool, r1.run_number, 1).await;
    send(&pool, org, start("r3")).await;
    assert_eq!(job_status(&pool, org, "backup").await, "late");
    // A success closes all and resolves all: OK.
    send(&pool, org, json!({"job": "backup", "event": "success"})).await;
    assert_eq!(job_status(&pool, org, "backup").await, "ok");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn note_6_a_job_with_only_removed_runs_is_new(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    runs::remove_run(&pool, org, run.run_number)
        .await
        .expect("remove");
    assert_eq!(job_status(&pool, org, "backup").await, "new");
}

// --- Pause, resume and alarm limit ----------------------------------------

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_paused_job_records_events_but_writes_no_alerts(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(&pool, org, start("r0")).await;
    let job = job_id(&pool, org, "backup").await;
    runs::set_paused(&pool, org, job, true)
        .await
        .expect("pause");
    let failed = send(&pool, org, fail("r1")).await;
    send(&pool, org, success("r2")).await;
    assert_eq!(
        view(&pool, failed.run_number).await,
        closed("failed", "fail", true)
    );
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn resume_sends_the_next_alarm_of_open_late_runs_at_once(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    let job = run.job_id;
    runs::set_paused(&pool, org, job, true)
        .await
        .expect("pause");
    // While the job is paused, the checker marks the run Late with no alarm.
    make_late(&pool, run.run_number, 0).await;
    runs::set_paused(&pool, org, job, false)
        .await
        .expect("resume");
    let due: bool = sqlx::query_scalar("SELECT next_alarm_at <= now() FROM runs WHERE id = $1")
        .bind(run.run_number)
        .fetch_one(&pool)
        .await
        .expect("read run");
    assert!(due);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_lower_alarm_limit_stops_the_repeat_alarms(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    make_late(&pool, run.run_number, 2).await;
    runs::set_alarm_limit(&pool, org, run.job_id, 2)
        .await
        .expect("set limit");
    let next_alarm: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT next_alarm_at FROM runs WHERE id = $1")
            .bind(run.run_number)
            .fetch_one(&pool)
            .await
            .expect("read run");
    assert_eq!(next_alarm, None);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_higher_alarm_limit_schedules_the_next_repeat(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    make_late(&pool, run.run_number, 3).await;
    runs::set_alarm_limit(&pool, org, run.job_id, 3)
        .await
        .expect("set limit");
    runs::set_alarm_limit(&pool, org, run.job_id, 5)
        .await
        .expect("raise limit");
    // Expected duration 60 s: the next alarm is 60 s after the last alarm.
    let gap: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM next_alarm_at - last_alarm_at)::float8 FROM runs WHERE id = $1",
    )
    .bind(run.run_number)
    .fetch_one(&pool)
    .await
    .expect("read run");
    assert_eq!(gap, 60.0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn alarm_limit_must_be_from_1_to_10(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    for limit in [0, 11] {
        assert!(matches!(
            runs::set_alarm_limit(&pool, org, run.job_id, limit).await,
            Err(StoreError::Invalid(_))
        ));
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn pause_and_limit_refuse_a_job_of_another_organization(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let other = organization(&pool, "other").await;
    let run = send(&pool, org, start("r1")).await;
    assert!(matches!(
        runs::set_paused(&pool, other, run.job_id, true).await,
        Err(StoreError::NotFound)
    ));
    assert!(matches!(
        runs::set_alarm_limit(&pool, other, run.job_id, 5).await,
        Err(StoreError::NotFound)
    ));
}

// --- Concurrency ----------------------------------------------------------

/// A small random number generator for the concurrency test (xorshift).
struct Random(u64);

impl Random {
    fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            | 1;
        Random(seed)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn start_and_success_at_the_same_time_give_one_ok_run(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let mut random = Random::new();
    for round in 0..50 {
        let job = format!("job-{round}");
        let start = ping(json!({"job": job, "expected_duration": 60, "run_id": "r"}));
        let success = ping(json!({"job": job, "event": "success", "run_id": "r"}));
        let (pool_a, pool_b) = (pool.clone(), pool.clone());
        // A random order, and a random delay of 0 to 2 ms for the second task.
        let (first, second) = if random.next().is_multiple_of(2) {
            (start, success)
        } else {
            (success, start)
        };
        let delay = std::time::Duration::from_micros(random.next() % 2_000);
        let a = tokio::spawn(async move {
            runs::record_ping(&pool_a, org, &first, &cronchk::limits::Limits::default()).await
        });
        let b = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            runs::record_ping(&pool_b, org, &second, &cronchk::limits::Limits::default()).await
        });
        a.await.expect("task a").expect("ping a");
        b.await.expect("task b").expect("ping b");

        // The end time is never before the start time.
        let states: Vec<(String, bool)> = sqlx::query_as(
            "SELECT r.state, r.ended_at >= r.started_at FROM runs r JOIN jobs j ON j.id = r.job_id
             WHERE j.name = $1",
        )
        .bind(&job)
        .fetch_all(&pool)
        .await
        .expect("read runs");
        assert_eq!(states, vec![("ok".to_string(), true)], "round {round}");
        assert_eq!(job_status(&pool, org, &job).await, "ok", "round {round}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn success_can_close_a_run_by_its_engine_name(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let r1 = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 60}),
    )
    .await;
    let r2 = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 60}),
    )
    .await;
    send(&pool, org, success(&r1.run_id)).await;
    assert_eq!(
        view(&pool, r1.run_number).await,
        closed("ok", "success", false)
    );
    assert_eq!(view(&pool, r2.run_number).await, open("running"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn unknown_engine_name_in_a_success_or_fail_is_refused(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    for body in [success("auto-999999"), fail("auto-999999")] {
        let result =
            runs::record_ping(&pool, org, &ping(body), &cronchk::limits::Limits::default()).await;
        assert!(matches!(result, Err(StoreError::Invalid(_))), "{result:?}");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM runs")
        .fetch_one(&pool)
        .await
        .expect("count runs");
    assert_eq!(count, 0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn no_recovered_alert_for_a_late_run_that_sent_no_alarm(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    runs::set_paused(&pool, org, run.job_id, true)
        .await
        .expect("pause");
    make_late(&pool, run.run_number, 0).await;
    runs::set_paused(&pool, org, run.job_id, false)
        .await
        .expect("resume");
    send(&pool, org, success("r1")).await;
    assert!(alerts(&pool, org).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn merged_metadata_stays_under_the_limit(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let big = "x".repeat(3_000);
    let run = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 60, "run_id": "r1", "metadata": {"a": big}}),
    )
    .await;
    send(
        &pool,
        org,
        json!({"job": "backup", "event": "success", "run_id": "r1", "metadata": {"b": big}}),
    )
    .await;
    let metadata: Value = sqlx::query_scalar("SELECT metadata FROM runs WHERE id = $1")
        .bind(run.run_number)
        .fetch_one(&pool)
        .await
        .expect("read run");
    assert_eq!(metadata, json!({"b": big}));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn metadata_that_fits_together_is_merged(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    // Many small keys: compact JSON fits in 4 KB, but the text form of jsonb
    // (with a space after each ':' and ',') does not.
    let start_keys: serde_json::Map<String, Value> =
        (0..200).map(|i| (format!("s{i:03}"), json!(1))).collect();
    let end_keys: serde_json::Map<String, Value> =
        (0..200).map(|i| (format!("e{i:03}"), json!(1))).collect();
    let run = send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 60, "run_id": "r1", "metadata": start_keys}),
    )
    .await;
    send(
        &pool,
        org,
        json!({"job": "backup", "event": "success", "run_id": "r1", "metadata": end_keys}),
    )
    .await;
    let metadata: Value = sqlx::query_scalar("SELECT metadata FROM runs WHERE id = $1")
        .bind(run.run_number)
        .fetch_one(&pool)
        .await
        .expect("read run");
    assert_eq!(metadata.as_object().expect("object").len(), 400);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_alert_has_the_time_of_its_state_change(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let run = send(&pool, org, start("r1")).await;
    send(&pool, org, fail("r1")).await;
    let same: bool = sqlx::query_scalar(
        "SELECT a.created_at = r.ended_at FROM alerts a JOIN runs r ON r.id = a.run_number
         WHERE r.id = $1",
    )
    .bind(run.run_number)
    .fetch_one(&pool)
    .await
    .expect("read alert");
    assert!(same);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_failed_alert_takes_the_host_of_the_start_when_the_fail_has_none(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 900, "run_id": "r1", "host": "db1"}),
    )
    .await;
    send(
        &pool,
        org,
        json!({"job": "backup", "event": "fail", "run_id": "r1", "exit_code": 3}),
    )
    .await;
    let details: Value = sqlx::query_scalar("SELECT details FROM alerts WHERE kind = 'failed'")
        .fetch_one(&pool)
        .await
        .expect("failed alert");
    assert_eq!(details["host"], json!("db1"));
    assert_eq!(details["exit_code"], json!(3));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_failed_alert_has_only_the_message_of_the_fail_ping(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    send(
        &pool,
        org,
        json!({"job": "backup", "expected_duration": 900, "run_id": "r1", "message": "starting"}),
    )
    .await;
    send(
        &pool,
        org,
        json!({"job": "backup", "event": "fail", "run_id": "r1", "host": "db2"}),
    )
    .await;
    let details: Value = sqlx::query_scalar("SELECT details FROM alerts WHERE kind = 'failed'")
        .fetch_one(&pool)
        .await
        .expect("failed alert");
    assert_eq!(details["message"], json!(""));
    assert_eq!(details["exit_code"], json!(null));
    assert_eq!(details["host"], json!("db2"));
    let host: String = sqlx::query_scalar("SELECT host FROM runs")
        .fetch_one(&pool)
        .await
        .expect("run host");
    assert_eq!(host, "db2");
}
