//! Tests for the checker (PLAN.md, "Run state rules": "Deadline passes",
//! "Repeat time comes", notes 2 to 4). The tests move times into the past
//! with SQL.

use cronchk::checker::{CycleReport, run_cycle};
use cronchk::ping::parse_ping;
use cronchk::runs::{self, PingResult};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

async fn organization(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization")
}

async fn send(pool: &PgPool, organization: i64, body: Value) -> PingResult {
    let ping = parse_ping(body.to_string().as_bytes()).expect("valid ping");
    runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping")
}

/// Start a run of `job` with an expected duration of `seconds`.
async fn start(pool: &PgPool, organization: i64, job: &str, seconds: u32) -> PingResult {
    send(
        pool,
        organization,
        json!({"job": job, "expected_duration": seconds, "run_id": "r1"}),
    )
    .await
}

async fn pass_deadline(pool: &PgPool, run_number: i64) {
    sqlx::query("UPDATE runs SET deadline = clock_timestamp() - interval '1 second' WHERE id = $1")
        .bind(run_number)
        .execute(pool)
        .await
        .expect("move the deadline");
}

async fn make_repeat_due(pool: &PgPool, run_number: i64) {
    sqlx::query(
        "UPDATE runs SET next_alarm_at = clock_timestamp() - interval '1 second' WHERE id = $1",
    )
    .bind(run_number)
    .execute(pool)
    .await
    .expect("move the next alarm");
}

async fn cycle(pool: &PgPool) -> CycleReport {
    run_cycle(pool, 500, &cronchk::limits::Limits::default())
        .await
        .expect("checker cycle")
}

/// The Late alarm numbers of a run, in order.
async fn alarm_numbers(pool: &PgPool, run_number: i64) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT alarm_number FROM alerts WHERE run_number = $1 AND kind = 'late' ORDER BY id",
    )
    .bind(run_number)
    .fetch_all(pool)
    .await
    .expect("read alerts")
}

/// The state, the alarm count and the gap in seconds from the last alarm to
/// the next alarm (`None` when there is no next alarm).
async fn run_view(pool: &PgPool, run_number: i64) -> (String, i32, Option<f64>) {
    let row = sqlx::query(
        "SELECT state, alarm_count,
                extract(epoch FROM next_alarm_at - last_alarm_at)::float8 AS gap
         FROM runs WHERE id = $1",
    )
    .bind(run_number)
    .fetch_one(pool)
    .await
    .expect("read run");
    (row.get("state"), row.get("alarm_count"), row.get("gap"))
}

