//! The retention task (security F03): it deletes old rows, so that the
//! database does not grow for ever.
//!
//! Once each hour (the first cycle comes one minute after the start), the
//! task deletes in small batches. Each batch is one short statement:
//!
//! 1. The deliveries of the old alerts, then the old alerts. An alert is old
//!    when it is older than `retention_days`, has no pending delivery, and
//!    its run (if it has one) is old too.
//! 2. The old runs: closed, with no open incident (a Failed run with
//!    `incident_resolved_at IS NULL`), and closed and resolved more than
//!    `retention_days` ago (a Failed run whose incident closed last week
//!    stays). For each job, the newest closed run that is not Removed stays,
//!    so that the job status (PLAN.md, "Run state rules", note 6) and the
//!    last run on the job page do not change.
//! 3. The receiver confirmations (security F02) that are not necessary:
//!    a row that is not confirmed and whose secret ended more than
//!    `retention_days` ago (or that has no secret and is older); and a row
//!    of a receiver that no channel of the organization has had for
//!    `retention_days` (`unused_since`, which this task sets and clears). A
//!    row with a wrong WhatsApp code in the last 24 hours stays, because the
//!    code limit counts it. The confirmed rows of current receivers stay.
//!
//! Locks: each batch locks its rows with `FOR UPDATE SKIP LOCKED`, so the
//! task never waits for a row that another transaction holds: the next
//! cycle deletes it. The confirmations step first takes a share lock of the
//! organizations (`FOR SHARE SKIP LOCKED`), so that it never deletes the row
//! of a receiver that a channel change in progress adds again. The task takes no job lock. It changes no row that the
//! job lock protects: pings and the checker change only open runs and open
//! incidents, and a job delete (which locks all runs of its job) only makes
//! the task skip these runs.
//!
//! Time: the cutoff comes from the database clock, read once for each cycle.

use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use tokio::sync::watch;
use tracing::Instrument;

use crate::confirmations::CODE_ATTEMPT_HOURS;
use crate::tasks::AbortOnDrop;

/// The default of `retention_days`.
pub const DEFAULT_RETENTION_DAYS: u32 = 90;

/// The most rows that one statement deletes or changes.
pub const BATCH_SIZE: i64 = 1_000;

/// The time between two cycles.
pub const INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The wait before the first cycle, so that the cycle does not add load to
/// the start.
const FIRST_DELAY: Duration = Duration::from_secs(60);

/// What one cycle deleted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RetentionReport {
    pub deliveries: u64,
    pub alerts: u64,
    pub runs: u64,
    pub confirmations: u64,
    /// True when the stop signal ended the cycle before all old rows were
    /// deleted.
    pub stopped: bool,
}

impl RetentionReport {
    fn total(&self) -> u64 {
        self.deliveries + self.alerts + self.runs + self.confirmations
    }
}

/// Run a cycle each `INTERVAL` until `stop` turns true. The stop takes
/// effect before the next batch.
///
/// Each cycle runs in its own task, so a panic in a cycle is logged and the
/// next cycle runs as usual.
pub async fn run(pool: PgPool, retention_days: u32, mut stop: watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + FIRST_DELAY, INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break,
            _ = ticker.tick() => {}
        }
        let cycle_pool = pool.clone();
        let cycle_stop = stop.clone();
        let span = tracing::info_span!("retention_cycle");
        // The guard stops the cycle task when this task stops (for example
        // an abort at the stop).
        let mut cycle = AbortOnDrop(tokio::spawn(
            async move { run_cycle_until(&cycle_pool, retention_days, &cycle_stop).await }
                .instrument(span.clone()),
        ));
        let result = (&mut cycle.0).await;
        span.in_scope(|| match result {
            Ok(Ok(report)) if report.total() > 0 => tracing::info!(
                deliveries = report.deliveries,
                alerts = report.alerts,
                runs = report.runs,
                confirmations = report.confirmations,
                stopped = report.stopped,
                "retention cycle"
            ),
            Ok(Ok(_)) => {}
            Ok(Err(error)) => tracing::error!(error = %error, "retention cycle failed"),
            Err(error) => {
                tracing::error!(error = %error, "the retention cycle stopped with a panic")
            }
        });
    }
    tracing::info!("retention stopped");
}

/// One cycle: delete the old rows (see the module notes) until none is
/// left.
pub async fn run_cycle(pool: &PgPool, retention_days: u32) -> Result<RetentionReport, sqlx::Error> {
    let (_keep, never) = watch::channel(false);
    run_cycle_until(pool, retention_days, &never).await
}

/// The steps of a cycle, in order.
#[derive(Clone, Copy, Debug)]
enum Step {
    Deliveries,
    Alerts,
    Runs,
    MarkUnused,
    ClearUnused,
    Confirmations,
}

