//! The run lifecycle: the store functions for the events of a run.
//!
//! PLAN.md, "Run state rules", gives the rules. Each function locks the job
//! row first, then the run rows in run number order. This order is the same
//! everywhere, so that pings and the checker do not deadlock. Each state
//! change and its alerts go in one transaction.
//!
//! Incident: a run has an open incident when its state is Late and it is
//! open (`ended_at IS NULL`), or when its state is Failed and
//! `incident_resolved_at IS NULL`. A closed Late run can have
//! `incident_resolved_at IS NULL` (a success after the deadline, before the
//! checker): it never had an incident. So a query for open incidents must
//! check `ended_at IS NULL` for Late runs.
//!
//! Time: after the job lock, each function reads the database clock one time
//! (`clock_timestamp()`) and uses this value for all its changes. `now()` is
//! the start time of the transaction, which can be before the lock, so a ping
//! that waited for the lock could write an end time before a start time.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};

use crate::alerts::{AlertError, AlertKind, NewAlert, WrittenAlert, write_alert};
use crate::limits::{self, Limits, OrganizationLock};
use crate::ping::{ENGINE_RUN_ID_PREFIX, Event, MAX_METADATA_BYTES, Ping, json_size};

/// The state of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// Open, before or after its deadline.
    Running,
    /// The deadline passed without a success. Open or closed.
    Late,
    /// Closed with a success before the deadline.
    Ok,
    /// Closed with a failure.
    Failed,
    /// An operator removed the run.
    Removed,
}

impl RunState {
    /// The name in the database and in the API.
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Running => "running",
            RunState::Late => "late",
            RunState::Ok => "ok",
            RunState::Failed => "failed",
            RunState::Removed => "removed",
        }
    }

    /// Read a name from the database.
    pub fn parse(name: &str) -> Option<RunState> {
        match name {
            "running" => Some(RunState::Running),
            "late" => Some(RunState::Late),
            "ok" => Some(RunState::Ok),
            "failed" => Some(RunState::Failed),
            "removed" => Some(RunState::Removed),
            _ => None,
        }
    }
}

/// An error of a store function.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A database error.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    /// The job or the run does not exist in the organization.
    #[error("not found")]
    NotFound,
    /// The run is closed, so it cannot change.
    #[error("the run is closed")]
    RunClosed,
    /// A value from the caller is not valid.
    #[error("{0}")]
    Invalid(String),
    /// The job changed again and again during the ping. Send the ping again.
    #[error("the job changed during the ping; send the ping again")]
    Busy,
    /// A ping for a new job, and the organization has the most jobs that
    /// the install allows (`max_jobs_per_organization`).
    #[error(
        "the organization has {limit} jobs, the limit of this install. Delete a job that you \
         do not use, or ask the operator to raise max_jobs_per_organization"
    )]
    TooManyJobs { limit: i64 },
    /// A start for a new run, and the job has the most open runs that the
    /// install allows (`max_open_runs_per_job`).
    #[error(
        "the job has {limit} open runs, the limit of this install. Send a success or a fail \
         for its runs, or remove them on the job page"
    )]
    TooManyOpenRuns { limit: i64 },
    /// The organization does not exist: an operator deleted it
    /// (`cronchk delete-organization`), and a key of it is still in the key
    /// cache of an instance.
    #[error("the organization does not exist")]
    UnknownOrganization,
    /// An internal error, such as a value from the database that is not
    /// valid. This is a bug, not a problem of the caller.
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<AlertError> for StoreError {
    fn from(error: AlertError) -> Self {
        match error {
            AlertError::Database(error) => StoreError::Database(error),
            // The store builds each alert and sends no test alerts, so these
            // errors are bugs.
            AlertError::ChannelNotFound | AlertError::BadRoute => {
                StoreError::Internal(error.to_string())
            }
        }
    }
}

/// The result of a ping: the run that the ping opened, closed or found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PingResult {
    /// The job id.
    pub job_id: i64,
    /// The run number.
    pub run_number: i64,
    /// The run name.
    pub run_id: String,
    /// The state of the run after the ping.
    pub state: RunState,
    /// The deadline of the run.
    pub deadline: DateTime<Utc>,
    /// The alert that the ping wrote, if any. `record_ping` gives it after
    /// the commit, so that the caller can count it.
    pub alert: Option<WrittenAlert>,
}

