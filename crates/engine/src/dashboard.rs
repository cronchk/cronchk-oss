//! The data of the dashboard of an organization: the job counts for each
//! status, and one row for each job.
//!
//! The data comes from one snapshot. The query reads the database clock one
//! time, with the snapshot, and gives each time as a
//! number of whole seconds from that clock (such as "started 300 s ago"),
//! so that the page does not depend on the clock or the time zone of the
//! server. The seconds are rounded toward zero: 599.9 s until a deadline
//! shows as 9 min 59 s, and 90.4 s after it as 1 min 30 s.

use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::PgPool;

/// The runs in the strip of recent runs of each job.
pub const RECENT_RUNS: i64 = 20;

/// The open runs that a row shows. The row gives the number of the others.
pub const SHOWN_OPEN_RUNS: i64 = 5;

/// The most job rows on the dashboard. The counts include all jobs.
pub const MAX_JOBS: i64 = 500;

/// The status of a job on the dashboard. A paused job shows as Paused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Late,
    Failed,
    Running,
    New,
    Ok,
    Paused,
}

impl Status {
    /// The statuses in the order of the dashboard: the problems first.
    pub const ALL: [Status; 6] = [
        Status::Late,
        Status::Failed,
        Status::Running,
        Status::New,
        Status::Ok,
        Status::Paused,
    ];

    /// The status of a job row: Paused for a paused job, else the stored
    /// status.
    fn of(status: &str, paused: bool) -> Status {
        if paused {
            return Status::Paused;
        }
        match status {
            "late" => Status::Late,
            "failed" => Status::Failed,
            "running" => Status::Running,
            "ok" => Status::Ok,
            _ => Status::New,
        }
    }

    /// The name in CSS classes and Fluent keys (`job-status-<name>`).
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Late => "late",
            Status::Failed => "failed",
            Status::Running => "running",
            Status::New => "new",
            Status::Ok => "ok",
            Status::Paused => "paused",
        }
    }
}

/// An open run of a job.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct OpenRun {
    /// The run name.
    pub run_id: String,
    /// `running` or `late`.
    pub state: String,
    /// The seconds since the start.
    pub age: i64,
    /// The seconds until the deadline: below zero after the deadline.
    pub due_in: i64,
    /// The deadline in UTC, as `YYYY-MM-DD HH:MM:SS`.
    pub deadline_utc: String,
}

/// One job row of the dashboard.
#[derive(Clone, Debug)]
pub struct JobRow {
    pub id: i64,
    pub name: String,
    pub status: Status,
    /// The seconds since the start of the last run, and the start in UTC.
    pub last_start: Option<(i64, String)>,
    /// The duration in seconds of the last run that ended with its own
    /// success or fail.
    pub last_duration: Option<i64>,
    /// The states of the last runs (at most `RECENT_RUNS`), oldest first.
    pub recent: Vec<String>,
    /// The number of open runs.
    pub open_count: i64,
    /// The first open runs (at most `SHOWN_OPEN_RUNS`), oldest first.
    pub open_runs: Vec<OpenRun>,
}

/// The data of the dashboard.
#[derive(Clone, Debug)]
pub struct Dashboard {
    /// The number of jobs for each status, in the order of `Status::ALL`.
    pub counts: Vec<(Status, i64)>,
    /// The number of jobs.
    pub total: i64,
    /// The job rows: the problems first, then by name. At most `MAX_JOBS`.
    pub jobs: Vec<JobRow>,
}