/// The times of one cycle, from the database clock.
struct Times {
    now: DateTime<Utc>,
    /// Rows older than this time are old.
    cutoff: DateTime<Utc>,
    /// A wrong WhatsApp code after this time still counts.
    code_period_start: DateTime<Utc>,
}

/// One cycle that also stops before the next batch when `stop` turns true.
pub async fn run_cycle_until(
    pool: &PgPool,
    retention_days: u32,
    stop: &watch::Receiver<bool>,
) -> Result<RetentionReport, sqlx::Error> {
    let now = sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(pool)
        .await?;
    let times = Times {
        now,
        cutoff: now - chrono::Duration::days(i64::from(retention_days)),
        code_period_start: now - chrono::Duration::hours(CODE_ATTEMPT_HOURS),
    };
    let mut report = RetentionReport::default();
    for step in [
        Step::Deliveries,
        Step::Alerts,
        Step::Runs,
        Step::MarkUnused,
        Step::ClearUnused,
        Step::Confirmations,
    ] {
        loop {
            if *stop.borrow() {
                report.stopped = true;
                return Ok(report);
            }
            let changed = batch(pool, step, &times).await?;
            match step {
                Step::Deliveries => report.deliveries += changed,
                Step::Alerts => report.alerts += changed,
                Step::Runs => report.runs += changed,
                Step::MarkUnused | Step::ClearUnused => {}
                Step::Confirmations => report.confirmations += changed,
            }
            // A short batch is the last one. (The rows that a batch skips
            // because another transaction holds them wait for the next
            // cycle.)
            if changed < BATCH_SIZE.unsigned_abs() {
                break;
            }
        }
    }
    Ok(report)
}

/// One batch of a step. Return the number of rows that it deleted or
/// changed.
async fn batch(pool: &PgPool, step: Step, times: &Times) -> Result<u64, sqlx::Error> {
    let result = match step {
        // An alert of a run that is not old (an open run, an open incident,
        // or a run that closed or resolved after the cutoff) stays, with its
        // deliveries; so does an alert with a pending delivery.
        Step::Deliveries => {
            sqlx::query!(
                "DELETE FROM deliveries WHERE id IN (
                     SELECT d.id
                     FROM alerts a
                     JOIN deliveries d ON d.organization_id = a.organization_id
                                      AND d.alert_id = a.id
                     WHERE a.created_at < $1
                       AND NOT EXISTS (SELECT 1 FROM deliveries p
                                       WHERE p.alert_id = a.id AND p.status = 'pending')
                       AND NOT EXISTS (SELECT 1 FROM runs r
                                       WHERE r.organization_id = a.organization_id
                                         AND r.id = a.run_number
                                         AND (r.ended_at IS NULL
                                              OR (r.state = 'failed'
                                                  AND r.incident_resolved_at IS NULL)
                                              OR greatest(r.ended_at, r.incident_resolved_at)
                                                 >= $1))
                     LIMIT $2
                     FOR UPDATE OF d SKIP LOCKED)",
                times.cutoff,
                BATCH_SIZE,
            )
            .execute(pool)
            .await?
        }
        // The deliveries step deleted the deliveries of the old alerts. An
        // alert that still has a delivery stays.
        Step::Alerts => {
            sqlx::query!(
                "DELETE FROM alerts WHERE id IN (
                     SELECT a.id FROM alerts a
                     WHERE a.created_at < $1
                       AND NOT EXISTS (SELECT 1 FROM deliveries d WHERE d.alert_id = a.id)
                       AND NOT EXISTS (SELECT 1 FROM runs r
                                       WHERE r.organization_id = a.organization_id
                                         AND r.id = a.run_number
                                         AND (r.ended_at IS NULL
                                              OR (r.state = 'failed'
                                                  AND r.incident_resolved_at IS NULL)
                                              OR greatest(r.ended_at, r.incident_resolved_at)
                                                 >= $1))
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED)",
                times.cutoff,
                BATCH_SIZE,
            )
            .execute(pool)
            .await?
        }
        // A closed run with no open incident, closed and resolved before the
        // cutoff (`greatest` skips a NULL). It stays when it is the newest
        // closed run of its job that is not Removed: no newer run can make
        // it go, so two instances cannot delete both.
        Step::Runs => {
            sqlx::query!(
                "DELETE FROM runs WHERE id IN (
                     SELECT r.id FROM runs r
                     WHERE r.ended_at < $1
                       AND NOT (r.state = 'failed' AND r.incident_resolved_at IS NULL)
                       AND greatest(r.ended_at, r.incident_resolved_at) < $1
                       AND (r.state = 'removed'
                            OR EXISTS (SELECT 1 FROM runs newer
                                       WHERE newer.job_id = r.job_id AND newer.id > r.id
                                         AND newer.ended_at IS NOT NULL
                                         AND newer.state <> 'removed'))
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED)",
                times.cutoff,
                BATCH_SIZE,
            )
            .execute(pool)
            .await?
        }
        // The receivers that no channel of the organization has: the
        // routing key of each receiver of each channel (as in
        // `alerts::write_alert`).
        Step::MarkUnused => {
            sqlx::query!(
                "UPDATE receiver_confirmations SET unused_since = $1
                 WHERE (organization_id, provider, receiver) IN (
                     SELECT rc.organization_id, rc.provider, rc.receiver
                     FROM receiver_confirmations rc
                     WHERE rc.unused_since IS NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM channels c
                           CROSS JOIN LATERAL unnest(c.receivers) AS u(receiver)
                           WHERE c.organization_id = rc.organization_id
                             AND c.provider = rc.provider
                             AND CASE WHEN c.provider = 'email' THEN lower(btrim(u.receiver))
                                      ELSE btrim(u.receiver) END = rc.receiver)
                     LIMIT $2
                     FOR UPDATE SKIP LOCKED)",
                times.now,
                BATCH_SIZE,
            )
            .execute(pool)
            .await?
        }
        // A receiver that a channel has again.
        Step::ClearUnused => {
            sqlx::query!(
                "UPDATE receiver_confirmations SET unused_since = NULL
                 WHERE (organization_id, provider, receiver) IN (
                     SELECT rc.organization_id, rc.provider, rc.receiver
                     FROM receiver_confirmations rc
                     WHERE rc.unused_since IS NOT NULL
                       AND EXISTS (
                           SELECT 1 FROM channels c
                           CROSS JOIN LATERAL unnest(c.receivers) AS u(receiver)
                           WHERE c.organization_id = rc.organization_id
                             AND c.provider = rc.provider
                             AND CASE WHEN c.provider = 'email' THEN lower(btrim(u.receiver))
                                      ELSE btrim(u.receiver) END = rc.receiver)
                     LIMIT $1
                     FOR UPDATE SKIP LOCKED)",
                BATCH_SIZE,
            )
            .execute(pool)
            .await?
        }
        Step::Confirmations => return delete_confirmations(pool, times).await,
    };
    Ok(result.rows_affected())
}

