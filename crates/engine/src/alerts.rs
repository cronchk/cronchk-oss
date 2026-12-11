//! Write alerts and their deliveries. An alert is written in the same
//! transaction as the state change that causes it.
//!
//! Routing: an alert goes to the receivers of the routed channels, one
//! delivery for each different receiver of a provider. A receiver that is in
//! two routed channels of one provider gets one delivery, from the channel
//! with the lowest id. The routed channels are the job's own channels. If
//! the job has no channels of its own, they are the default channels of the
//! organization. Disabled channels get no deliveries. An alert with no
//! routed channel stays in the alert log with no deliveries.
//!
//! The daily delivery limit (security F03): the deliveries of one
//! organization in 24 hours stay at or below
//! `max_deliveries_per_organization_per_day`. An alert whose deliveries would
//! pass the limit writes no delivery at all: it stays in the alert log with
//! `delivery_limited`. Each delivery that an alert writes counts, also one
//! that the dispatcher refuses later (for example a receiver that did not
//! confirm), because each one is a row and a claim of the dispatcher.

use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Connection, PgConnection};

use crate::limits::{self, Limits, OrganizationLock};
use crate::ratelimit::RateLimiter;

/// The warnings about the daily delivery limit: at most one each hour for
/// each organization, in each instance.
static DELIVERY_LIMIT_WARNINGS: LazyLock<RateLimiter<i64>> =
    LazyLock::new(|| RateLimiter::per_hour(1));

/// The kind of an alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertKind {
    /// A run did not report a success before its deadline.
    Late,
    /// A run reported a failure.
    Failed,
    /// An incident closed.
    Recovered,
    /// A test that a person sent from the webapp.
    Test,
}

impl AlertKind {
    /// The kind of a name in the database.
    pub fn parse(name: &str) -> Option<AlertKind> {
        match name {
            "late" => Some(AlertKind::Late),
            "failed" => Some(AlertKind::Failed),
            "recovered" => Some(AlertKind::Recovered),
            "test" => Some(AlertKind::Test),
            _ => None,
        }
    }

    /// The name in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            AlertKind::Late => "late",
            AlertKind::Failed => "failed",
            AlertKind::Recovered => "recovered",
            AlertKind::Test => "test",
        }
    }
}

/// An alert to write.
#[derive(Clone, Debug)]
pub struct NewAlert {
    /// The organization of the alert.
    pub organization_id: i64,
    /// The job of the alert, if it has one.
    pub job_id: Option<i64>,
    /// The run number of the run that caused the alert.
    pub run_number: Option<i64>,
    /// The kind of the alert.
    pub kind: AlertKind,
    /// For a Late alarm: 1 for the first alarm, 2 for the first repeat, and so on.
    pub alarm_number: Option<i32>,
    /// The values that the alert text uses.
    pub details: Value,
    /// The time of the alert: the time of the state change that caused it.
    pub created_at: DateTime<Utc>,
    /// For a Test alert only: send to this channel, also if it is disabled.
    /// Other alerts use the routing of the job and must have `None`.
    pub channel_id: Option<i64>,
}

/// What [`write_alert`] wrote. The caller counts it in the metrics after
/// its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrittenAlert {
    /// The alert id.
    pub id: i64,
    /// The kind of the alert.
    pub kind: AlertKind,
    /// The number of deliveries. 0: the alert has no routed channel, or the
    /// daily delivery limit stopped it, so nobody gets it.
    pub deliveries: u64,
    /// True when the daily delivery limit of the organization stopped the
    /// deliveries of the alert (S3).
    pub delivery_limited: bool,
}

impl WrittenAlert {
    /// True when the alert had a route: it has deliveries, or the daily
    /// delivery limit stopped them. False only for an alert with no routed
    /// channel.
    pub fn routed(&self) -> bool {
        self.deliveries > 0 || self.delivery_limited
    }
}

