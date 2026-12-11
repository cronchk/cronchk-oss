//! The job page and the alert log of the webapp: the reads, and the job
//! changes of a user.
//!
//! Each change checks the role of the user again in its own transaction. It
//! takes a share lock on the organization row first: a role change holds a
//! stronger lock on this row (`members::lock_organization`), so the check
//! sees the role after any change that is in progress. Then the change locks
//! the job row, as the ping store does (lock order: organization, job, runs).

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::orgs::Role;
use crate::runs::{self, StoreError};

/// The runs on one page of the run history.
pub const RUNS_PER_PAGE: i64 = 50;

/// The most open runs that the job page lists (with a remove button).
pub const MAX_LISTED_OPEN_RUNS: i64 = 100;

/// The alerts in the alert log.
pub const ALERT_LOG_SIZE: i64 = 100;

/// An error of a job change.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    /// The role of the user cannot change jobs (it changed during the
    /// request, or the user left).
    #[error("the role cannot change jobs")]
    Forbidden,
    /// The job or the run does not exist in the organization.
    #[error("not found")]
    NotFound,
    /// The run is closed already.
    #[error("the run is closed")]
    RunClosed,
    /// A value from the form is not valid.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    /// A bug.
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<StoreError> for JobError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Database(error) => JobError::Database(error),
            // A deleted organization: its jobs are gone too.
            StoreError::NotFound | StoreError::UnknownOrganization => JobError::NotFound,
            StoreError::RunClosed => JobError::RunClosed,
            StoreError::Invalid(text) => JobError::Invalid(text),
            // The job changes of the webapp add no job and no run.
            StoreError::Busy
            | StoreError::Internal(_)
            | StoreError::TooManyJobs { .. }
            | StoreError::TooManyOpenRuns { .. } => JobError::Internal(error.to_string()),
        }
    }
}

/// Start a transaction for a job change by `actor_id`: lock the
/// organization row for share, then check the role again with `allowed`.
async fn begin_change_if(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    allowed: fn(Role) -> bool,
) -> Result<Transaction<'static, Postgres>, JobError> {
    let mut tx = pool.begin().await?;
    sqlx::query!(
        "SELECT id FROM organizations WHERE id = $1 FOR SHARE",
        organization_id
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(JobError::NotFound)?;
    let role = crate::orgs::role_of(&mut tx, organization_id, actor_id).await?;
    if !role.is_some_and(allowed) {
        return Err(JobError::Forbidden);
    }
    Ok(tx)
}

/// `begin_change_if` for a change of a job: an admin or an owner.
async fn begin_change(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
) -> Result<Transaction<'static, Postgres>, JobError> {
    begin_change_if(pool, organization_id, actor_id, Role::can_manage_jobs).await
}

/// The most channels that one job can select.
pub const MAX_JOB_CHANNELS: usize = 50;

