//! Tests for the retention task (security F03): it deletes old closed rows
//! and keeps open runs, open incidents, recent rows and the confirmations
//! that are still necessary.

use cronchk::retention::{BATCH_SIZE, RetentionReport, run_cycle, run_cycle_until};
use sqlx::PgPool;

const DAYS: u32 = 90;

async fn organization(pool: &PgPool) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization")
}

async fn job(pool: &PgPool, organization: i64, name: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO jobs (organization_id, name) VALUES ($1, $2) RETURNING id")
        .bind(organization)
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("insert job")
}

/// The state of a run for `run`.
#[derive(Clone, Copy)]
enum Run {
    /// Closed with its own success `days` ago.
    Ok { days: f64 },
    /// Closed with a fail `days` ago; its incident resolved `resolved` days
    /// ago (`None`: the incident is open).
    Failed { days: f64, resolved: Option<f64> },
    /// Removed `days` ago.
    Removed { days: f64 },
    /// Late and open, started `days` ago.
    LateOpen { days: f64 },
}

/// Insert a run of the job. Give its run number.
async fn run(pool: &PgPool, organization: i64, job: i64, name: &str, state: Run) -> i64 {
    let (state, ended_days, end_reason, started_days, resolved) = match state {
        Run::Ok { days } => ("ok", Some(days), Some("success"), days + 0.01, None),
        Run::Failed { days, resolved } => {
            ("failed", Some(days), Some("fail"), days + 0.01, resolved)
        }
        Run::Removed { days } => ("removed", Some(days), Some("removed"), days + 0.01, None),
        Run::LateOpen { days } => ("late", None, None, days, None),
    };
    sqlx::query_scalar(
        "INSERT INTO runs (organization_id, job_id, run_id, state, started_at,
                           expected_duration_seconds, deadline, ended_at, end_reason,
                           incident_resolved_at)
         SELECT $1, $2, $3, $4, started, 60, started + interval '1 minute',
                clock_timestamp() - $5 * interval '1 day', $6,
                clock_timestamp() - $7 * interval '1 day'
         FROM (SELECT clock_timestamp() - $8 * interval '1 day' AS started) AS t
         RETURNING id",
    )
    .bind(organization)
    .bind(job)
    .bind(name)
    .bind(state)
    .bind(ended_days)
    .bind(end_reason)
    .bind(resolved)
    .bind(started_days)
    .fetch_one(pool)
    .await
    .expect("insert run")
}

/// Insert an alert of the run (`None`: a test alert) from `days` ago, with
/// one delivery for each status in `deliveries`. Give the alert id.
async fn alert(
    pool: &PgPool,
    organization: i64,
    run: Option<(i64, i64)>,
    days: f64,
    deliveries: &[&str],
) -> i64 {
    let kind = if run.is_some() { "failed" } else { "test" };
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO alerts (organization_id, job_id, run_number, kind, created_at)
         VALUES ($1, $2, $3, $4, clock_timestamp() - $5 * interval '1 day')
         RETURNING id",
    )
    .bind(organization)
    .bind(run.map(|(job, _)| job))
    .bind(run.map(|(_, number)| number))
    .bind(kind)
    .bind(days)
    .fetch_one(pool)
    .await
    .expect("insert alert");
    for status in deliveries {
        sqlx::query(
            "INSERT INTO deliveries (organization_id, alert_id, channel_name, provider, receiver,
                                     status, sent_at, created_at)
             SELECT organization_id, id, 'ops', 'telegram', '@ops_alerts', $2,
                    CASE WHEN $2 = 'sent' THEN created_at END, created_at
             FROM alerts WHERE id = $1",
        )
        .bind(id)
        .bind(status)
        .execute(pool)
        .await
        .expect("insert delivery");
    }
    id
}