/// The job row, locked for the transaction.
struct LockedJob {
    id: i64,
    name: String,
    paused: bool,
    recovery_notice: bool,
}

/// The fields of a run that the functions read.
struct RunRow {
    id: i64,
    run_id: String,
    state: String,
    deadline: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
}

impl RunRow {
    fn result(&self, job_id: i64) -> Result<PingResult, StoreError> {
        Ok(PingResult {
            job_id,
            run_number: self.id,
            run_id: self.run_id.clone(),
            state: parse_state(&self.state)?,
            deadline: self.deadline,
            alert: None,
        })
    }
}

fn parse_state(name: &str) -> Result<RunState, StoreError> {
    RunState::parse(name)
        .ok_or_else(|| StoreError::Internal(format!("run state {name:?} is not valid")))
}

fn seconds(duration: Option<std::time::Duration>) -> i32 {
    duration.map_or(0, |d| i32::try_from(d.as_secs()).unwrap_or(i32::MAX))
}

fn metadata_value(metadata: &Option<Map<String, Value>>) -> Option<Value> {
    metadata.clone().map(Value::Object)
}

/// Read the database clock. Call it after the job lock.
pub(crate) async fn clock(connection: &mut PgConnection) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(connection)
        .await
}

/// Apply a ping to the job that it names. A ping for a job that does not
/// exist creates the job. The limits of the install apply (security F03): a
/// new job above `max_jobs_per_organization` gives `TooManyJobs`, and a new
/// run above `max_open_runs_per_job` gives `TooManyOpenRuns`.
pub async fn record_ping(
    pool: &PgPool,
    organization_id: i64,
    ping: &Ping,
    limits: &Limits,
) -> Result<PingResult, StoreError> {
    let mut tx = pool.begin().await?;
    let job = lock_job_by_name(&mut tx, organization_id, &ping.job, limits).await?;
    let now = clock(&mut tx).await?;
    let result = match ping.event {
        Event::Start => start(&mut tx, organization_id, &job, ping, now, limits).await?,
        Event::Success => success(&mut tx, organization_id, &job, ping, now, limits).await?,
        Event::Fail => fail(&mut tx, organization_id, &job, ping, now, limits).await?,
    };
    refresh_job_status(&mut tx, job.id).await?;
    tx.commit().await?;
    Ok(result)
}

/// Lock the row of the job, and create the job if it does not exist and the
/// organization is below its job limit.
///
/// Locks: a new job first takes the job-create lock of the organization (no
/// row lock is held then), so that two pings for new jobs cannot pass the
/// limit together. Then the job row.
async fn lock_job_by_name(
    connection: &mut PgConnection,
    organization_id: i64,
    name: &str,
    limits: &Limits,
) -> Result<LockedJob, StoreError> {
    // Most pings are for a job that exists: read it first. A job can be
    // deleted while the ping waits for its lock, so try more than one time.
    let mut create_locked = false;
    for _ in 0..4 {
        let job = sqlx::query_as!(
            LockedJob,
            "SELECT id, name, paused, recovery_notice FROM jobs
             WHERE organization_id = $1 AND name = $2
             FOR UPDATE",
            organization_id,
            name,
        )
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(job) = job {
            return Ok(job);
        }
        if !create_locked {
            // Read the job again after the lock: another ping can have
            // created it while this ping waited.
            limits::lock(connection, OrganizationLock::JobCreates, organization_id).await?;
            create_locked = true;
            continue;
        }
        // The organization can be gone: an operator deleted it, and a key of
        // it is still in the key cache of an instance. A delete takes the
        // job-create lock first, so it cannot run while this ping holds it.
        let exists = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT 1 FROM organizations WHERE id = $1) AS "exists!""#,
            organization_id
        )
        .fetch_one(&mut *connection)
        .await?;
        if !exists {
            return Err(StoreError::UnknownOrganization);
        }
        let jobs = sqlx::query_scalar!(
            r#"SELECT count(*) AS "count!" FROM
                   (SELECT 1 FROM jobs WHERE organization_id = $1 LIMIT $2) AS existing"#,
            organization_id,
            limits.jobs_per_organization,
        )
        .fetch_one(&mut *connection)
        .await?;
        if jobs >= limits.jobs_per_organization {
            return Err(StoreError::TooManyJobs {
                limit: limits.jobs_per_organization,
            });
        }
        // The lock keeps out the job creates of the other pings. ON CONFLICT
        // DO NOTHING keeps the insert safe all the same: the next read finds
        // the job.
        sqlx::query!(
            "INSERT INTO jobs (organization_id, name) VALUES ($1, $2)
             ON CONFLICT (organization_id, name) DO NOTHING",
            organization_id,
            name,
        )
        .execute(&mut *connection)
        .await?;
    }
    Err(StoreError::Busy)
}

