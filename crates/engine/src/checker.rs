//! The checker: it turns overdue runs Late and sends the Late alarms.
//!
//! PLAN.md, "Run state rules", rows "Deadline passes" and "Repeat time
//! comes", and notes 2 to 4, give the rules.
//!
//! Each cycle claims batches of jobs with `FOR UPDATE SKIP LOCKED`, so two
//! checkers (on two engine instances) never take the same job. Lock order is
//! the same as for pings: first the job rows, then their runs in run number
//! order. Each batch is one transaction, with the database clock read once
//! after the locks.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use sqlx::{Connection, PgConnection, PgPool};
use tokio::sync::watch;
use tracing::Instrument;

use crate::alerts::{AlertKind, NewAlert, WrittenAlert, write_alert};
use crate::limits::Limits;
use crate::metrics::{CycleResult, Metrics};
use crate::runs::{MIN_REPEAT_SECONDS, StoreError, clock, refresh_job_status};
use crate::tasks::AbortOnDrop;

/// The maximum number of jobs in one batch. A batch holds the locks of its
/// jobs until it commits, so pings for these jobs wait. A small batch keeps
/// this wait short.
pub const BATCH_SIZE: i64 = 100;

/// The longest time of one cycle. A cycle with a large backlog stops after
/// this time, and the next cycle continues. This keeps the time of the last
/// completed cycle current for the watchdog (its window is 30 s).
const CYCLE_TIME_BUDGET: Duration = Duration::from_secs(15);

/// What one cycle did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CycleReport {
    /// The number of jobs that the cycle claimed.
    pub jobs: usize,
    /// The number of runs that turned Late.
    pub turned_late: usize,
    /// The number of Late alarms written.
    pub alarms: usize,
    /// The number of Late alarms with no delivery (no routed channel).
    pub unrouted_alarms: usize,
    /// The number of jobs that failed. They stay due for the next cycle.
    pub failed_jobs: usize,
    /// True when the stop signal ended the cycle before all due jobs were
    /// checked.
    pub stopped: bool,
    /// True when the cycle used its time budget (`CYCLE_TIME_BUDGET`). The
    /// next cycle continues.
    pub budget_used: bool,
}

/// The health of the checker, for the watchdog.
#[derive(Debug, Default)]
pub struct CheckerHealth {
    last_cycle: Mutex<Option<Instant>>,
}

impl CheckerHealth {
    /// The time since the last completed cycle, or `None` before the first one.
    pub fn since_last_cycle(&self) -> Option<Duration> {
        self.last_cycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|at| at.elapsed())
    }

    /// Record a completed cycle now.
    pub fn record_cycle(&self) {
        self.record_cycle_at(Instant::now());
    }

    /// Record a completed cycle at `at` (tests use a time in the past).
    pub fn record_cycle_at(&self, at: Instant) {
        *self.last_cycle.lock().unwrap_or_else(|e| e.into_inner()) = Some(at);
    }
}

/// Run cycles every `interval` until `stop` turns true. The stop takes
/// effect before the next batch.
///
/// Each cycle runs in its own task, so a panic in a cycle is logged and the
/// next cycle runs as usual.
pub async fn run(
    pool: PgPool,
    interval: Duration,
    limits: Limits,
    health: Arc<CheckerHealth>,
    metrics: Arc<Metrics>,
    mut stop: watch::Receiver<bool>,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break,
            _ = ticker.tick() => {}
        }
        let started = Instant::now();
        let cycle_pool = pool.clone();
        let cycle_stop = stop.clone();
        // Each line of the cycle (the lines of the cycle task too) is in
        // this span.
        let span = tracing::info_span!("checker_cycle");
        // The guard stops the cycle task when this task stops (for example an
        // abort at the stop), so the batch transaction rolls back.
        let mut task = AbortOnDrop(tokio::spawn(
            async move { cycle(&cycle_pool, BATCH_SIZE, &limits, &cycle_stop).await }
                .instrument(span.clone()),
        ));
        let result = (&mut task.0).await;
        span.in_scope(|| record_cycle(&health, &metrics, result, started.elapsed()));
    }
    tracing::info!("checker stopped");
}