async fn ids(pool: &PgPool, sql: &str) -> Vec<i64> {
    sqlx::query_scalar(sql).fetch_all(pool).await.expect("ids")
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn old_closed_rows_go_and_open_and_recent_rows_stay(pool: PgPool) {
    let org = organization(&pool).await;
    let busy = job(&pool, org, "busy").await;
    let old_ok = run(&pool, org, busy, "r1", Run::Ok { days: 120.0 }).await;
    let open_incident = run(
        &pool,
        org,
        busy,
        "r2",
        Run::Failed {
            days: 110.0,
            resolved: None,
        },
    )
    .await;
    let resolved = run(
        &pool,
        org,
        busy,
        "r3",
        Run::Failed {
            days: 108.0,
            resolved: Some(100.0),
        },
    )
    .await;
    // An incident that stayed open a long time and closed two days ago stays
    // in the history, with its alert.
    let recently_resolved = run(
        &pool,
        org,
        busy,
        "r3b",
        Run::Failed {
            days: 115.0,
            resolved: Some(2.0),
        },
    )
    .await;
    let removed = run(&pool, org, busy, "r4", Run::Removed { days: 105.0 }).await;
    let late_open = run(&pool, org, busy, "r5", Run::LateOpen { days: 100.0 }).await;
    let old_ok_2 = run(&pool, org, busy, "r6", Run::Ok { days: 100.0 }).await;
    let recent = run(&pool, org, busy, "r7", Run::Ok { days: 1.0 }).await;
    // A job that did not run for a long time keeps its newest closed run
    // that is not Removed, so that its status stays OK.
    let idle = job(&pool, org, "idle").await;
    let idle_oldest = run(&pool, org, idle, "s1", Run::Ok { days: 200.0 }).await;
    let idle_last = run(&pool, org, idle, "s2", Run::Ok { days: 150.0 }).await;
    let idle_removed = run(&pool, org, idle, "s3", Run::Removed { days: 140.0 }).await;

    // Old alerts go with their deliveries. The alerts of an open run or an
    // open incident stay, and so does an alert with a pending delivery.
    let old_alert = alert(&pool, org, Some((busy, old_ok)), 120.0, &["sent", "failed"]).await;
    let incident_alert = alert(&pool, org, Some((busy, open_incident)), 110.0, &["sent"]).await;
    let late_alert = alert(&pool, org, Some((busy, late_open)), 99.0, &["sent"]).await;
    let pending = alert(&pool, org, None, 100.0, &["sent", "pending"]).await;
    let no_delivery = alert(&pool, org, None, 95.0, &[]).await;
    let recent_alert = alert(&pool, org, Some((busy, recent)), 1.0, &["sent"]).await;
    let resolved_alert = alert(
        &pool,
        org,
        Some((busy, recently_resolved)),
        115.0,
        &["sent"],
    )
    .await;

    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(
        report,
        RetentionReport {
            deliveries: 2,
            alerts: 2,
            runs: 6,
            confirmations: 0,
            stopped: false,
        }
    );
    assert_eq!(
        ids(&pool, "SELECT id FROM runs ORDER BY id").await,
        [
            open_incident,
            recently_resolved,
            late_open,
            recent,
            idle_last
        ]
    );
    for gone in [
        old_ok,
        resolved,
        removed,
        old_ok_2,
        idle_oldest,
        idle_removed,
    ] {
        assert!(
            !ids(&pool, "SELECT id FROM runs").await.contains(&gone),
            "run {gone}"
        );
    }
    assert_eq!(
        ids(&pool, "SELECT id FROM alerts ORDER BY id").await,
        [
            incident_alert,
            late_alert,
            pending,
            recent_alert,
            resolved_alert
        ]
    );
    assert!(
        !ids(&pool, "SELECT id FROM alerts")
            .await
            .contains(&old_alert)
    );
    assert!(
        !ids(&pool, "SELECT id FROM alerts")
            .await
            .contains(&no_delivery)
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM deliveries").await, 6);
    // The job status that the runs give stays the same.
    let status: String = sqlx::query_scalar(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM runs WHERE job_id = $1 AND ended_at IS NOT NULL
                                  AND state <> 'removed') THEN 'ok' ELSE 'new' END",
    )
    .bind(idle)
    .fetch_one(&pool)
    .await
    .expect("status");
    assert_eq!(status, "ok");
    // A second cycle finds nothing.
    assert_eq!(
        run_cycle(&pool, DAYS).await.expect("retention cycle"),
        RetentionReport::default()
    );
    // A shorter retention deletes newer rows too, but never the newest
    // closed run of a job: "r8" stays; "r7" and "r3b" go with their alerts.
    sqlx::query("UPDATE runs SET ended_at = clock_timestamp() - interval '3 days' WHERE id = $1")
        .bind(recent)
        .execute(&pool)
        .await
        .expect("age run");
    let newest = run(&pool, org, busy, "r8", Run::Ok { days: 2.0 }).await;
    let report = run_cycle(&pool, 1).await.expect("retention cycle");
    assert_eq!((report.runs, report.alerts, report.deliveries), (2, 2, 2));
    assert_eq!(
        ids(&pool, "SELECT id FROM runs ORDER BY id").await,
        [open_incident, late_open, idle_last, newest]
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn retention_deletes_in_batches_and_stops_at_the_signal(pool: PgPool) {
    let org = organization(&pool).await;
    let busy = job(&pool, org, "busy").await;
    let total = 2 * BATCH_SIZE + 500;
    sqlx::query(
        "INSERT INTO runs (organization_id, job_id, run_id, state, started_at,
                           expected_duration_seconds, deadline, ended_at, end_reason)
         SELECT $1, $2, 'r' || n, 'ok', clock_timestamp() - interval '100 days', 60,
                clock_timestamp() - interval '100 days',
                clock_timestamp() - interval '100 days' + n * interval '1 second', 'success'
         FROM generate_series(1, $3) AS n",
    )
    .bind(org)
    .bind(busy)
    .bind(total)
    .execute(&pool)
    .await
    .expect("insert runs");
    // A stop before the first batch deletes nothing.
    let (stopper, stop) = tokio::sync::watch::channel(true);
    let report = run_cycle_until(&pool, DAYS, &stop)
        .await
        .expect("retention cycle");
    assert!(report.stopped);
    assert_eq!(report.runs, 0);
    drop(stopper);
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.runs, u64::try_from(total - 1).expect("count"));
    // The newest run stays.
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT run_id FROM runs")
            .fetch_all(&pool)
            .await
            .expect("runs"),
        [format!("r{total}")]
    );
}