/// Lock the row of a job of the organization.
async fn lock_job_by_id(
    connection: &mut PgConnection,
    organization_id: i64,
    job_id: i64,
) -> Result<LockedJob, StoreError> {
    sqlx::query_as!(
        LockedJob,
        "SELECT id, name, paused, recovery_notice FROM jobs
         WHERE organization_id = $1 AND id = $2
         FOR UPDATE",
        organization_id,
        job_id,
    )
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(StoreError::NotFound)
}

/// Find a run of a job by its run name, with no lock. Use it only while the
/// job row is locked: then no other transaction changes the runs of the job.
async fn find_run(
    connection: &mut PgConnection,
    job_id: i64,
    run_id: &str,
) -> Result<Option<RunRow>, sqlx::Error> {
    sqlx::query_as!(
        RunRow,
        "SELECT id, run_id, state, deadline, ended_at FROM runs
         WHERE job_id = $1 AND run_id = $2",
        job_id,
        run_id,
    )
    .fetch_optional(&mut *connection)
    .await
}

/// Find the open run with the highest run number, with no lock. Use it only
/// while the job row is locked.
async fn latest_open_run(
    connection: &mut PgConnection,
    job_id: i64,
) -> Result<Option<RunRow>, sqlx::Error> {
    sqlx::query_as!(
        RunRow,
        "SELECT id, run_id, state, deadline, ended_at FROM runs
         WHERE job_id = $1 AND ended_at IS NULL
         ORDER BY id DESC LIMIT 1",
        job_id,
    )
    .fetch_optional(&mut *connection)
    .await
}

/// Refuse a success or a fail that names an engine run that does not exist.
/// The engine makes these names, so a new run cannot take one: it could
/// collide with a name that the engine makes later.
fn check_unknown_name(ping: &Ping) -> Result<(), StoreError> {
    match ping.run_id.as_deref() {
        Some(id) if id.starts_with(ENGINE_RUN_ID_PREFIX) => Err(StoreError::Invalid(format!(
            "run_id: the run {id} does not exist. Names that start with \
             {ENGINE_RUN_ID_PREFIX} are kept for the engine"
        ))),
        _ => Ok(()),
    }
}

/// A start opens a run. It never closes another run. A job with
/// `max_open_runs_per_job` open runs gets no new run.
async fn start(
    connection: &mut PgConnection,
    organization_id: i64,
    job: &LockedJob,
    ping: &Ping,
    now: DateTime<Utc>,
    limits: &Limits,
) -> Result<PingResult, StoreError> {
    if let Some(run_id) = &ping.run_id
        && let Some(run) = find_run(connection, job.id, run_id).await?
    {
        // A known run name: no change.
        return run.result(job.id);
    }
    // The job row is locked, so no other ping adds a run now.
    let open_runs = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM
               (SELECT 1 FROM runs WHERE job_id = $1 AND ended_at IS NULL LIMIT $2) AS open"#,
        job.id,
        limits.open_runs_per_job,
    )
    .fetch_one(&mut *connection)
    .await?;
    if open_runs >= limits.open_runs_per_job {
        return Err(StoreError::TooManyOpenRuns {
            limit: limits.open_runs_per_job,
        });
    }
    let expected = seconds(ping.expected);
    let grace = seconds(Some(ping.grace));
    // The run number comes first, so that a run with no name gets "auto-<number>".
    let run = sqlx::query_as!(
        RunRow,
        "WITH n AS (SELECT nextval(pg_get_serial_sequence('runs', 'id')) AS id)
         INSERT INTO runs (id, organization_id, job_id, run_id, state, started_at,
                           expected_duration_seconds, grace_seconds, deadline,
                           host, tags, message, exit_code, metadata)
         SELECT n.id, $1, $2, COALESCE($3, $12 || n.id), 'running', $11::timestamptz,
                $4::int, $5::int, $11::timestamptz + ($4::int + $5::int) * interval '1 second',
                $6, $7, $8, $9, $10
         FROM n
         RETURNING id, run_id, state, deadline, ended_at",
        organization_id,
        job.id,
        ping.run_id,
        expected,
        grace,
        ping.host,
        &ping.tags,
        ping.message,
        ping.exit_code,
        metadata_value(&ping.metadata),
        now,
        ENGINE_RUN_ID_PREFIX,
    )
    .fetch_one(&mut *connection)
    .await?;
    sqlx::query!(
        "UPDATE jobs SET expected_duration_seconds = $2 WHERE id = $1",
        job.id,
        expected,
    )
    .execute(&mut *connection)
    .await?;
    run.result(job.id)
}