/// An error of [`write_alert`].
#[derive(Debug, thiserror::Error)]
pub enum AlertError {
    /// A database error.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    /// The test channel does not exist in the organization.
    #[error("the channel does not exist")]
    ChannelNotFound,
    /// A test alert must name a channel, and only a test alert can name one.
    #[error("a test alert needs a channel, and other alerts cannot name one")]
    BadRoute,
}

/// Write an alert and its deliveries. Return the alert id and the number of
/// deliveries.
///
/// The function runs in its own transaction, or in a savepoint when the
/// caller already has a transaction, so the alert and its deliveries are
/// written together or not at all.
///
/// Locks: first the candidate channels of the routing (`FOR SHARE`): the
/// job's own channels and the default channels. Then the function computes
/// the routing again with a new snapshot, limited to the locked channels. A
/// change or a delete of a locked channel waits for this transaction. A
/// channel that was deleted before the lock is gone, and so are its links to
/// the job, so the job falls back to the default channels. Then, for an
/// alert with receivers, the delivery lock of the organization (an advisory
/// lock until the commit), so that two alerts cannot pass the daily delivery
/// limit together. Lock order: job, runs, channels, delivery lock. A
/// transaction that writes alerts of more than one organization (a checker
/// batch) must write them in organization id order.
///
/// The delivery lock stays until the commit, and a checker batch locks the
/// channels of its next jobs after it. This cannot close a wait cycle: a
/// share lock of a channel does not wait for another share lock (also when
/// a channel change waits for the row), and a channel change waits for
/// nothing after it changes the row.
pub async fn write_alert(
    connection: &mut PgConnection,
    alert: &NewAlert,
    limits: &Limits,
) -> Result<WrittenAlert, AlertError> {
    let is_test = alert.kind == AlertKind::Test;
    let route_ok = if is_test {
        // A test from the webapp: one channel, no job.
        alert.channel_id.is_some()
            && alert.job_id.is_none()
            && alert.run_number.is_none()
            && alert.alarm_number.is_none()
    } else {
        // A job alert: the routing of its job.
        alert.channel_id.is_none() && alert.job_id.is_some()
    };
    if !route_ok {
        return Err(AlertError::BadRoute);
    }

    let mut tx = connection.begin().await?;
    let channels: Vec<i64> = match alert.channel_id {
        Some(channel_id) => {
            let locked = sqlx::query_scalar!(
                "SELECT id FROM channels WHERE organization_id = $1 AND id = $2 FOR SHARE",
                alert.organization_id,
                channel_id,
            )
            .fetch_optional(&mut *tx)
            .await?;
            match locked {
                Some(id) => vec![id],
                None => return Err(AlertError::ChannelNotFound),
            }
        }
        None => {
            let candidates = sqlx::query_scalar!(
                "SELECT c.id FROM channels c
                 WHERE c.organization_id = $1
                   AND (c.is_default
                        OR c.id IN (SELECT jc.channel_id FROM job_channels jc WHERE jc.job_id = $2))
                 ORDER BY c.id
                 FOR SHARE OF c",
                alert.organization_id,
                alert.job_id,
            )
            .fetch_all(&mut *tx)
            .await?;
            // The CASE uses the job's own channels when it has any, also if
            // they are all disabled: then the alert gets no deliveries.
            sqlx::query_scalar!(
                "SELECT c.id FROM channels c
                 WHERE c.organization_id = $1 AND c.id = ANY($3) AND c.enabled
                   AND CASE
                           WHEN EXISTS (SELECT 1 FROM job_channels jc WHERE jc.job_id = $2)
                               THEN c.id IN (SELECT jc.channel_id FROM job_channels jc
                                             WHERE jc.job_id = $2)
                           ELSE c.is_default
                       END
                 ORDER BY c.id",
                alert.organization_id,
                alert.job_id,
                &candidates,
            )
            .fetch_all(&mut *tx)
            .await?
        }
    };

    let limited =
        !channels.is_empty() && above_delivery_limit(&mut tx, alert, &channels, limits).await?;

    let alert_id = sqlx::query_scalar!(
        "INSERT INTO alerts (organization_id, job_id, run_number, kind, alarm_number, details,
                             created_at, delivery_limited)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
         RETURNING id",
        alert.organization_id,
        alert.job_id,
        alert.run_number,
        alert.kind.as_str(),
        alert.alarm_number,
        alert.details,
        alert.created_at,
        limited,
    )
    .fetch_one(&mut *tx)
    .await?;
    if limited {
        // A test alert above the limit rolls back (`channels::send_test`),
        // and the web handler logs it: no line here for an alert that does
        // not stay.
        if !is_test && DELIVERY_LIMIT_WARNINGS.allow(alert.organization_id) {
            tracing::warn!(
                target: "security",
                event = "organization_limit_reached",
                request_id = crate::request_id::current(),
                limit = "deliveries_per_day",
                organization_id = alert.organization_id,
                alert_id,
                max = limits.deliveries_per_organization_per_day,
                "the organization reached its daily delivery limit: its alerts get no \
                 deliveries (this line comes at most once each hour)"
            );
        }
        tx.commit().await?;
        return Ok(WrittenAlert {
            id: alert_id,
            kind: alert.kind,
            deliveries: 0,
            delivery_limited: true,
        });
    }

    // One delivery for each different receiver of a provider. Email
    // addresses are compared in lowercase, other receivers as written, both
    // with the spaces at the ends removed.
    let deliveries = sqlx::query!(
        "INSERT INTO deliveries (organization_id, alert_id, channel_id, channel_name,
                                 provider, receiver, next_attempt_at, created_at)
         SELECT organization_id, $1, id, name, provider, receiver, $3, $3
         FROM (SELECT DISTINCT ON (c.provider, r.receiver_key)
                      c.organization_id, c.id, c.name, c.provider, r.receiver, r.position
               FROM channels c
               CROSS JOIN LATERAL (
                   SELECT receiver, position,
                          CASE WHEN c.provider = 'email' THEN lower(btrim(receiver))
                               ELSE btrim(receiver) END AS receiver_key
                   FROM unnest(c.receivers) WITH ORDINALITY AS u(receiver, position)
               ) AS r
               WHERE c.organization_id = $2 AND c.id = ANY($4)
               ORDER BY c.provider, r.receiver_key, c.id, r.position) AS routed
         ORDER BY id, position",
        alert_id,
        alert.organization_id,
        alert.created_at,
        &channels,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(WrittenAlert {
        id: alert_id,
        kind: alert.kind,
        deliveries,
        delivery_limited: false,
    })
}