/// Delete a batch of the receiver confirmations that are not necessary.
///
/// A row of an unused receiver is checked against the channels again, so
/// that a receiver that came back after the steps above keeps its row. A
/// channel change holds the organization row until its commit, so the batch
/// first takes a share lock of the organizations (and skips an organization
/// that a channel change holds). Then the delete, in a new statement, sees
/// each committed channel change, and no change can start before the
/// commit.
async fn delete_confirmations(pool: &PgPool, times: &Times) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let organizations = sqlx::query_scalar!(
        "SELECT o.id FROM organizations o
         WHERE o.id IN (
             SELECT rc.organization_id FROM receiver_confirmations rc
             WHERE (rc.failed_since IS NULL OR rc.failed_since <= $2)
               AND ((rc.confirmed_at IS NULL AND coalesce(rc.expires_at, rc.created_at) < $1)
                    OR rc.unused_since < $1))
         ORDER BY o.id
         LIMIT $3
         FOR SHARE OF o SKIP LOCKED",
        times.cutoff,
        times.code_period_start,
        BATCH_SIZE,
    )
    .fetch_all(&mut *tx)
    .await?;
    if organizations.is_empty() {
        tx.commit().await?;
        return Ok(0);
    }
    let deleted = sqlx::query!(
        "DELETE FROM receiver_confirmations
         WHERE (organization_id, provider, receiver) IN (
             SELECT rc.organization_id, rc.provider, rc.receiver
             FROM receiver_confirmations rc
             WHERE rc.organization_id = ANY($4)
               AND (rc.failed_since IS NULL OR rc.failed_since <= $2)
               AND ((rc.confirmed_at IS NULL
                     AND coalesce(rc.expires_at, rc.created_at) < $1)
                    OR (rc.unused_since < $1
                        AND NOT EXISTS (
                            SELECT 1 FROM channels c
                            CROSS JOIN LATERAL unnest(c.receivers) AS u(receiver)
                            WHERE c.organization_id = rc.organization_id
                              AND c.provider = rc.provider
                              AND CASE WHEN c.provider = 'email'
                                       THEN lower(btrim(u.receiver))
                                       ELSE btrim(u.receiver) END = rc.receiver)))
             LIMIT $3
             FOR UPDATE SKIP LOCKED)",
        times.cutoff,
        times.code_period_start,
        BATCH_SIZE,
        &organizations,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted)
}