/// Select the channels of a job (the routing): the job's alerts go to these
/// channels. With no channel, they go to the default channels of the
/// organization. Each channel must be in the organization. Give true when
/// the list changed.
///
/// Lock order: the organization row (share), the job row, then the selected
/// channels in id order (key share, so that a delete of a channel waits).
pub async fn set_channels(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    job_id: i64,
    channel_ids: &[i64],
) -> Result<bool, JobError> {
    let mut ids = channel_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut tx =
        begin_change_if(pool, organization_id, actor_id, Role::can_manage_channels).await?;
    sqlx::query!(
        "SELECT id FROM jobs WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        organization_id,
        job_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(JobError::NotFound)?;
    // After the role and the job checks, so that those errors come first.
    if ids.len() > MAX_JOB_CHANNELS {
        return Err(JobError::Invalid(format!(
            "a job can have at most {MAX_JOB_CHANNELS} channels"
        )));
    }
    let found = sqlx::query_scalar!(
        "SELECT id FROM channels WHERE organization_id = $1 AND id = ANY($2)
         ORDER BY id FOR KEY SHARE",
        organization_id,
        &ids,
    )
    .fetch_all(&mut *tx)
    .await?;
    if found.len() != ids.len() {
        return Err(JobError::Invalid(
            "a channel is not in the organization".to_string(),
        ));
    }
    let removed = sqlx::query!(
        "DELETE FROM job_channels WHERE job_id = $1 AND NOT (channel_id = ANY($2))",
        job_id,
        &ids,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    let added = sqlx::query!(
        "INSERT INTO job_channels (organization_id, job_id, channel_id)
         SELECT $1, $2, channel FROM unnest($3::bigint[]) AS channel
         ON CONFLICT DO NOTHING",
        organization_id,
        job_id,
        &ids,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(removed + added > 0)
}

/// Pause or resume a job. Give true when the paused flag changed.
pub async fn set_paused(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    job_id: i64,
    paused: bool,
) -> Result<bool, JobError> {
    let mut tx = begin_change(pool, organization_id, actor_id).await?;
    let changed = runs::set_paused_in(&mut tx, organization_id, job_id, paused).await?;
    tx.commit().await?;
    Ok(changed)
}

/// Save the settings of a job: the alarm limit and the Recovered alert.
/// Give true when a value changed.
pub async fn save_settings(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    job_id: i64,
    alarm_limit: i32,
    recovery_notice: bool,
) -> Result<bool, JobError> {
    let mut tx = begin_change(pool, organization_id, actor_id).await?;
    let limit = runs::set_alarm_limit_in(&mut tx, organization_id, job_id, alarm_limit).await?;
    let notice =
        runs::set_recovery_notice_in(&mut tx, organization_id, job_id, recovery_notice).await?;
    tx.commit().await?;
    Ok(limit || notice)
}

/// Delete a job. The alert log stays.
pub async fn delete(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    job_id: i64,
) -> Result<(), JobError> {
    let mut tx = begin_change(pool, organization_id, actor_id).await?;
    runs::delete_job_in(&mut tx, organization_id, job_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Remove an open run of a job. Its alarms stop. No alert.
pub async fn remove_run(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    job_id: i64,
    run_number: i64,
) -> Result<(), JobError> {
    let mut tx = begin_change(pool, organization_id, actor_id).await?;
    runs::remove_run_in(&mut tx, organization_id, Some(job_id), run_number).await?;
    tx.commit().await?;
    Ok(())
}

// ---------------------------------------------------------------- Reads

/// A job, for the job page.
#[derive(Clone, Debug)]
pub struct Job {
    pub id: i64,
    pub name: String,
    pub status: String,
    pub paused: bool,
    pub alarm_limit: i32,
    pub recovery_notice: bool,
    /// The expected duration of the last start, in seconds.
    pub expected_duration_seconds: i32,
}

/// A run, for the job page. Times are whole seconds from the database
/// clock (rounded toward zero), and the UTC time as text.
#[derive(Clone, Debug)]
pub struct Run {
    /// The run number.
    pub number: i64,
    pub run_id: String,
    pub state: String,
    pub open: bool,
    pub started_ago: i64,
    pub started_utc: String,
    /// The seconds until the deadline: below zero after the deadline.
    pub due_in: i64,
    pub deadline_utc: String,
    /// The duration of a closed run (end time minus start time).
    pub duration: Option<i64>,
    pub end_reason: Option<String>,
    pub host: String,
    pub tags: Vec<String>,
    pub message: String,
    pub exit_code: Option<i32>,
    pub alarm_count: i32,
}

/// The data of the job page.
#[derive(Clone, Debug)]
pub struct JobPage {
    pub job: Job,
    /// The open runs, oldest first (at most `MAX_LISTED_OPEN_RUNS`).
    pub open_runs: Vec<Run>,
    /// The number of open runs.
    pub open_count: i64,
    /// One page of the run history, newest first.
    pub history: Vec<Run>,
    /// The run number for the next (older) page, if there is one.
    pub older: Option<i64>,
    /// The ids of the channels that the job selected (none: the default
    /// channels).
    pub channel_ids: Vec<i64>,
}

/// Read the job page: the job, its open runs and one page of its run
/// history with the runs before the run number `before` (newest first).
/// Give None when the job is not in the organization.
pub async fn load_page(
    pool: &PgPool,
    organization_id: i64,
    job_id: i64,
    before: Option<i64>,
) -> Result<Option<JobPage>, sqlx::Error> {
    // One snapshot for the job and its runs.
    let mut tx = pool.begin().await?;
    sqlx::query!("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    // The first statement takes the snapshot: read the clock at that time,
    // and use it for each time on the page.
    let now = runs::clock(&mut tx).await?;
    let Some(job) = sqlx::query_as!(
        Job,
        "SELECT id, name, status, paused, alarm_limit, recovery_notice,
                expected_duration_seconds
         FROM jobs WHERE organization_id = $1 AND id = $2",
        organization_id,
        job_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(None);
    };
    let open_count = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM runs WHERE job_id = $1 AND ended_at IS NULL"#,
        job_id,
    )
    .fetch_one(&mut *tx)
    .await?;
    let open_runs = open_runs(&mut tx, job_id, now).await?;
    let mut history = history(&mut tx, job_id, before.unwrap_or(i64::MAX), now).await?;
    // The query reads one run more than a page: it tells whether there is an
    // older page.
    let older = if history.len() > usize::try_from(RUNS_PER_PAGE).unwrap_or(usize::MAX) {
        history.pop();
        history.last().map(|run| run.number)
    } else {
        None
    };
    let channel_ids = sqlx::query_scalar!(
        "SELECT channel_id FROM job_channels WHERE job_id = $1 ORDER BY channel_id",
        job_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(JobPage {
        job,
        open_runs,
        open_count,
        history,
        older,
        channel_ids,
    }))
}

/// The open runs of a job, oldest first (at most `MAX_LISTED_OPEN_RUNS`).
/// The fixed order and condition let the query walk the index `runs_open`.
async fn open_runs(
    connection: &mut PgConnection,
    job_id: i64,
    now: DateTime<Utc>,
) -> Result<Vec<Run>, sqlx::Error> {
    sqlx::query_as!(
        Run,
        r#"SELECT r.id AS "number!", r.run_id AS "run_id!", r.state AS "state!",
                  (r.ended_at IS NULL) AS "open!",
                  trunc(EXTRACT(EPOCH FROM ($2::timestamptz - r.started_at)))::bigint AS "started_ago!",
                  to_char(r.started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS "started_utc!",
                  trunc(EXTRACT(EPOCH FROM (r.deadline - $2::timestamptz)))::bigint AS "due_in!",
                  to_char(r.deadline AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS "deadline_utc!",
                  trunc(EXTRACT(EPOCH FROM (r.ended_at - r.started_at)))::bigint AS duration,
                  r.end_reason, r.host AS "host!", r.tags AS "tags!", r.message AS "message!",
                  r.exit_code, r.alarm_count AS "alarm_count!"
           FROM runs r
           WHERE r.job_id = $1 AND r.ended_at IS NULL
           ORDER BY r.id
           LIMIT $3"#,
        job_id,
        now,
        MAX_LISTED_OPEN_RUNS,
    )
    .fetch_all(connection)
    .await
}

/// The runs of a job before the run number `before`, newest first: one run
/// more than a page. The fixed order lets the query walk the index
/// `runs_history` and stop at the limit.
async fn history(
    connection: &mut PgConnection,
    job_id: i64,
    before: i64,
    now: DateTime<Utc>,
) -> Result<Vec<Run>, sqlx::Error> {
    sqlx::query_as!(
        Run,
        r#"SELECT r.id AS "number!", r.run_id AS "run_id!", r.state AS "state!",
                  (r.ended_at IS NULL) AS "open!",
                  trunc(EXTRACT(EPOCH FROM ($2::timestamptz - r.started_at)))::bigint AS "started_ago!",
                  to_char(r.started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS "started_utc!",
                  trunc(EXTRACT(EPOCH FROM (r.deadline - $2::timestamptz)))::bigint AS "due_in!",
                  to_char(r.deadline AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS "deadline_utc!",
                  trunc(EXTRACT(EPOCH FROM (r.ended_at - r.started_at)))::bigint AS duration,
                  r.end_reason, r.host AS "host!", r.tags AS "tags!", r.message AS "message!",
                  r.exit_code, r.alarm_count AS "alarm_count!"
           FROM runs r
           WHERE r.job_id = $1 AND r.id < $3
           ORDER BY r.id DESC
           LIMIT $4"#,
        job_id,
        now,
        before,
        RUNS_PER_PAGE + 1,
    )
    .fetch_all(connection)
    .await
}

/// A delivery of an alert, for the alert log.
#[derive(Clone, Debug)]
pub struct Delivery {
    pub channel_name: String,
    pub provider: String,
    pub receiver: String,
    pub status: String,
    pub attempts: i32,
    pub last_error: String,
}

/// An alert, for the alert log.
#[derive(Clone, Debug)]
pub struct Alert {
    pub id: i64,
    pub kind: String,
    pub alarm_number: Option<i32>,
    /// The job, if it still exists.
    pub job_id: Option<i64>,
    /// The job name and the run name at the time of the alert.
    pub job_name: Option<String>,
    pub run_id: Option<String>,
    pub created_ago: i64,
    pub created_utc: String,
    /// True when the daily delivery limit of the organization stopped the
    /// alert: then it has no deliveries.
    pub delivery_limited: bool,
    pub deliveries: Vec<Delivery>,
}

/// Read the last `ALERT_LOG_SIZE` alerts of an organization, newest first,
/// with their deliveries.
pub async fn alert_log(pool: &PgPool, organization_id: i64) -> Result<Vec<Alert>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query!("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let rows = sqlx::query!(
        r#"WITH clock AS (SELECT clock_timestamp() AS now)
           SELECT a.id, a.kind, a.alarm_number, a.job_id, a.details, a.delivery_limited,
                  trunc(EXTRACT(EPOCH FROM (clock.now - a.created_at)))::bigint AS "created_ago!",
                  to_char(a.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS "created_utc!"
           FROM alerts a CROSS JOIN clock
           WHERE a.organization_id = $1
           ORDER BY a.id DESC
           LIMIT $2"#,
        organization_id,
        ALERT_LOG_SIZE,
    )
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|row| row.id).collect();
    let deliveries = sqlx::query!(
        "SELECT alert_id, channel_name, provider, receiver, status, attempts, last_error
         FROM deliveries
         WHERE organization_id = $1 AND alert_id = ANY($2)
         ORDER BY alert_id, id",
        organization_id,
        &ids,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let text =
        |details: &Value, key: &str| details.get(key).and_then(Value::as_str).map(str::to_string);
    Ok(rows
        .into_iter()
        .map(|row| Alert {
            id: row.id,
            kind: row.kind,
            alarm_number: row.alarm_number,
            job_id: row.job_id,
            job_name: text(&row.details, "job"),
            run_id: text(&row.details, "run_id"),
            created_ago: row.created_ago,
            created_utc: row.created_utc,
            delivery_limited: row.delivery_limited,
            deliveries: deliveries
                .iter()
                .filter(|delivery| delivery.alert_id == row.id)
                .map(|delivery| Delivery {
                    channel_name: delivery.channel_name.clone(),
                    provider: delivery.provider.clone(),
                    receiver: delivery.receiver.clone(),
                    status: delivery.status.clone(),
                    attempts: delivery.attempts,
                    last_error: delivery.last_error.clone(),
                })
                .collect(),
        })
        .collect())
}