/// Insert a run that is closed at once: a success or a fail with no matching
/// open run. Its expected duration is 0.
async fn insert_closed_run(
    connection: &mut PgConnection,
    organization_id: i64,
    job: &LockedJob,
    ping: &Ping,
    state: RunState,
    now: DateTime<Utc>,
) -> Result<RunRow, sqlx::Error> {
    let end_reason = match state {
        RunState::Failed => "fail",
        _ => "success",
    };
    // A Failed run keeps its incident open: incident_resolved_at stays NULL.
    sqlx::query_as!(
        RunRow,
        "WITH n AS (SELECT nextval(pg_get_serial_sequence('runs', 'id')) AS id)
         INSERT INTO runs (id, organization_id, job_id, run_id, state, started_at,
                           expected_duration_seconds, deadline, ended_at, end_reason,
                           host, tags, message, exit_code, metadata)
         SELECT n.id, $1, $2, COALESCE($3, $12 || n.id), $4, $11::timestamptz, 0,
                $11::timestamptz, $11::timestamptz, $5, $6, $7, $8, $9, $10
         FROM n
         RETURNING id, run_id, state, deadline, ended_at",
        organization_id,
        job.id,
        ping.run_id,
        state.as_str(),
        end_reason,
        ping.host,
        &ping.tags,
        ping.message,
        ping.exit_code,
        metadata_value(&ping.metadata),
        now,
        ENGINE_RUN_ID_PREFIX,
    )
    .fetch_one(&mut *connection)
    .await
}