/// Read the dashboard of an organization.
pub async fn load(pool: &PgPool, organization_id: i64) -> Result<Dashboard, sqlx::Error> {
    // One snapshot for the counts and the rows, so that they agree.
    let mut tx = pool.begin().await?;
    sqlx::query!("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    // The first statement takes the snapshot: read the clock at that time.
    let now: DateTime<Utc> = sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(&mut *tx)
        .await?;
    let grouped = sqlx::query!(
        r#"SELECT status, paused, count(*) AS "count!"
           FROM jobs WHERE organization_id = $1
           GROUP BY status, paused"#,
        organization_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut counts: Vec<(Status, i64)> = Status::ALL.iter().map(|status| (*status, 0)).collect();
    for group in &grouped {
        let status = Status::of(&group.status, group.paused);
        if let Some(entry) = counts.iter_mut().find(|(each, _)| *each == status) {
            entry.1 += group.count;
        }
    }
    let total = counts.iter().map(|(_, count)| count).sum();

    let rows = sqlx::query!(
        r#"WITH clock AS (SELECT $5::timestamptz AS now),
           -- Sort and limit the jobs first: the subqueries below run only for
           -- the rows on the page.
           shown AS (
               SELECT id, name, status, paused,
                      CASE WHEN paused THEN 5
                           ELSE CASE status WHEN 'late' THEN 0 WHEN 'failed' THEN 1
                                            WHEN 'running' THEN 2 WHEN 'ok' THEN 4
                                            ELSE 3 END
                      END AS rank
               FROM jobs
               WHERE organization_id = $1
               ORDER BY rank, name, id
               LIMIT $4
           )
           SELECT j.id AS "id!", j.name AS "name!", j.status AS "status!", j.paused AS "paused!",
                  floor(EXTRACT(EPOCH FROM (clock.now - last.started_at)))::bigint AS last_start_ago,
                  to_char(last.started_at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      AS last_start_utc,
                  done.duration AS last_duration,
                  COALESCE(recent.states, ARRAY[]::text[]) AS "recent!",
                  open.count AS "open_count!",
                  open.runs AS open_runs
           FROM shown j
           CROSS JOIN clock
           LEFT JOIN LATERAL (
               SELECT started_at FROM runs WHERE job_id = j.id ORDER BY id DESC LIMIT 1
           ) last ON true
           LEFT JOIN LATERAL (
               SELECT floor(EXTRACT(EPOCH FROM (ended_at - started_at)))::bigint AS duration
               FROM runs
               WHERE job_id = j.id AND end_reason IN ('success', 'fail')
               ORDER BY id DESC LIMIT 1
           ) done ON true
           LEFT JOIN LATERAL (
               SELECT array_agg(state ORDER BY id) AS states
               FROM (SELECT id, state FROM runs WHERE job_id = j.id
                     ORDER BY id DESC LIMIT $2) newest
           ) recent ON true
           CROSS JOIN LATERAL (
               SELECT count(*) AS count,
                      json_agg(json_build_object(
                          'run_id', o.run_id,
                          'state', o.state,
                          'age', floor(EXTRACT(EPOCH FROM (clock.now - o.started_at)))::bigint,
                          'due_in', trunc(EXTRACT(EPOCH FROM (o.deadline - clock.now)))::bigint,
                          'deadline_utc',
                              to_char(o.deadline AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')
                      ) ORDER BY o.id) FILTER (WHERE o.n <= $3) AS runs
               FROM (SELECT id, run_id, state, started_at, deadline,
                            row_number() OVER (ORDER BY id) AS n
                     FROM runs WHERE job_id = j.id AND ended_at IS NULL) o
           ) open
           ORDER BY j.rank, j.name, j.id"#,
        organization_id,
        RECENT_RUNS,
        SHOWN_OPEN_RUNS,
        MAX_JOBS,
        now,
    )
    .fetch_all(&mut *tx)
    .await?;

    let jobs = rows
        .into_iter()
        .map(|row| JobRow {
            id: row.id,
            name: row.name,
            status: Status::of(&row.status, row.paused),
            last_start: row.last_start_ago.zip(row.last_start_utc),
            last_duration: row.last_duration,
            recent: row.recent,
            open_count: row.open_count,
            open_runs: open_runs(row.id, row.open_runs),
        })
        .collect();
    tx.commit().await?;
    Ok(Dashboard {
        counts,
        total,
        jobs,
    })
}

/// The open runs of a job row, from the JSON that the query builds. The
/// database builds the JSON, so an error is a bug: log it, and show the row
/// with no open runs (its count stays).
fn open_runs(job_id: i64, json: Option<serde_json::Value>) -> Vec<OpenRun> {
    let Some(json) = json else {
        return Vec::new();
    };
    serde_json::from_value(json).unwrap_or_else(|error| {
        tracing::error!(job_id, error = %error, "cannot read the open runs of a job");
        Vec::new()
    })
}
