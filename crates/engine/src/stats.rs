//! The install stats from the database (docs/proposals/observability.md,
//! section 4.4): the due runs and the checker lag, the open runs, the
//! pending deliveries and the dispatcher lag. The metrics listener reads them
//! on a scrape (`Metrics::refresh_install_stats`), and `cronchk status`
//! prints them.
//!
//! Each read is a read-only transaction with a statement time limit of 2 s.
//! The queries read the partial indexes `runs_due`, `runs_repeat`, `runs_open`
//! and the pending-delivery indexes, so they do not read the closed history.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// The longest time of a full stats read, also to get a connection: a
/// database that does not answer gives an error in this time.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// The pending deliveries of one provider.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderQueue {
    /// The provider name, as in the deliveries.
    pub provider: String,
    /// The deliveries with the status `pending`.
    pub pending: i64,
    /// The age in seconds of the oldest pending delivery, from its
    /// `created_at` (it includes the retry waits).
    pub oldest_age_seconds: f64,
}

/// The install stats at one database time.
#[derive(Clone, Debug, PartialEq)]
pub struct InstallStats {
    /// The database time of the read.
    pub db_now: DateTime<Utc>,
    /// Running runs after their deadline.
    pub due_deadline: i64,
    /// Open Late runs with a due repeat alarm.
    pub due_repeat: i64,
    /// The database time minus the oldest deadline of a Running run, in
    /// seconds. 0 when no deadline has passed.
    pub deadline_lag_seconds: f64,
    /// The database time minus the oldest next alarm time of an open Late
    /// run, in seconds. 0 when no repeat alarm is due.
    pub repeat_lag_seconds: f64,
    /// Open runs in the state `running`.
    pub open_running: i64,
    /// Open runs in the state `late`.
    pub open_late: i64,
    /// The pending deliveries of each provider, by provider name.
    pub providers: Vec<ProviderQueue>,
    /// The database time minus the oldest next attempt time of the due
    /// deliveries with no lease, in seconds. 0 when none is due.
    pub dispatcher_lag_seconds: f64,
}

/// Read the install stats. A database that does not answer gives an error
/// after `READ_TIMEOUT`.
pub async fn read(pool: &PgPool) -> Result<InstallStats, sqlx::Error> {
    with_timeout(async {
        let mut tx = begin_read(pool).await?;
        let stats = install_stats(&mut tx).await?;
        tx.commit().await?;
        Ok(stats)
    })
    .await
}