/// Copy the end details of a ping (message, exit code, metadata) to a run
/// that existed before the ping. The metadata of the end ping goes into the
/// metadata of the run. If the result is larger than the limit (counted as
/// the parser counts it), the metadata of the end ping replaces the old one.
async fn record_end_details(
    connection: &mut PgConnection,
    run_number: i64,
    ping: &Ping,
) -> Result<(), sqlx::Error> {
    let metadata = match &ping.metadata {
        None => None,
        Some(new) => {
            let old = sqlx::query_scalar!("SELECT metadata FROM runs WHERE id = $1", run_number)
                .fetch_one(&mut *connection)
                .await?;
            let mut merged = match old {
                Some(Value::Object(old)) => old,
                _ => Map::new(),
            };
            merged.extend(new.clone());
            if json_size(&merged) <= MAX_METADATA_BYTES {
                Some(Value::Object(merged))
            } else {
                Some(Value::Object(new.clone()))
            }
        }
    };
    sqlx::query!(
        "UPDATE runs SET
             message = CASE WHEN $2 <> '' THEN $2 ELSE message END,
             exit_code = COALESCE($3, exit_code),
             metadata = COALESCE($4, metadata),
             host = CASE WHEN $5 <> '' THEN $5 ELSE host END
         WHERE id = $1",
        run_number,
        ping.message,
        ping.exit_code,
        metadata,
        ping.host,
    )
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// A success closes its own run and every earlier open run, and resolves the
/// incidents of earlier Failed runs. A success with no run name, or with an
/// unknown run name, counts as later than every run.
async fn success(
    connection: &mut PgConnection,
    organization_id: i64,
    job: &LockedJob,
    ping: &Ping,
    now: DateTime<Utc>,
    limits: &Limits,
) -> Result<PingResult, StoreError> {
    // `own`: the existing run of the success, or None for a new closed run.
    // `open_limit`: close open runs up to this run number.
    // `failed_limit`: resolve Failed incidents below this run number.
    let (own, open_limit, failed_limit) = match &ping.run_id {
        Some(run_id) => match find_run(connection, job.id, run_id).await? {
            Some(run) if run.ended_at.is_some() => {
                // The run is closed: a repeated success changes nothing.
                return run.result(job.id);
            }
            Some(run) => {
                let id = run.id;
                (Some(run), id, id)
            }
            None => {
                check_unknown_name(ping)?;
                (None, i64::MAX, i64::MAX)
            }
        },
        None => match latest_open_run(connection, job.id).await? {
            Some(run) => {
                let id = run.id;
                (Some(run), id, i64::MAX)
            }
            None => (None, i64::MAX, i64::MAX),
        },
    };
    let own_id = own.as_ref().map_or(0, |run| run.id);

    // Lock the runs that change, in run number order. A new run comes after
    // this query, so it has the highest run number and its lock comes last.
    sqlx::query!(
        "SELECT id FROM runs
         WHERE job_id = $1
           AND (id = $4
                OR (ended_at IS NULL AND id <= $2)
                OR (state = 'failed' AND incident_resolved_at IS NULL AND id < $3))
         ORDER BY id
         FOR UPDATE",
        job.id,
        open_limit,
        failed_limit,
        own_id,
    )
    .fetch_all(&mut *connection)
    .await?;

    let own = match own {
        Some(run) => {
            record_end_details(connection, run.id, ping).await?;
            run
        }
        None => {
            insert_closed_run(connection, organization_id, job, ping, RunState::Ok, now).await?
        }
    };

    // Close the open runs. In the SET list, the column names give the old values.
    let closed = sqlx::query!(
        r#"UPDATE runs SET
               state = CASE WHEN state = 'running' AND $4::timestamptz <= deadline
                            THEN 'ok' ELSE 'late' END,
               ended_at = $4::timestamptz,
               end_reason = CASE WHEN id = $3 THEN 'success' ELSE 'later_success' END,
               next_alarm_at = NULL,
               incident_resolved_at = CASE WHEN state = 'late' THEN $4::timestamptz ELSE NULL END
           WHERE job_id = $1 AND ended_at IS NULL AND id <= $2
           RETURNING id,
                     incident_resolved_at IS NOT NULL AND alarm_count > 0 AS "alarmed!""#,
        job.id,
        open_limit,
        own.id,
        now,
    )
    .fetch_all(&mut *connection)
    .await?;
    // A Late run that sent no alarm (it turned Late while the job was paused)
    // needs no Recovered alert.
    let resolved_late = closed.iter().filter(|run| run.alarmed).count();

    // Resolve the incidents of earlier Failed runs.
    let resolved_failed = sqlx::query!(
        "UPDATE runs SET incident_resolved_at = $3
         WHERE job_id = $1 AND state = 'failed' AND incident_resolved_at IS NULL AND id < $2
         RETURNING id",
        job.id,
        failed_limit,
        now,
    )
    .fetch_all(&mut *connection)
    .await?
    .len();

    let resolved = resolved_late + resolved_failed;
    let mut alert = None;
    if resolved > 0 && job.recovery_notice && !job.paused {
        let written = write_alert(
            connection,
            &NewAlert {
                organization_id,
                job_id: Some(job.id),
                run_number: Some(own.id),
                kind: AlertKind::Recovered,
                alarm_number: None,
                details: json!({
                    "job": job.name,
                    "run_id": own.run_id,
                    "resolved_runs": resolved,
                }),
                created_at: now,
                channel_id: None,
            },
            limits,
        )
        .await?;
        alert = Some(written);
    }

    // Read the run again: the update above changed its state.
    let own = sqlx::query_as!(
        RunRow,
        "SELECT id, run_id, state, deadline, ended_at FROM runs WHERE id = $1",
        own.id,
    )
    .fetch_one(&mut *connection)
    .await?;
    Ok(PingResult {
        alert,
        ..own.result(job.id)?
    })
}

/// A fail closes its run as Failed. The incident stays open until a later success.
async fn fail(
    connection: &mut PgConnection,
    organization_id: i64,
    job: &LockedJob,
    ping: &Ping,
    now: DateTime<Utc>,
    limits: &Limits,
) -> Result<PingResult, StoreError> {
    let open_run = match &ping.run_id {
        Some(run_id) => match find_run(connection, job.id, run_id).await? {
            Some(run) if run.ended_at.is_some() => {
                // The run is closed: a repeated fail changes nothing.
                return run.result(job.id);
            }
            Some(run) => Some(run),
            None => {
                check_unknown_name(ping)?;
                None
            }
        },
        None => latest_open_run(connection, job.id).await?,
    };
    let run = match open_run {
        Some(run) => {
            // One run only, so the lock order is correct.
            sqlx::query!("SELECT id FROM runs WHERE id = $1 FOR UPDATE", run.id)
                .fetch_one(&mut *connection)
                .await?;
            record_end_details(connection, run.id, ping).await?;
            sqlx::query_as!(
                RunRow,
                "UPDATE runs SET state = 'failed', ended_at = $2, end_reason = 'fail',
                                 next_alarm_at = NULL, incident_resolved_at = NULL
                 WHERE id = $1
                 RETURNING id, run_id, state, deadline, ended_at",
                run.id,
                now,
            )
            .fetch_one(&mut *connection)
            .await?
        }
        None => {
            insert_closed_run(
                connection,
                organization_id,
                job,
                ping,
                RunState::Failed,
                now,
            )
            .await?
        }
    };
    let mut alert = None;
    if !job.paused {
        // The host of the run: the fail ping can leave it out when the start
        // ping gave it. The message and the exit code come from the fail
        // ping only, so that a start message cannot look like the failure.
        let host = sqlx::query_scalar!("SELECT host FROM runs WHERE id = $1", run.id)
            .fetch_one(&mut *connection)
            .await?;
        let written = write_alert(
            connection,
            &NewAlert {
                organization_id,
                job_id: Some(job.id),
                run_number: Some(run.id),
                kind: AlertKind::Failed,
                alarm_number: None,
                details: json!({
                    "job": job.name,
                    "run_id": run.run_id,
                    "exit_code": ping.exit_code,
                    "message": ping.message,
                    "host": host,
                }),
                created_at: now,
                channel_id: None,
            },
            limits,
        )
        .await?;
        alert = Some(written);
    }
    Ok(PingResult {
        alert,
        ..run.result(job.id)?
    })
}

/// Write the job status from its runs (PLAN.md, note 6).
pub(crate) async fn refresh_job_status(
    connection: &mut PgConnection,
    job_id: i64,
) -> Result<(), sqlx::Error> {
    // Write only a status that changed, so that an unchanged job adds no
    // row version.
    sqlx::query!(
        "UPDATE jobs SET status = computed.status
         FROM (SELECT CASE
             WHEN EXISTS (SELECT 1 FROM runs
                          WHERE job_id = $1 AND state = 'late' AND ended_at IS NULL) THEN 'late'
             WHEN EXISTS (SELECT 1 FROM runs
                          WHERE job_id = $1 AND state = 'failed' AND incident_resolved_at IS NULL)
                 THEN 'failed'
             WHEN EXISTS (SELECT 1 FROM runs WHERE job_id = $1 AND ended_at IS NULL) THEN 'running'
             WHEN EXISTS (SELECT 1 FROM runs
                          WHERE job_id = $1 AND ended_at IS NOT NULL AND state <> 'removed')
                 THEN 'ok'
             ELSE 'new'
         END AS status) AS computed
         WHERE jobs.id = $1 AND jobs.status IS DISTINCT FROM computed.status",
        job_id,
    )
    .execute(connection)
    .await?;
    Ok(())
}

/// An operator removes an open run. Its alarms stop. No alert.
pub async fn remove_run(
    pool: &PgPool,
    organization_id: i64,
    run_number: i64,
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    remove_run_in(&mut tx, organization_id, None, run_number).await?;
    tx.commit().await?;
    Ok(())
}

/// `remove_run` in a transaction of the caller. With `job_id`, the run must
/// be a run of this job.
pub async fn remove_run_in(
    tx: &mut PgConnection,
    organization_id: i64,
    job_id: Option<i64>,
    run_number: i64,
) -> Result<(), StoreError> {
    let run_job = sqlx::query_scalar!(
        "SELECT job_id FROM runs WHERE id = $1 AND organization_id = $2",
        run_number,
        organization_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(StoreError::NotFound)?;
    if job_id.is_some_and(|job_id| job_id != run_job) {
        return Err(StoreError::NotFound);
    }
    let job_id = run_job;
    lock_job_by_id(tx, organization_id, job_id).await?;
    let now = clock(tx).await?;
    let removed = sqlx::query_scalar!(
        "UPDATE runs SET state = 'removed', ended_at = $2::timestamptz, end_reason = 'removed',
                         next_alarm_at = NULL,
                         incident_resolved_at = CASE WHEN state = 'late' THEN $2::timestamptz
                                                     ELSE incident_resolved_at END
         WHERE id = $1 AND ended_at IS NULL
         RETURNING id",
        run_number,
        now,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if removed.is_none() {
        return Err(StoreError::RunClosed);
    }
    refresh_job_status(tx, job_id).await?;
    Ok(())
}

/// Lock the open Late runs of a job, in run number order.
async fn lock_open_late_runs(
    connection: &mut PgConnection,
    job_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "SELECT id FROM runs WHERE job_id = $1 AND state = 'late' AND ended_at IS NULL
         ORDER BY id FOR UPDATE",
        job_id,
    )
    .fetch_all(connection)
    .await?;
    Ok(())
}

/// The shortest time between two Late alarms of one run (PLAN.md, note 3).
pub(crate) const MIN_REPEAT_SECONDS: i32 = 60;

/// Pause or resume a job (PLAN.md, note 4). A paused job records all events
/// but writes no alerts, and its open Late runs have no next alarm time.
/// When the job resumes, each open Late run below the alarm limit gets its
/// next alarm at once.
pub async fn set_paused(
    pool: &PgPool,
    organization_id: i64,
    job_id: i64,
    paused: bool,
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    set_paused_in(&mut tx, organization_id, job_id, paused).await?;
    tx.commit().await?;
    Ok(())
}

/// `set_paused` in a transaction of the caller. Give true when the paused
/// flag changed.
pub async fn set_paused_in(
    tx: &mut PgConnection,
    organization_id: i64,
    job_id: i64,
    paused: bool,
) -> Result<bool, StoreError> {
    let job = lock_job_by_id(tx, organization_id, job_id).await?;
    if job.paused == paused {
        return Ok(false);
    }
    let now = clock(tx).await?;
    sqlx::query!("UPDATE jobs SET paused = $2 WHERE id = $1", job_id, paused)
        .execute(&mut *tx)
        .await?;
    lock_open_late_runs(tx, job_id).await?;
    if paused {
        // The checker does not read the runs of a paused job again.
        sqlx::query!(
            "UPDATE runs SET next_alarm_at = NULL
             WHERE job_id = $1 AND state = 'late' AND ended_at IS NULL
               AND next_alarm_at IS NOT NULL",
            job_id,
        )
        .execute(&mut *tx)
        .await?;
    } else if job.paused {
        sqlx::query!(
            "UPDATE runs SET next_alarm_at = $2
             FROM jobs
             WHERE runs.job_id = $1 AND jobs.id = runs.job_id
               AND runs.state = 'late' AND runs.ended_at IS NULL
               AND runs.alarm_count < jobs.alarm_limit",
            job_id,
            now,
        )
        .execute(&mut *tx)
        .await?;
    }
    Ok(true)
}

/// Change the alarm limit of a job (PLAN.md, note 2). Runs that reached the
/// new limit get no more alarms. Open Late runs below a higher limit get
/// their next alarm at the next repeat time.
pub async fn set_alarm_limit(
    pool: &PgPool,
    organization_id: i64,
    job_id: i64,
    alarm_limit: i32,
) -> Result<(), StoreError> {
    let mut tx = pool.begin().await?;
    set_alarm_limit_in(&mut tx, organization_id, job_id, alarm_limit).await?;
    tx.commit().await?;
    Ok(())
}

/// The lowest and the highest alarm limit of a job.
pub const ALARM_LIMITS: std::ops::RangeInclusive<i32> = 1..=10;

/// `set_alarm_limit` in a transaction of the caller. Give true when the
/// alarm limit changed.
pub async fn set_alarm_limit_in(
    tx: &mut PgConnection,
    organization_id: i64,
    job_id: i64,
    alarm_limit: i32,
) -> Result<bool, StoreError> {
    if !ALARM_LIMITS.contains(&alarm_limit) {
        return Err(StoreError::Invalid(
            "the alarm limit must be from 1 to 10".to_string(),
        ));
    }
    let job = lock_job_by_id(tx, organization_id, job_id).await?;
    let changed = sqlx::query!(
        "UPDATE jobs SET alarm_limit = $2 WHERE id = $1 AND alarm_limit <> $2",
        job_id,
        alarm_limit,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    lock_open_late_runs(tx, job_id).await?;
    sqlx::query!(
        "UPDATE runs SET next_alarm_at = NULL
         WHERE job_id = $1 AND state = 'late' AND ended_at IS NULL AND alarm_count >= $2",
        job_id,
        alarm_limit,
    )
    .execute(&mut *tx)
    .await?;
    if !job.paused {
        // Repeat time: the last alarm plus the expected duration, at least 1 minute.
        sqlx::query!(
            "UPDATE runs SET next_alarm_at =
                 last_alarm_at + GREATEST(expected_duration_seconds, $3) * interval '1 second'
             WHERE job_id = $1 AND state = 'late' AND ended_at IS NULL
               AND alarm_count > 0 AND alarm_count < $2 AND next_alarm_at IS NULL",
            job_id,
            alarm_limit,
            MIN_REPEAT_SECONDS,
        )
        .execute(&mut *tx)
        .await?;
    }
    Ok(changed)
}

/// Turn the Recovered alert of a job on or off. It applies to the incidents
/// that close after the change. Give true when the value changed.
pub async fn set_recovery_notice_in(
    tx: &mut PgConnection,
    organization_id: i64,
    job_id: i64,
    recovery_notice: bool,
) -> Result<bool, StoreError> {
    lock_job_by_id(tx, organization_id, job_id).await?;
    let changed = sqlx::query!(
        "UPDATE jobs SET recovery_notice = $2 WHERE id = $1 AND recovery_notice <> $2",
        job_id,
        recovery_notice,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    Ok(changed)
}

/// Delete a job with its runs and its channel links. The alert log stays:
/// the alerts lose the link to the job and the run. The deliveries of its
/// alerts that are not sent yet fail at once, so that no alert of a deleted
/// job arrives later. A ping with the same job name later makes a new job.
///
/// One statement deletes all runs of the job: for a long history this holds
/// the locks for some time. Batches can come later if this becomes a problem.
pub async fn delete_job_in(
    tx: &mut PgConnection,
    organization_id: i64,
    job_id: i64,
) -> Result<(), StoreError> {
    lock_job_by_id(tx, organization_id, job_id).await?;
    let now = clock(tx).await?;
    // Skip a delivery that the dispatcher sends now (its lease is open): the
    // dispatcher records its real result. If that result is a retry, the
    // delivery can still go out later.
    sqlx::query!(
        "UPDATE deliveries SET status = 'failed', last_error = 'the job was deleted'
         WHERE organization_id = $1 AND status = 'pending'
           AND (lease_until IS NULL OR lease_until <= $3::timestamptz)
           AND alert_id IN (SELECT id FROM alerts WHERE job_id = $2)",
        organization_id,
        job_id,
        now,
    )
    .execute(&mut *tx)
    .await?;
    // Lock the runs in run number order before the delete (the lock order
    // of PLAN.md); the cascade alone locks them in no fixed order.
    sqlx::query!(
        "SELECT id FROM runs WHERE job_id = $1 ORDER BY id FOR UPDATE",
        job_id
    )
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM jobs WHERE id = $1", job_id)
        .execute(&mut *tx)
        .await?;
    Ok(())
}
