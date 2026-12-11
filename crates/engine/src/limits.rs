//! The limits for each organization (security F03).
//!
//! One organization, or one leaked API key, must not use up the resources of
//! the install: the database space, the checker and the dispatcher. The
//! settings give these limits (`Limits::default()` gives the defaults):
//!
//! - `max_jobs_per_organization`: a ping for a new job above the limit gets
//!   429.
//! - `max_open_runs_per_job`: a start that opens a run above the limit gets
//!   429.
//! - `max_channels_per_organization`: a channel create above the limit gets
//!   a form error.
//! - `max_deliveries_per_organization_per_day`: an alert whose deliveries
//!   would pass the limit in the last 24 hours writes no delivery.
//!
//! API keys keep their fixed limit (`api_keys::MAX_ACTIVE_KEYS`).
//!
//! Each limit is checked in the transaction that adds the row, after a lock
//! that puts the adds of one organization (or of one job) in sequence. So
//! two requests at the same time cannot pass a limit together:
//!
//! - jobs: the job-create lock of the organization (an advisory lock), which
//!   a ping takes before it locks a job row;
//! - open runs: the job row, which a start already locks;
//! - channels: the organization row, which a channel change already locks;
//! - deliveries: the delivery lock of the organization (an advisory lock),
//!   which an alert takes after its job, runs and channels.

use sqlx::PgConnection;

/// The default of `max_jobs_per_organization`.
pub const DEFAULT_JOBS_PER_ORGANIZATION: i64 = 1_000;

/// The default of `max_open_runs_per_job`.
pub const DEFAULT_OPEN_RUNS_PER_JOB: i64 = 100;

/// The default of `max_channels_per_organization`.
pub const DEFAULT_CHANNELS_PER_ORGANIZATION: i64 = 50;

/// The default of `max_deliveries_per_organization_per_day`.
pub const DEFAULT_DELIVERIES_PER_ORGANIZATION_PER_DAY: i64 = 5_000;

/// The limits of an install for each organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most jobs of one organization.
    pub jobs_per_organization: i64,
    /// The most open runs of one job.
    pub open_runs_per_job: i64,
    /// The most channels of one organization.
    pub channels_per_organization: i64,
    /// The most deliveries that the alerts of one organization write in 24
    /// hours.
    pub deliveries_per_organization_per_day: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            jobs_per_organization: DEFAULT_JOBS_PER_ORGANIZATION,
            open_runs_per_job: DEFAULT_OPEN_RUNS_PER_JOB,
            channels_per_organization: DEFAULT_CHANNELS_PER_ORGANIZATION,
            deliveries_per_organization_per_day: DEFAULT_DELIVERIES_PER_ORGANIZATION_PER_DAY,
        }
    }
}

/// A lock that puts the adds of one organization in sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OrganizationLock {
    /// The job creates (the job limit).
    JobCreates,
    /// The deliveries of the alerts (the daily delivery limit).
    Deliveries,
}

impl OrganizationLock {
    fn name(self) -> &'static str {
        match self {
            OrganizationLock::JobCreates => "cronchk.job_creates",
            OrganizationLock::Deliveries => "cronchk.deliveries",
        }
    }
}

/// Take a lock of the organization until the end of the transaction (a
/// transaction advisory lock). A second call in the same transaction does
/// not wait.
pub(crate) async fn lock(
    connection: &mut PgConnection,
    lock: OrganizationLock,
    organization_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "SELECT pg_advisory_xact_lock(hashtextextended($1 || ':' || $2::bigint::text, 0))",
        lock.name(),
        organization_id,
    )
    .execute(connection)
    .await?;
    Ok(())
}