async fn job_status(pool: &PgPool, job_id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(job_id)
        .fetch_one(pool)
        .await
        .expect("read job")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_run_before_its_deadline_does_not_change(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    assert_eq!(cycle(&pool).await, CycleReport::default());
    assert_eq!(run_view(&pool, run.run_number).await.0, "running");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_deadline_turns_the_run_late_and_sends_alarm_1(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    let report = cycle(&pool).await;
    assert_eq!(
        report,
        CycleReport {
            jobs: 1,
            turned_late: 1,
            alarms: 1,
            // The organization has no channel.
            unrouted_alarms: 1,
            failed_jobs: 0,
            stopped: false,
            budget_used: false,
        }
    );
    // Expected 900 s: the repeat comes 900 s after the alarm.
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 1, Some(900.0))
    );
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1]);
    assert_eq!(job_status(&pool, run.job_id).await, "late");
    let details: Value = sqlx::query_scalar("SELECT details FROM alerts")
        .fetch_one(&pool)
        .await
        .expect("read alert");
    assert_eq!(details["job"], json!("backup"));
    assert_eq!(details["alarm_limit"], json!(3));
    // A second cycle changes nothing: the repeat is not due yet.
    assert_eq!(cycle(&pool).await, CycleReport::default());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn repeat_alarms_stop_at_the_alarm_limit(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    for expected in [2, 3] {
        make_repeat_due(&pool, run.run_number).await;
        assert_eq!(cycle(&pool).await.alarms, 1);
        assert_eq!(run_view(&pool, run.run_number).await.1, expected);
    }
    // Alarm 3 was the last: no next alarm.
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 3, None)
    );
    assert_eq!(cycle(&pool).await, CycleReport::default());
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1, 2, 3]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_repeat_comes_at_least_one_minute_later(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "quick", 5).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    assert_eq!(run_view(&pool, run.run_number).await.2, Some(60.0));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_higher_limit_gives_more_repeats(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    runs::set_alarm_limit(&pool, org, run.job_id, 1)
        .await
        .expect("set limit");
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 1, None)
    );
    runs::set_alarm_limit(&pool, org, run.job_id, 2)
        .await
        .expect("raise limit");
    make_repeat_due(&pool, run.run_number).await;
    assert_eq!(cycle(&pool).await.alarms, 1);
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1, 2]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_lower_limit_stops_the_repeats(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    runs::set_alarm_limit(&pool, org, run.job_id, 1)
        .await
        .expect("lower limit");
    assert_eq!(cycle(&pool).await, CycleReport::default());
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 1, None)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_paused_job_turns_late_with_no_alarm(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    runs::set_paused(&pool, org, run.job_id, true)
        .await
        .expect("pause");
    pass_deadline(&pool, run.run_number).await;
    let report = cycle(&pool).await;
    assert_eq!((report.turned_late, report.alarms), (1, 0));
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 0, None)
    );
    assert!(alarm_numbers(&pool, run.run_number).await.is_empty());
    assert_eq!(job_status(&pool, run.job_id).await, "late");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_checker_skips_the_repeats_of_a_paused_job(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    runs::set_paused(&pool, org, run.job_id, true)
        .await
        .expect("pause");
    make_repeat_due(&pool, run.run_number).await;
    assert_eq!(cycle(&pool).await, CycleReport::default());
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_resumed_job_sends_the_next_alarm_at_once(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    runs::set_paused(&pool, org, run.job_id, true)
        .await
        .expect("pause");
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    runs::set_paused(&pool, org, run.job_id, false)
        .await
        .expect("resume");
    assert_eq!(cycle(&pool).await.alarms, 1);
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn one_cycle_handles_more_than_one_batch(pool: PgPool) {
    let org = organization(&pool).await;
    for index in 0..10 {
        let run = start(&pool, org, &format!("job-{index}"), 60).await;
        pass_deadline(&pool, run.run_number).await;
    }
    let report = run_cycle(&pool, 3, &cronchk::limits::Limits::default())
        .await
        .expect("checker cycle");
    assert_eq!((report.jobs, report.alarms), (10, 10));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn two_checkers_at_the_same_time_send_each_alarm_one_time(pool: PgPool) {
    let org = organization(&pool).await;
    for index in 0..40 {
        let run = start(&pool, org, &format!("job-{index}"), 60).await;
        pass_deadline(&pool, run.run_number).await;
    }
    let limits = cronchk::limits::Limits::default();
    let (first, second) = tokio::join!(run_cycle(&pool, 5, &limits), run_cycle(&pool, 5, &limits));
    let total = first.expect("first checker").alarms + second.expect("second checker").alarms;
    assert_eq!(total, 40);
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM alerts WHERE kind = 'late'")
        .fetch_one(&pool)
        .await
        .expect("count alerts");
    assert_eq!(alerts, 40);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_late_alarm_gets_deliveries(pool: PgPool) {
    let org = organization(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'ops', 'email', '{ops@example.com}')",
    )
    .bind(org)
    .execute(&pool)
    .await
    .expect("insert channel");
    let run = start(&pool, org, "backup", 60).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    let deliveries: i64 = sqlx::query_scalar("SELECT count(*) FROM deliveries")
        .fetch_one(&pool)
        .await
        .expect("count deliveries");
    assert_eq!(deliveries, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_failing_job_does_not_stop_the_alarms_of_other_jobs(pool: PgPool) {
    let org = organization(&pool).await;
    let bad = start(&pool, org, "bad", 60).await;
    let good = start(&pool, org, "good", 60).await;
    pass_deadline(&pool, bad.run_number).await;
    pass_deadline(&pool, good.run_number).await;
    // Make each alert insert for the job "bad" fail.
    sqlx::query(&format!(
        "CREATE FUNCTION refuse_bad_alerts() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.job_id = {} THEN RAISE EXCEPTION 'test failure'; END IF;
             RETURN NEW;
         END $$",
        bad.job_id
    ))
    .execute(&pool)
    .await
    .expect("create function");
    sqlx::query(
        "CREATE TRIGGER refuse_bad_alerts BEFORE INSERT ON alerts
         FOR EACH ROW EXECUTE FUNCTION refuse_bad_alerts()",
    )
    .execute(&pool)
    .await
    .expect("create trigger");

    let report = cycle(&pool).await;
    assert_eq!((report.jobs, report.alarms, report.failed_jobs), (2, 1, 1));
    assert_eq!(alarm_numbers(&pool, good.run_number).await, vec![1]);
    // The failing job is unchanged, and the next cycle tries it again.
    assert_eq!(run_view(&pool, bad.run_number).await.0, "running");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_stopped_cycle_claims_no_batch(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 60).await;
    pass_deadline(&pool, run.run_number).await;
    let (_sender, stop) = tokio::sync::watch::channel(true);
    let report =
        cronchk::checker::run_cycle_until(&pool, 500, &cronchk::limits::Limits::default(), &stop)
            .await
            .expect("checker cycle");
    assert_eq!(
        report,
        CycleReport {
            stopped: true,
            ..CycleReport::default()
        }
    );
    assert_eq!(run_view(&pool, run.run_number).await.0, "running");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_cycle_ends_when_full_batches_keep_failing(pool: PgPool) {
    let org = organization(&pool).await;
    let bad = start(&pool, org, "bad", 60).await;
    let good = start(&pool, org, "good", 60).await;
    pass_deadline(&pool, bad.run_number).await;
    pass_deadline(&pool, good.run_number).await;
    sqlx::query(&format!(
        "CREATE FUNCTION refuse_bad_alerts() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.job_id = {} THEN RAISE EXCEPTION 'test failure'; END IF;
             RETURN NEW;
         END $$",
        bad.job_id
    ))
    .execute(&pool)
    .await
    .expect("create function");
    sqlx::query(
        "CREATE TRIGGER refuse_bad_alerts BEFORE INSERT ON alerts
         FOR EACH ROW EXECUTE FUNCTION refuse_bad_alerts()",
    )
    .execute(&pool)
    .await
    .expect("create trigger");

    // Batches of 1: the failing job has the lowest id. Before the fix, each
    // batch claimed it again and the cycle never ended.
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_cycle(&pool, 1, &cronchk::limits::Limits::default()),
    )
    .await
    .expect("the cycle ends")
    .expect("checker cycle");
    assert_eq!(report.alarms, 1);
    assert_eq!(alarm_numbers(&pool, good.run_number).await, vec![1]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_batch_size_below_1_is_an_error(pool: PgPool) {
    assert!(
        run_cycle(&pool, 0, &cronchk::limits::Limits::default())
            .await
            .is_err()
    );
    assert!(
        run_cycle(&pool, -1, &cronchk::limits::Limits::default())
            .await
            .is_err()
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_due_run_at_its_limit_gets_no_alarm(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    // Break the rule on purpose: a due repeat for a run at its limit (3).
    sqlx::query(
        "UPDATE runs SET alarm_count = 3,
                         next_alarm_at = clock_timestamp() - interval '1 second'
         WHERE id = $1",
    )
    .bind(run.run_number)
    .execute(&pool)
    .await
    .expect("break the rule");
    let report = cycle(&pool).await;
    assert_eq!((report.jobs, report.alarms), (1, 0));
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 3, None)
    );
    assert_eq!(alarm_numbers(&pool, run.run_number).await, vec![1]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_pause_clears_the_next_alarm_time(pool: PgPool) {
    let org = organization(&pool).await;
    let run = start(&pool, org, "backup", 900).await;
    pass_deadline(&pool, run.run_number).await;
    cycle(&pool).await;
    runs::set_paused(&pool, org, run.job_id, true)
        .await
        .expect("pause");
    assert_eq!(
        run_view(&pool, run.run_number).await,
        ("late".to_string(), 1, None)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn one_cycle_handles_jobs_with_many_due_runs(pool: PgPool) {
    let org = organization(&pool).await;
    // 3 jobs with 4 due runs each, and batches of 2 jobs.
    for index in 0..3 {
        for run_index in 0..4 {
            let run = send(
                &pool,
                org,
                json!({"job": format!("job-{index}"), "expected_duration": 60,
                       "run_id": format!("r{run_index}")}),
            )
            .await;
            pass_deadline(&pool, run.run_number).await;
        }
    }
    let report = run_cycle(&pool, 2, &cronchk::limits::Limits::default())
        .await
        .expect("checker cycle");
    assert_eq!(
        (report.jobs, report.turned_late, report.alarms),
        (3, 12, 12)
    );
}