/// True when the deliveries of the alert would pass the daily delivery limit
/// of the organization: the deliveries of the last 24 hours (before the
/// alert time) and the new ones together. Take the delivery lock of the
/// organization first; the caller holds it until its commit.
async fn above_delivery_limit(
    connection: &mut PgConnection,
    alert: &NewAlert,
    channels: &[i64],
    limits: &Limits,
) -> Result<bool, sqlx::Error> {
    // The receivers of the routed channels: one for each different receiver
    // of a provider, as the insert of the deliveries counts them.
    let new = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM
               (SELECT DISTINCT c.provider,
                       CASE WHEN c.provider = 'email' THEN lower(btrim(r.receiver))
                            ELSE btrim(r.receiver) END
                FROM channels c CROSS JOIN LATERAL unnest(c.receivers) AS r(receiver)
                WHERE c.organization_id = $1 AND c.id = ANY($2)) AS routed"#,
        alert.organization_id,
        channels,
    )
    .fetch_one(&mut *connection)
    .await?;
    if new == 0 {
        return Ok(false);
    }
    limits::lock(
        connection,
        OrganizationLock::Deliveries,
        alert.organization_id,
    )
    .await?;
    let limit = limits.deliveries_per_organization_per_day;
    // Count at most `limit` rows: more do not change the answer.
    let used = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM
               (SELECT 1 FROM deliveries
                WHERE organization_id = $1 AND created_at > $2::timestamptz - interval '1 day'
                LIMIT $3) AS recent"#,
        alert.organization_id,
        alert.created_at,
        limit,
    )
    .fetch_one(&mut *connection)
    .await?;
    Ok(used + new > limit)
}