/// Read the install stats and the last hour in one snapshot, for
/// `cronchk status`: all lines describe the same moment.
pub async fn read_status(pool: &PgPool) -> Result<(InstallStats, LastHour), sqlx::Error> {
    with_timeout(async {
        let mut tx = begin_read(pool).await?;
        sqlx::query!("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await?;
        let stats = install_stats(&mut tx).await?;
        let last_hour = last_hour(&mut tx).await?;
        tx.commit().await?;
        Ok((stats, last_hour))
    })
    .await
}

/// The error `PoolTimedOut` after `READ_TIMEOUT`.
async fn with_timeout<T>(
    read: impl std::future::Future<Output = Result<T, sqlx::Error>>,
) -> Result<T, sqlx::Error> {
    tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .unwrap_or(Err(sqlx::Error::PoolTimedOut))
}

/// A read-only transaction with a statement time limit of 2 s.
async fn begin_read(
    pool: &PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query!("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await?;
    sqlx::query!("SET LOCAL statement_timeout = '2s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn install_stats(tx: &mut sqlx::PgConnection) -> Result<InstallStats, sqlx::Error> {
    // `now()` is the start of the transaction: one time for all queries.
    let runs = sqlx::query!(
        r#"SELECT now() AS "db_now!",
                  (SELECT count(*) FROM runs
                   WHERE state = 'running' AND deadline <= now()) AS "due_deadline!",
                  (SELECT count(*) FROM runs
                   WHERE state = 'late' AND ended_at IS NULL AND next_alarm_at <= now())
                      AS "due_repeat!",
                  COALESCE(GREATEST(0, EXTRACT(EPOCH FROM now() -
                      (SELECT min(deadline) FROM runs WHERE state = 'running')))::float8, 0)
                      AS "deadline_lag!",
                  COALESCE(GREATEST(0, EXTRACT(EPOCH FROM now() -
                      (SELECT min(next_alarm_at) FROM runs
                       WHERE state = 'late' AND ended_at IS NULL)))::float8, 0)
                      AS "repeat_lag!""#
    )
    .fetch_one(&mut *tx)
    .await?;
    let open = sqlx::query!(
        r#"SELECT state AS "state!", count(*) AS "count!"
           FROM runs WHERE ended_at IS NULL GROUP BY state"#
    )
    .fetch_all(&mut *tx)
    .await?;
    let deliveries = sqlx::query!(
        r#"SELECT provider AS "provider!", count(*) AS "pending!",
                  GREATEST(0, EXTRACT(EPOCH FROM now() - min(created_at)))::float8
                      AS "oldest_age!",
                  GREATEST(0, EXTRACT(EPOCH FROM now() - min(next_attempt_at) FILTER (
                      WHERE next_attempt_at <= now()
                        AND (lease_until IS NULL OR lease_until <= now()))))::float8
                      AS due_age
           FROM deliveries WHERE status = 'pending'
           GROUP BY provider ORDER BY provider"#
    )
    .fetch_all(&mut *tx)
    .await?;
    let open_count = |state: &str| {
        open.iter()
            .find(|row| row.state == state)
            .map_or(0, |row| row.count)
    };
    Ok(InstallStats {
        db_now: runs.db_now,
        due_deadline: runs.due_deadline,
        due_repeat: runs.due_repeat,
        deadline_lag_seconds: runs.deadline_lag,
        repeat_lag_seconds: runs.repeat_lag,
        open_running: open_count("running"),
        open_late: open_count("late"),
        dispatcher_lag_seconds: deliveries
            .iter()
            .filter_map(|row| row.due_age)
            .fold(0.0, f64::max),
        providers: deliveries
            .into_iter()
            .map(|row| ProviderQueue {
                provider: row.provider,
                pending: row.pending,
                oldest_age_seconds: row.oldest_age,
            })
            .collect(),
    })
}

/// The alerts and deliveries of the last hour, for the traffic and error
/// lines of `cronchk status`. The query reads the alerts by their time
/// (index `alerts_created`) and their deliveries by alert.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastHour {
    /// The alerts of each kind (`late`, `failed`, `recovered`, `test`).
    pub alerts: Vec<(String, i64)>,
    /// The alerts with no delivery that the delivery limit did not stop:
    /// nobody got them.
    pub unrouted_alerts: i64,
    /// The deliveries of these alerts, by status (`pending`, `sent`,
    /// `failed`).
    pub deliveries: Vec<(String, i64)>,
    /// The pending deliveries of these alerts that had an error (they wait
    /// for a retry).
    pub retrying: i64,
}

/// Read the alerts and deliveries of the last hour, in the transaction of
/// the caller.
async fn last_hour(tx: &mut sqlx::PgConnection) -> Result<LastHour, sqlx::Error> {
    let alerts = sqlx::query!(
        r#"SELECT a.kind AS "kind!", count(*) AS "count!",
                  count(*) FILTER (WHERE NOT a.delivery_limited AND NOT EXISTS
                      (SELECT 1 FROM deliveries d WHERE d.alert_id = a.id)) AS "unrouted!"
           FROM alerts a
           WHERE a.created_at > now() - interval '1 hour'
           GROUP BY a.kind ORDER BY a.kind"#
    )
    .fetch_all(&mut *tx)
    .await?;
    let deliveries = sqlx::query!(
        r#"SELECT d.status AS "status!", count(*) AS "count!",
                  count(*) FILTER (WHERE d.status = 'pending' AND d.last_error <> '')
                      AS "retrying!"
           FROM alerts a JOIN deliveries d ON d.alert_id = a.id
           WHERE a.created_at > now() - interval '1 hour'
           GROUP BY d.status ORDER BY d.status"#
    )
    .fetch_all(&mut *tx)
    .await?;
    Ok(LastHour {
        unrouted_alerts: alerts.iter().map(|row| row.unrouted).sum(),
        alerts: alerts
            .into_iter()
            .map(|row| (row.kind, row.count))
            .collect(),
        retrying: deliveries.iter().map(|row| row.retrying).sum(),
        deliveries: deliveries
            .into_iter()
            .map(|row| (row.status, row.count))
            .collect(),
    })
}

/// The text of `cronchk status`: one line for each Golden Signal of the
/// checker and of the dispatcher (latency, traffic, errors, saturation),
/// and the open runs. Times are whole seconds, rounded down.
pub fn render(stats: &InstallStats, last_hour: &LastHour) -> String {
    use std::fmt::Write;

    let seconds = |value: f64| crate::web::dashboard::span(value.max(0.0) as i64);
    let count_of = |items: &[(String, i64)], name: &str| {
        items
            .iter()
            .find(|(key, _)| key == name)
            .map_or(0, |(_, count)| *count)
    };
    let mut text = String::new();
    let _ = writeln!(
        text,
        "cronchk {}: install status at {} (database clock)",
        crate::VERSION,
        stats.db_now.format("%Y-%m-%dT%H:%M:%SZ")
    );
    let _ = writeln!(
        text,
        "Checker     latency     lag: {} (deadline), {} (repeat)",
        seconds(stats.deadline_lag_seconds),
        seconds(stats.repeat_lag_seconds)
    );
    let alerts = &last_hour.alerts;
    let _ = writeln!(
        text,
        "            traffic     alerts in the last hour: {} late, {} failed, {} recovered, {} test",
        count_of(alerts, "late"),
        count_of(alerts, "failed"),
        count_of(alerts, "recovered"),
        count_of(alerts, "test")
    );
    let _ = writeln!(
        text,
        "            errors      alerts with no channel in the last hour: {}",
        last_hour.unrouted_alerts
    );
    let _ = writeln!(
        text,
        "            saturation  due runs: {} (deadline), {} (repeat)",
        stats.due_deadline, stats.due_repeat
    );
    let _ = writeln!(
        text,
        "Runs        open: {} running, {} late",
        stats.open_running, stats.open_late
    );
    let _ = writeln!(
        text,
        "Dispatcher  latency     lag: {}",
        seconds(stats.dispatcher_lag_seconds)
    );
    let deliveries = &last_hour.deliveries;
    let _ = writeln!(
        text,
        "            traffic     deliveries of the alerts of the last hour: {} sent, {} pending, {} failed",
        count_of(deliveries, "sent"),
        count_of(deliveries, "pending"),
        count_of(deliveries, "failed")
    );
    let _ = writeln!(
        text,
        "            errors      failed: {}, pending after an error: {}",
        count_of(deliveries, "failed"),
        last_hour.retrying
    );
    if stats.providers.is_empty() {
        let _ = writeln!(text, "            saturation  pending deliveries: 0");
    } else {
        let _ = writeln!(
            text,
            "            saturation  {:<10} {:<9} oldest pending",
            "provider", "pending"
        );
        for queue in &stats.providers {
            let _ = writeln!(
                text,
                "                        {:<10} {:<9} {}",
                queue.provider,
                queue.pending,
                seconds(queue.oldest_age_seconds)
            );
        }
    }
    text
}