/// Record a completed cycle for the watchdog, count the cycle and what its
/// committed batches wrote, and log the result.
fn record_cycle(
    health: &CheckerHealth,
    metrics: &Metrics,
    result: Result<(CycleReport, Option<StoreError>), tokio::task::JoinError>,
    elapsed: Duration,
) {
    // A failed cycle can have batches that committed before the error.
    if let Ok((report, _)) = &result {
        let routed = report.alarms.saturating_sub(report.unrouted_alarms);
        metrics.runs_late(count(report.turned_late));
        metrics.checker_job_errors(count(report.failed_jobs));
        metrics.alerts_written(AlertKind::Late, true, count(routed));
        metrics.alerts_written(AlertKind::Late, false, count(report.unrouted_alarms));
    }
    let cycle_result = match &result {
        Ok((_, Some(_))) => CycleResult::Failed,
        Ok((report, None)) if report.stopped => CycleResult::Stopped,
        Ok((report, None)) if report.budget_used => CycleResult::BudgetUsed,
        Ok((_, None)) => CycleResult::Completed,
        Err(_) => CycleResult::Panicked,
    };
    metrics.checker_cycle(cycle_result, elapsed);
    match result {
        Ok((report, None)) => {
            // A completed cycle counts, also with failed jobs: one bad job
            // must not make the watchdog report the install as down. The
            // failed jobs are logged.
            if !report.stopped {
                health.record_cycle();
            }
            if report.failed_jobs > 0 {
                tracing::warn!(
                    failed_jobs = report.failed_jobs,
                    "the checker cycle could not check some jobs"
                );
            }
            if report.turned_late > 0 || report.alarms > 0 {
                tracing::info!(
                    jobs = report.jobs,
                    turned_late = report.turned_late,
                    alarms = report.alarms,
                    "checker cycle"
                );
            }
        }
        Ok((_, Some(error))) => tracing::error!(error = %error, "checker cycle failed"),
        Err(error) => tracing::error!(error = %error, "the checker cycle stopped with a panic"),
    }
}

/// A number of runs, jobs or alerts as a counter value.
fn count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// One cycle: claim batches of due jobs until no job is due. The alarms obey
/// the daily delivery limit of `limits`.
pub async fn run_cycle(
    pool: &PgPool,
    batch_size: i64,
    limits: &Limits,
) -> Result<CycleReport, StoreError> {
    let (_keep, never) = watch::channel(false);
    run_cycle_until(pool, batch_size, limits, &never).await
}

/// One cycle that also stops before the next batch when `stop` turns true.
pub async fn run_cycle_until(
    pool: &PgPool,
    batch_size: i64,
    limits: &Limits,
    stop: &watch::Receiver<bool>,
) -> Result<CycleReport, StoreError> {
    match cycle(pool, batch_size, limits, stop).await {
        (report, None) => Ok(report),
        (_, Some(error)) => Err(error),
    }
}

/// One cycle. Give the report of the batches that committed, and the error
/// that stopped the cycle, if any.
async fn cycle(
    pool: &PgPool,
    batch_size: i64,
    limits: &Limits,
    stop: &watch::Receiver<bool>,
) -> (CycleReport, Option<StoreError>) {
    if batch_size < 1 {
        let error = StoreError::Invalid("the batch size must be 1 or more".to_string());
        return (CycleReport::default(), Some(error));
    }
    let started = Instant::now();
    let mut report = CycleReport::default();
    // Jobs that failed in this cycle stay due. Do not claim them again in
    // this cycle, so that the cycle ends. The next cycle tries them again.
    let mut failed: Vec<i64> = Vec::new();
    loop {
        if *stop.borrow() {
            report.stopped = true;
            break;
        }
        if started.elapsed() >= CYCLE_TIME_BUDGET {
            tracing::warn!("the checker cycle used all its time; the next cycle continues");
            report.budget_used = true;
            break;
        }
        let failed_before = failed.len();
        let batch = match run_batch(pool, batch_size, limits, &mut failed).await {
            Ok(batch) => batch,
            // A commit error of one job rolls back its batch. The job is in
            // `failed` now: try the batch again without it.
            Err(error) if failed.len() > failed_before => {
                tracing::error!(error = %error, "a checker batch rolled back");
                continue;
            }
            Err(error) => {
                report.failed_jobs = failed.len();
                return (report, Some(error));
            }
        };
        report.jobs += batch.jobs;
        report.turned_late += batch.turned_late;
        report.alarms += batch.alarms;
        report.unrouted_alarms += batch.unrouted_alarms;
        // Each checked job leaves the due set, and failed jobs are excluded,
        // so an empty batch means that no more jobs are due (or that other
        // checkers hold them).
        if batch.jobs == 0 {
            break;
        }
    }
    report.failed_jobs = failed.len();
    (report, None)
}