/// Insert a confirmation row. `secret_days`: the end of its secret, in days
/// from now (negative: in the past), or `None` for no secret.
async fn confirmation(
    pool: &PgPool,
    organization: i64,
    provider: &str,
    receiver: &str,
    confirmed: bool,
    secret_days: Option<f64>,
) {
    sqlx::query(
        "INSERT INTO receiver_confirmations (organization_id, provider, receiver, token_hash,
                                             sent_at, expires_at, confirmed_at, created_at)
         SELECT $1, $2, $3,
                CASE WHEN $5::float8 IS NOT NULL THEN sha256(convert_to($3, 'UTF8')) END,
                expires - interval '7 days', expires,
                CASE WHEN $4 THEN clock_timestamp() - interval '200 days' END,
                clock_timestamp() - interval '200 days'
         FROM (SELECT clock_timestamp() + $5::float8 * interval '1 day' AS expires) AS t",
    )
    .bind(organization)
    .bind(provider)
    .bind(receiver)
    .bind(confirmed)
    .bind(secret_days)
    .execute(pool)
    .await
    .expect("insert confirmation");
}

async fn confirmation_rows(pool: &PgPool) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT receiver, unused_since IS NOT NULL FROM receiver_confirmations ORDER BY receiver",
    )
    .fetch_all(pool)
    .await
    .expect("confirmations")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn retention_keeps_the_confirmations_that_are_necessary(pool: PgPool) {
    let org = organization(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers) VALUES
             ($1, 'mail', 'email',
              ARRAY[' Old@Example.com', 'new@example.com', 'confirmed@example.com']),
             ($1, 'phone', 'whatsapp', ARRAY['+5511999990000'])",
    )
    .bind(org)
    .execute(&pool)
    .await
    .expect("insert channels");
    // Not confirmed, and the secret ended 100 days ago: it goes, also for
    // a current receiver (it gets the same state: not confirmed).
    confirmation(&pool, org, "email", "old@example.com", false, Some(-100.0)).await;
    // Not confirmed, with a secret that still works: it stays.
    confirmation(&pool, org, "email", "new@example.com", false, Some(5.0)).await;
    // Confirmed, in a channel: it stays.
    confirmation(&pool, org, "email", "confirmed@example.com", true, None).await;
    // Confirmed, in no channel: it stays for `retention_days` more.
    confirmation(&pool, org, "email", "gone@example.com", true, None).await;
    // Not confirmed, with no secret, made 200 days ago: it goes.
    confirmation(&pool, org, "email", "nothing@example.com", false, None).await;
    // Not confirmed, the secret ended long ago, but a wrong code in the last
    // 24 hours: the code limit counts it, so it stays.
    confirmation(
        &pool,
        org,
        "whatsapp",
        "+5511999990000",
        false,
        Some(-100.0),
    )
    .await;
    sqlx::query(
        "UPDATE receiver_confirmations
         SET failed_attempts = 2, failed_since = clock_timestamp() - interval '1 hour'
         WHERE provider = 'whatsapp'",
    )
    .execute(&pool)
    .await
    .expect("wrong codes");

    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 2);
    assert_eq!(
        confirmation_rows(&pool).await,
        [
            ("+5511999990000".to_string(), false),
            ("confirmed@example.com".to_string(), false),
            ("gone@example.com".to_string(), true),
            ("new@example.com".to_string(), false),
        ]
    );

    // A receiver that comes back loses its mark.
    sqlx::query(
        "UPDATE channels SET receivers = receivers || 'GONE@example.com'::text WHERE name = 'mail'",
    )
    .execute(&pool)
    .await
    .expect("add receiver");
    sqlx::query(
        "UPDATE receiver_confirmations SET unused_since = clock_timestamp() - interval '100 days'",
    )
    .execute(&pool)
    .await
    .expect("old mark");
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 0);
    assert!(
        confirmation_rows(&pool)
            .await
            .iter()
            .all(|(_, unused)| !unused)
    );

    // A receiver that left the channels `retention_days` ago goes, also when
    // it is confirmed.
    sqlx::query("UPDATE channels SET receivers = ARRAY['new@example.com'] WHERE name = 'mail'")
        .execute(&pool)
        .await
        .expect("remove receivers");
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 0);
    sqlx::query(
        "UPDATE receiver_confirmations SET unused_since = clock_timestamp() - interval '91 days'
         WHERE unused_since IS NOT NULL",
    )
    .execute(&pool)
    .await
    .expect("old mark");
    // A channel change in progress (it holds the organization row) adds
    // "confirmed@example.com" again: the task skips the organization until
    // the change commits, so the receiver keeps its confirmation.
    let mut change = pool.begin().await.expect("begin");
    sqlx::query("SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE")
        .bind(org)
        .execute(&mut *change)
        .await
        .expect("lock organization");
    sqlx::query(
        "UPDATE channels SET receivers = receivers || 'confirmed@example.com'::text
         WHERE name = 'mail'",
    )
    .execute(&mut *change)
    .await
    .expect("add receiver");
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 0);
    change.commit().await.expect("commit");
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 1);
    assert_eq!(
        confirmation_rows(&pool).await,
        [
            ("+5511999990000".to_string(), false),
            ("confirmed@example.com".to_string(), false),
            ("new@example.com".to_string(), false),
        ]
    );
    // The wrong code ends: the row of the WhatsApp receiver goes too (its
    // secret ended long ago).
    sqlx::query(
        "UPDATE receiver_confirmations SET failed_since = clock_timestamp() - interval '25 hours'",
    )
    .execute(&pool)
    .await
    .expect("old wrong code");
    let report = run_cycle(&pool, DAYS).await.expect("retention cycle");
    assert_eq!(report.confirmations, 1);
}