/// A run that the checker changes.
struct DueRun {
    id: i64,
    job_id: i64,
    organization_id: i64,
    run_id: String,
    state: String,
    started_at: DateTime<Utc>,
    expected_duration_seconds: i32,
    host: String,
    alarm_count: i32,
    job_name: String,
    paused: bool,
    alarm_limit: i32,
}

/// Claim and check one batch. Add the jobs that fail to `failed`.
async fn run_batch(
    pool: &PgPool,
    batch_size: i64,
    limits: &Limits,
    failed: &mut Vec<i64>,
) -> Result<CycleReport, StoreError> {
    let mut tx = pool.begin().await?;
    // Claim the jobs with a due run. Each subquery reads its index (due runs,
    // due repeat alarms) in time order and stops at the batch size, so a
    // batch does not read the full due set. The subqueries compare with
    // `now()` (the start of this short transaction), because an index
    // condition cannot use the volatile `clock_timestamp()`. Jobs that
    // another transaction holds (a ping, or another checker) are skipped.
    let jobs = sqlx::query_scalar!(
        "SELECT j.id FROM jobs j
         WHERE j.id IN (
             (SELECT r.job_id FROM runs r
              WHERE r.state = 'running' AND r.deadline <= now()
                AND NOT (r.job_id = ANY($2))
              ORDER BY r.deadline
              LIMIT $1)
             UNION
             (SELECT r.job_id FROM runs r JOIN jobs owner ON owner.id = r.job_id
              WHERE r.state = 'late' AND r.ended_at IS NULL
                AND r.next_alarm_at <= now() AND NOT owner.paused
                AND NOT (r.job_id = ANY($2))
              ORDER BY r.next_alarm_at
              LIMIT $1)
         )
         ORDER BY j.id
         LIMIT $1
         FOR UPDATE OF j SKIP LOCKED",
        batch_size,
        &failed[..],
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut report = CycleReport {
        jobs: jobs.len(),
        ..CycleReport::default()
    };
    if jobs.is_empty() {
        tx.commit().await?;
        return Ok(report);
    }
    let now = clock(&mut tx).await?;

    // Lock the due runs of the claimed jobs, in job and run number order.
    let runs = sqlx::query_as!(
        DueRun,
        "SELECT r.id, r.job_id, r.organization_id, r.run_id, r.state, r.started_at,
                r.expected_duration_seconds, r.host, r.alarm_count,
                j.name AS job_name, j.paused, j.alarm_limit
         FROM runs r JOIN jobs j ON j.id = r.job_id
         WHERE r.job_id = ANY($1)
           AND ((r.state = 'running' AND r.deadline <= $2)
                OR (r.state = 'late' AND r.ended_at IS NULL AND r.next_alarm_at <= $2
                    AND NOT j.paused))
         ORDER BY r.job_id, r.id
         FOR UPDATE OF r",
        &jobs,
        now,
    )
    .fetch_all(&mut *tx)
    .await?;

    // Check the jobs in organization order: each alarm takes the delivery
    // lock of its organization until the commit (`write_alert`), so two
    // checkers take these locks in the same order and cannot deadlock on
    // them. A job
    // with no due run left (a ping closed it after the claim) is not in the
    // list: nothing to do.
    let mut order: Vec<(i64, i64)> = runs
        .iter()
        .map(|run| (run.organization_id, run.job_id))
        .collect();
    order.sort_unstable();
    order.dedup();

    // Each job has its own savepoint. A job that fails is logged and
    // skipped, so it cannot stop the alarms of the other jobs.
    for (_, job_id) in order {
        let job_runs: Vec<&DueRun> = runs.iter().filter(|run| run.job_id == job_id).collect();
        let mut savepoint = tx.begin().await?;
        match check_job(&mut savepoint, job_id, &job_runs, now, limits).await {
            Ok(job_report) => {
                if let Err(error) = savepoint.commit().await {
                    failed.push(job_id);
                    return Err(error.into());
                }
                report.turned_late += job_report.turned_late;
                report.alarms += job_report.alarms;
                report.unrouted_alarms += job_report.unrouted_alarms;
            }
            Err(error) => {
                if let Err(rollback_error) = savepoint.rollback().await {
                    failed.push(job_id);
                    return Err(rollback_error.into());
                }
                failed.push(job_id);
                tracing::error!(job_id, error = %error, "the checker cannot check a job");
            }
        }
    }
    tx.commit().await?;
    Ok(report)
}

/// Apply the due runs of one job, then write the job status.
async fn check_job(
    connection: &mut PgConnection,
    job_id: i64,
    runs: &[&DueRun],
    now: DateTime<Utc>,
    limits: &Limits,
) -> Result<CycleReport, StoreError> {
    let mut report = CycleReport::default();
    for run in runs {
        if run.state == "running" {
            report.turned_late += 1;
            if run.paused {
                // Note 4: a paused job sends no alarm. The run waits with no
                // alarm count and no next alarm time until the job resumes.
                sqlx::query!("UPDATE runs SET state = 'late' WHERE id = $1", run.id)
                    .execute(&mut *connection)
                    .await?;
                continue;
            }
        }
        if let Some(alarm) = send_alarm(connection, run, now, limits).await? {
            report.alarms += 1;
            if !alarm.routed() {
                report.unrouted_alarms += 1;
            }
        }
    }
    refresh_job_status(connection, job_id).await?;
    Ok(report)
}

/// Write the next Late alarm of a run and schedule the repeat. Return the
/// alarm, or `None` when the run is at its alarm limit.
async fn send_alarm(
    connection: &mut PgConnection,
    run: &DueRun,
    now: DateTime<Utc>,
    limits: &Limits,
) -> Result<Option<WrittenAlert>, StoreError> {
    let alarm_number = run.alarm_count + 1;
    if alarm_number > run.alarm_limit {
        // `set_alarm_limit` and `set_paused` keep a due run below the limit,
        // so this is a broken rule. Log it, and stop the alarms of the run.
        tracing::error!(
            run_number = run.id,
            alarm_count = run.alarm_count,
            alarm_limit = run.alarm_limit,
            "a due run is at its alarm limit; the checker stops its alarms"
        );
        sqlx::query!(
            "UPDATE runs SET state = 'late', next_alarm_at = NULL WHERE id = $1",
            run.id
        )
        .execute(&mut *connection)
        .await?;
        return Ok(None);
    }
    // Note 3: the repeat time is the last alarm plus the expected duration,
    // with a minimum of 1 minute.
    let repeat_seconds = run.expected_duration_seconds.max(MIN_REPEAT_SECONDS);
    let more = alarm_number < run.alarm_limit;
    sqlx::query!(
        "UPDATE runs SET state = 'late', alarm_count = $2, last_alarm_at = $3::timestamptz,
                         next_alarm_at = CASE WHEN $4::bool
                                              THEN $3::timestamptz + $5::int * interval '1 second'
                                         END
         WHERE id = $1",
        run.id,
        alarm_number,
        now,
        more,
        repeat_seconds,
    )
    .execute(&mut *connection)
    .await?;
    let alarm = write_alert(
        connection,
        &NewAlert {
            organization_id: run.organization_id,
            job_id: Some(run.job_id),
            run_number: Some(run.id),
            kind: AlertKind::Late,
            alarm_number: Some(alarm_number),
            details: json!({
                "job": run.job_name,
                "run_id": run.run_id,
                "started_at": run.started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                "expected_duration_seconds": run.expected_duration_seconds,
                "host": run.host,
                "alarm_number": alarm_number,
                "alarm_limit": run.alarm_limit,
            }),
            created_at: now,
            channel_id: None,
        },
        limits,
    )
    .await?;
    Ok(Some(alarm))
}
