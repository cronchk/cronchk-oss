//! The dispatcher: it sends the pending deliveries through the providers.
//!
//! The dispatcher keeps at most `MAX_IN_FLIGHT` sends at the same time. When
//! a send completes, it claims the next due delivery at once, so one slow
//! provider does not hold up the others. A claim sets a lease of 3 minutes
//! and counts the attempt, then commits. The dispatcher sends each delivery
//! with a time limit of 75 seconds (shorter than the lease) and records the
//! result in a new statement.
//!
//! A `Retry` error tries again after 1, 5, 15, 30 and 60 minutes (or later,
//! when the provider asks for a longer wait). Then the delivery fails. A
//! `Permanent` error fails the delivery at once. A provider that is not
//! configured follows the retry schedule, so that a short config mistake does
//! not drop the alerts.
//!
//! Before a send, the dispatcher applies the receiver rules of the install
//! (`ReceiverPolicy`, security F02): a provider or an email domain that the
//! install does not allow, or a receiver that did not confirm, fails the
//! delivery at once with no send (`Outcome::Refused`). Such a delivery is
//! not a provider failure: the report and the log count it apart.
//!
//! Fair claims (security F03): the claim for a provider takes the due
//! deliveries in turns of the organizations. In each organization, the
//! deliveries in flight (a lease that did not end, in any instance) come
//! first, then the due ones by time. A claim takes the deliveries by this
//! place, so an organization with a long queue gets its next delivery only
//! after each other organization with fewer deliveries in flight. A busy
//! organization cannot delay the alarms of the others.
//!
//! At the stop, the dispatcher claims no more deliveries and waits for the
//! sends in progress, up to a grace time. Then it stops them and gives back
//! their leases and attempts, so another dispatcher tries them again at
//! once. A provider can have the message already: it can arrive two times.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use cronchk_providers::{Catalog, SendError};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::watch;
use tokio::task::{Id, JoinSet};
use tracing::Instrument;

use crate::alert_text::{AlertInput, render};
use crate::alerts::AlertKind;
use crate::metrics::{DeliveryOutcome, Metrics, provider_label};
use crate::provider_status::{CheckResult, ProviderStatus};
use crate::receivers::ReceiverPolicy;

/// The most sends at the same time. Each send uses a database connection
/// only to record its result.
pub const MAX_IN_FLIGHT: usize = 8;

/// The most sends at the same time for one provider (or for all the
/// providers that are not configured). Two providers that hang then cannot
/// take all the places.
pub const MAX_IN_FLIGHT_PER_PROVIDER: usize = 3;

/// The longest time of one send. `LEASE` must be longer.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(75);

/// The time that a claim owns a delivery. It is longer than `SEND_TIMEOUT`
/// plus the record tries (3 tries, each with a wait of at most 10 seconds
/// for a database connection), so that no other dispatcher claims a
/// delivery while its send or its record is still in progress.
pub const LEASE: Duration = Duration::from_secs(180);

/// The waits before the second to the sixth attempt. After the sixth
/// attempt, the delivery fails.
pub const RETRY_DELAYS: [Duration; 5] = [
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
    Duration::from_secs(30 * 60),
    Duration::from_secs(60 * 60),
];

/// A fair claim of `limit` deliveries reads at most this number times
/// `limit` free deliveries of each organization: enough for some instances
/// that claim at the same time (each one skips the rows that another one
/// locks).
const CANDIDATES_PER_CLAIM: i64 = 4;

/// The time between two looks for due deliveries when nothing is in flight.
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// The tries to record the result of a send. A result that is not recorded
/// leaves the lease, and the delivery is sent again when the lease ends.
const RECORD_TRIES: u32 = 3;

/// The most characters of an error text in the database.
const MAX_ERROR_CHARS: usize = 500;

/// A claimed delivery, with what the dispatcher needs to render the alert.
#[derive(Clone, Debug)]
pub struct Claimed {
    pub id: i64,
    pub provider: String,
    pub receiver: String,
    /// The number of this attempt (1 for the first).
    pub attempts: i32,
    pub kind: String,
    pub details: Value,
    pub job_id: Option<i64>,
    pub organization_name: String,
    pub language: String,
    pub slug: String,
    /// True when the receiver confirmed the alerts of the organization.
    pub confirmed: bool,
}

/// The result of one send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// Try again after this wait.
    Retry {
        error: String,
        wait: Duration,
    },
    Failed {
        error: String,
    },
    /// The receiver rules of the install refuse the delivery: it fails with
    /// this reason and no send. This is not a provider failure.
    Refused {
        reason: String,
    },
}

/// What one cycle did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DispatchReport {
    pub sent: usize,
    pub retried: usize,
    /// Deliveries that failed at the provider (or with no more tries).
    pub failed: usize,
    /// Deliveries that the receiver rules refused (they fail with no send).
    pub refused: usize,
}

/// Sends the pending deliveries.
pub struct Dispatcher {
    /// The metrics of the sends (`with_metrics`). `new` gives metrics that
    /// nobody reads.
    metrics: Arc<Metrics>,
    pool: PgPool,
    catalog: Arc<Catalog>,
    public_url: String,
    policy: ReceiverPolicy,
}

impl Dispatcher {
    /// A dispatcher with no receiver rules: each delivery can go.
    pub fn new(pool: PgPool, catalog: Arc<Catalog>, public_url: String) -> Dispatcher {
        Dispatcher {
            metrics: Arc::default(),
            pool,
            catalog,
            public_url: public_url.trim_end_matches('/').to_string(),
            policy: ReceiverPolicy::default(),
        }
    }

    /// Apply the receiver rules of the install before each send.
    pub fn with_policy(mut self, policy: ReceiverPolicy) -> Dispatcher {
        self.policy = policy;
        self
    }

    /// Claim at most `limit` due deliveries, for all providers, in time
    /// order (no fair order: see `claim_for`).
    pub async fn claim(&self, limit: i64) -> Result<Vec<Claimed>, sqlx::Error> {
        self.claim_for(limit, None, &[]).await
    }

    /// Count the sends in these metrics (`AppState::metrics`).
    pub fn with_metrics(mut self, metrics: Arc<Metrics>) -> Dispatcher {
        self.metrics = metrics;
        self
    }

    /// Claim at most `limit` due deliveries: only for the provider `only`
    /// when it is given, and never for the providers in `except`.
    ///
    /// The claim for one provider is fair between the organizations (see the
    /// module notes and `claim_fair`). The claim with no `only` (the
    /// providers that the catalog does not have, and `claim`) takes the due
    /// deliveries in time order: nothing goes out for a provider that is not
    /// configured (each delivery follows the retry schedule), so their order
    /// does not delay an alarm.
    ///
    /// The queries compare with `now()`, not `clock_timestamp()`: an index
    /// condition cannot use a volatile function. Each query is its own short
    /// transaction, so `now()` is the time of the claim.
    pub async fn claim_for(
        &self,
        limit: i64,
        only: Option<&str>,
        except: &[String],
    ) -> Result<Vec<Claimed>, sqlx::Error> {
        match only {
            Some(provider) if except.iter().any(|kind| kind == provider) => Ok(Vec::new()),
            Some(provider) => self.claim_fair(limit, provider).await,
            None => self.claim_in_time_order(limit, except).await,
        }
    }

    /// Claim at most `limit` due deliveries of one provider, fairly between
    /// the organizations (security F03).
    ///
    /// The place of a free due delivery in its organization is the number of
    /// deliveries of the organization in flight (a lease that did not end,
    /// in any instance) plus its rank among the free due ones by time. The
    /// claim takes the lowest places first. Only the first `limit` free
    /// deliveries of each organization can be in a claim, so the query reads
    /// only a few of each organization (`CANDIDATES_PER_CLAIM` times
    /// `limit`, so that claims of other instances at the same time, which
    /// skip the rows that this claim locks, still find deliveries). It finds
    /// the organizations with pending deliveries of the provider with a skip
    /// scan of `deliveries_pending_organization` (one index probe for each
    /// organization, with no time condition, so that the pending retries of
    /// an organization are not read), and the deliveries in flight with
    /// `deliveries_leased`. The cost grows with the number of organizations
    /// with pending deliveries, not with the number of deliveries.
    async fn claim_fair(&self, limit: i64, provider: &str) -> Result<Vec<Claimed>, sqlx::Error> {
        sqlx::query_as!(
            Claimed,
            r#"WITH RECURSIVE pending_organizations(organization_id) AS (
                   (SELECT organization_id FROM deliveries
                    WHERE status = 'pending' AND provider = $2
                    ORDER BY organization_id
                    LIMIT 1)
                   UNION ALL
                   SELECT (SELECT d.organization_id FROM deliveries d
                           WHERE d.status = 'pending' AND d.provider = $2
                             AND d.organization_id > o.organization_id
                           ORDER BY d.organization_id
                           LIMIT 1)
                   FROM pending_organizations o
                   WHERE o.organization_id IS NOT NULL
               ),
               candidates AS (
                   SELECT first.id, first.next_attempt_at, in_flight.count + first.rank AS place
                   FROM pending_organizations o
                   CROSS JOIN LATERAL (
                       SELECT count(*) AS count FROM deliveries l
                       WHERE l.status = 'pending' AND l.provider = $2
                         AND l.organization_id = o.organization_id
                         AND l.lease_until IS NOT NULL AND l.lease_until > now()
                   ) in_flight
                   CROSS JOIN LATERAL (
                       SELECT f.id, f.next_attempt_at,
                              row_number() OVER (ORDER BY f.next_attempt_at, f.id) AS rank
                       FROM (SELECT id, next_attempt_at FROM deliveries
                             WHERE status = 'pending' AND provider = $2
                               AND organization_id = o.organization_id
                               AND next_attempt_at <= now()
                               AND (lease_until IS NULL OR lease_until <= now())
                             ORDER BY next_attempt_at, id
                             LIMIT $1::bigint * $4::bigint) f
                   ) first
                   WHERE o.organization_id IS NOT NULL
               ),
               claimed AS (
                   UPDATE deliveries d
                   SET lease_until = now() + $3::bigint * interval '1 second',
                       attempts = d.attempts + 1
                   FROM (SELECT free.id
                         FROM deliveries free
                         JOIN candidates c ON c.id = free.id
                         WHERE free.status = 'pending' AND free.next_attempt_at <= now()
                           AND (free.lease_until IS NULL OR free.lease_until <= now())
                         ORDER BY c.place, c.next_attempt_at, c.id
                         LIMIT $1
                         FOR UPDATE OF free SKIP LOCKED) due
                   WHERE d.id = due.id
                   RETURNING d.id, d.alert_id, d.organization_id, d.provider, d.receiver,
                             d.attempts
               )
               SELECT c.id AS "id!", c.provider AS "provider!", c.receiver AS "receiver!",
                      c.attempts AS "attempts!", a.kind, a.details, a.job_id,
                      o.name AS organization_name, o.language, o.slug,
                      EXISTS (SELECT 1 FROM receiver_confirmations rc
                              WHERE rc.organization_id = c.organization_id
                                AND rc.provider = c.provider
                                AND rc.receiver = CASE WHEN c.provider = 'email'
                                                       THEN lower(btrim(c.receiver))
                                                       ELSE btrim(c.receiver) END
                                AND rc.confirmed_at IS NOT NULL) AS "confirmed!"
               FROM claimed c
               JOIN alerts a ON a.organization_id = c.organization_id AND a.id = c.alert_id
               JOIN organizations o ON o.id = c.organization_id
               ORDER BY c.id"#,
            limit,
            provider,
            i64::try_from(LEASE.as_secs()).unwrap_or(180),
            CANDIDATES_PER_CLAIM,
        )
        .fetch_all(&self.pool)
        .await
    }

    /// Claim at most `limit` due deliveries of the providers that are not in
    /// `except`, in time order.
    async fn claim_in_time_order(
        &self,
        limit: i64,
        except: &[String],
    ) -> Result<Vec<Claimed>, sqlx::Error> {
        sqlx::query_as!(
            Claimed,
            r#"WITH claimed AS (
                   UPDATE deliveries d
                   SET lease_until = now() + $3::bigint * interval '1 second',
                       attempts = d.attempts + 1
                   FROM (SELECT id FROM deliveries
                         WHERE status = 'pending' AND next_attempt_at <= now()
                           AND (lease_until IS NULL OR lease_until <= now())
                           AND NOT (provider = ANY($2::text[]))
                         ORDER BY next_attempt_at, id
                         LIMIT $1
                         FOR UPDATE SKIP LOCKED) due
                   WHERE d.id = due.id
                   RETURNING d.id, d.alert_id, d.organization_id, d.provider, d.receiver,
                             d.attempts
               )
               SELECT c.id AS "id!", c.provider AS "provider!", c.receiver AS "receiver!",
                      c.attempts AS "attempts!", a.kind, a.details, a.job_id,
                      o.name AS organization_name, o.language, o.slug,
                      EXISTS (SELECT 1 FROM receiver_confirmations rc
                              WHERE rc.organization_id = c.organization_id
                                AND rc.provider = c.provider
                                AND rc.receiver = CASE WHEN c.provider = 'email'
                                                       THEN lower(btrim(c.receiver))
                                                       ELSE btrim(c.receiver) END
                                AND rc.confirmed_at IS NOT NULL) AS "confirmed!"
               FROM claimed c
               JOIN alerts a ON a.organization_id = c.organization_id AND a.id = c.alert_id
               JOIN organizations o ON o.id = c.organization_id
               ORDER BY c.id"#,
            limit,
            except,
            i64::try_from(LEASE.as_secs()).unwrap_or(180),
        )
        .fetch_all(&self.pool)
        .await
    }

    /// Send one claimed delivery and give the outcome. It does not write to
    /// the database.
    pub async fn send(&self, delivery: &Claimed) -> Outcome {
        let Some(provider) = self.catalog.get(&delivery.provider).cloned() else {
            return outcome(
                delivery.attempts,
                Err(SendError::retry(format!(
                    "provider not configured: {}",
                    delivery.provider
                ))),
            );
        };
        if let Some(reason) =
            self.policy
                .refusal(&delivery.provider, &delivery.receiver, delivery.confirmed)
        {
            return Outcome::Refused {
                reason: reason.to_string(),
            };
        }
        let Some(kind) = AlertKind::parse(&delivery.kind) else {
            return Outcome::Failed {
                error: format!("unknown alert kind: {}", delivery.kind),
            };
        };
        let link = self.link(kind, delivery);
        let message = render(&AlertInput {
            kind,
            language: &delivery.language,
            organization: &delivery.organization_name,
            details: &delivery.details,
            link: Some(&link),
        });
        let started = Instant::now();
        let result =
            match tokio::time::timeout(SEND_TIMEOUT, provider.send(&delivery.receiver, &message))
                .await
            {
                Ok(result) => result,
                Err(_) => Err(SendError::retry(format!(
                    "the provider did not answer in {} seconds",
                    SEND_TIMEOUT.as_secs()
                ))),
            };
        self.metrics
            .send_duration(&delivery.provider, started.elapsed());
        outcome(delivery.attempts, result)
    }

    /// The link of an alert: the job page, or the dashboard when the alert
    /// has no job (a test alert, or a deleted job).
    fn link(&self, kind: AlertKind, delivery: &Claimed) -> String {
        let dashboard = format!("{}/o/{}", self.public_url, delivery.slug);
        match (kind, delivery.job_id) {
            (AlertKind::Test, _) | (_, None) => dashboard,
            (_, Some(job_id)) => format!("{dashboard}/jobs/{job_id}"),
        }
    }

    /// Write the outcome of an attempt. A result for an attempt that is not
    /// the last one (the lease ended and another claim came) changes
    /// nothing. Return true when the row changed.
    pub async fn record(
        &self,
        id: i64,
        attempt: i32,
        outcome: &Outcome,
    ) -> Result<bool, sqlx::Error> {
        Ok(self.write_result(id, attempt, outcome).await?.is_some())
    }

    /// Like `record`. Return `None` when the row did not change.
    async fn write_result(
        &self,
        id: i64,
        attempt: i32,
        outcome: &Outcome,
    ) -> Result<Option<Recorded>, sqlx::Error> {
        let result = match outcome {
            Outcome::Sent => {
                // The delivery has the time of its alert (`created_at`).
                let delay = sqlx::query_scalar!(
                    r#"UPDATE deliveries
                       SET status = 'sent', sent_at = clock_timestamp(), lease_until = NULL,
                           last_error = ''
                       WHERE id = $1 AND attempts = $2 AND status = 'pending'
                       RETURNING EXTRACT(EPOCH FROM sent_at - created_at)::float8 AS "delay!""#,
                    id,
                    attempt,
                )
                .fetch_optional(&self.pool)
                .await?;
                return Ok(delay.map(|seconds| Recorded {
                    delay_seconds: Some(seconds),
                }));
            }
            Outcome::Retry { error, wait } => {
                sqlx::query!(
                    "UPDATE deliveries
                     SET next_attempt_at = clock_timestamp() + $3::bigint * interval '1 second',
                         lease_until = NULL, last_error = $4
                     WHERE id = $1 AND attempts = $2 AND status = 'pending'",
                    id,
                    attempt,
                    i64::try_from(wait.as_secs()).unwrap_or(i64::MAX),
                    cut(error),
                )
                .execute(&self.pool)
                .await?
            }
            Outcome::Failed { error } | Outcome::Refused { reason: error } => {
                sqlx::query!(
                    "UPDATE deliveries
                     SET status = 'failed', lease_until = NULL, last_error = $3
                     WHERE id = $1 AND attempts = $2 AND status = 'pending'",
                    id,
                    attempt,
                    cut(error),
                )
                .execute(&self.pool)
                .await?
            }
        };
        Ok((result.rows_affected() == 1).then_some(Recorded {
            delay_seconds: None,
        }))
    }

    /// Write the outcome, with `RECORD_TRIES` tries. Return `None` when the
    /// row did not change.
    async fn record_with_tries(
        &self,
        delivery: &Claimed,
        outcome: &Outcome,
    ) -> Result<Option<Recorded>, sqlx::Error> {
        let mut tries = 0;
        loop {
            tries += 1;
            match self
                .write_result(delivery.id, delivery.attempts, outcome)
                .await
            {
                Ok(recorded) => return Ok(recorded),
                Err(error) if tries < RECORD_TRIES => {
                    tracing::warn!(delivery_id = delivery.id, error = %error, "cannot record a delivery result; trying again");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Give back the leases and the attempts of sends that the stop ended,
    /// so that another dispatcher tries them again at once. A delivery whose
    /// result is recorded (its lease is cleared) does not change.
    pub async fn release(&self, in_flight: &[(i64, i32)]) -> Result<u64, sqlx::Error> {
        let released = self.release_ids(in_flight).await?;
        Ok(u64::try_from(released.len()).unwrap_or(u64::MAX))
    }

    /// Like `release`. Return the ids of the deliveries that changed.
    async fn release_ids(&self, in_flight: &[(i64, i32)]) -> Result<Vec<i64>, sqlx::Error> {
        let ids: Vec<i64> = in_flight.iter().map(|(id, _)| *id).collect();
        let attempts: Vec<i32> = in_flight.iter().map(|(_, attempt)| *attempt).collect();
        sqlx::query_scalar!(
            "UPDATE deliveries d
             SET lease_until = NULL, attempts = d.attempts - 1
             FROM unnest($1::bigint[], $2::int[]) AS r(id, attempt)
             WHERE d.id = r.id AND d.attempts = r.attempt AND d.status = 'pending'
               AND d.lease_until IS NOT NULL
             RETURNING d.id",
            &ids,
            &attempts,
        )
        .fetch_all(&self.pool)
        .await
    }

    /// Send until no delivery is due and no send is in flight, or until
    /// `stop` turns true (then wait for the sends in flight). Tests use this.
    pub async fn run_cycle(
        self: &Arc<Self>,
        stop: &watch::Receiver<bool>,
    ) -> Result<DispatchReport, sqlx::Error> {
        let mut pump = Pump::new(self.clone());
        loop {
            if !*stop.borrow() {
                pump.fill().await?;
            }
            match pump.sends.join_next_with_id().await {
                Some(joined) => pump.finish(joined),
                None => return Ok(pump.report),
            }
        }
    }
}

/// A result that `write_result` wrote.
struct Recorded {
    /// For a sent delivery: the seconds from the alert to the send, from the
    /// database clock.
    delay_seconds: Option<f64>,
}

/// What a send task gives back: the delivery, the outcome and the result of
/// the record (`None`: the row did not change).
type SendResult = (Claimed, Outcome, Result<Option<Recorded>, sqlx::Error>);

/// A send in flight.
struct InFlight {
    delivery: i64,
    attempt: i32,
    /// The `provider` label of the metrics.
    provider: &'static str,
    /// The provider, or `NOT_CONFIGURED` for a provider that the catalog does
    /// not have.
    group: String,
}

/// The group of the providers that the catalog does not have.
const NOT_CONFIGURED: &str = "";

/// The sends in flight.
struct Pump {
    dispatcher: Arc<Dispatcher>,
    sends: JoinSet<SendResult>,
    in_flight: HashMap<Id, InFlight>,
    report: DispatchReport,
    /// The group that claims first in the next fill. The groups take turns,
    /// so that no group always gets the free places first.
    next_group: usize,
}

impl Pump {
    fn new(dispatcher: Arc<Dispatcher>) -> Pump {
        Pump {
            dispatcher,
            sends: JoinSet::new(),
            in_flight: HashMap::new(),
            report: DispatchReport::default(),
            next_group: 0,
        }
    }

    /// Claim due deliveries for the free places and start their sends.
    /// Return the number of new sends.
    async fn fill(&mut self) -> Result<usize, sqlx::Error> {
        let configured: Vec<String> = self
            .dispatcher
            .catalog
            .kinds()
            .map(str::to_string)
            .collect();
        let mut groups: Vec<&str> = configured.iter().map(String::as_str).collect();
        groups.push(NOT_CONFIGURED);
        let first = self.next_group % groups.len();
        groups.rotate_left(first);
        self.next_group = self.next_group.wrapping_add(1);
        let mut count = 0;
        for group in groups {
            let room = MAX_IN_FLIGHT
                .saturating_sub(self.sends.len())
                .min(MAX_IN_FLIGHT_PER_PROVIDER.saturating_sub(self.in_group(group)));
            if room == 0 {
                continue;
            }
            let limit = i64::try_from(room).unwrap_or(1);
            let claimed = if group == NOT_CONFIGURED {
                self.dispatcher.claim_for(limit, None, &configured).await?
            } else {
                self.dispatcher.claim_for(limit, Some(group), &[]).await?
            };
            count += claimed.len();
            for delivery in claimed {
                self.start(delivery, group.to_string());
            }
        }
        Ok(count)
    }

    /// The number of sends in flight for a group.
    fn in_group(&self, group: &str) -> usize {
        self.in_flight
            .values()
            .filter(|send| send.group == group)
            .count()
    }

    fn start(&mut self, delivery: Claimed, group: String) {
        let dispatcher = self.dispatcher.clone();
        let in_flight = InFlight {
            delivery: delivery.id,
            attempt: delivery.attempts,
            provider: provider_label(&delivery.provider),
            group,
        };
        dispatcher.metrics.send_started(in_flight.provider);
        // The send and the record are in this span. The receiver is not a
        // field: it is personal data.
        let span = tracing::info_span!(
            "dispatch",
            delivery_id = delivery.id,
            provider = delivery.provider.as_str(),
            attempt = delivery.attempts
        );
        let handle = self.sends.spawn(
            async move {
                let outcome = dispatcher.send(&delivery).await;
                let recorded = dispatcher.record_with_tries(&delivery, &outcome).await;
                (delivery, outcome, recorded)
            }
            .instrument(span),
        );
        self.in_flight.insert(handle.id(), in_flight);
    }

    /// Count and log a completed send.
    fn finish(&mut self, joined: Result<(Id, SendResult), tokio::task::JoinError>) {
        let metrics = self.dispatcher.metrics.clone();
        let (delivery, outcome, recorded) = match joined {
            Ok((id, result)) => {
                self.in_flight.remove(&id);
                result
            }
            Err(error) => {
                let send = self.in_flight.remove(&error.id());
                if let Some(send) = &send {
                    metrics.send_finished(send.provider, DeliveryOutcome::NotRecorded);
                }
                tracing::error!(
                    delivery_id = send.as_ref().map(|send| send.delivery),
                    attempt = send.as_ref().map(|send| send.attempt),
                    error = %error,
                    "a delivery task stopped with a panic"
                );
                return;
            }
        };
        let provider = provider_label(&delivery.provider);
        let recorded = match recorded {
            Err(error) => {
                metrics.send_finished(provider, DeliveryOutcome::NotRecorded);
                tracing::error!(delivery_id = delivery.id, error = %error, "cannot record a delivery result");
                return;
            }
            Ok(None) => {
                metrics.send_finished(provider, DeliveryOutcome::NotRecorded);
                // The lease ended and another claim came: the newer attempt
                // owns the row.
                tracing::warn!(
                    delivery_id = delivery.id,
                    attempt = delivery.attempts,
                    "a delivery result came after its lease ended; it is not recorded"
                );
                return;
            }
            Ok(Some(recorded)) => recorded,
        };
        match &outcome {
            Outcome::Sent => {
                self.report.sent += 1;
                metrics.send_finished(provider, DeliveryOutcome::Sent);
                if let Some(seconds) = recorded.delay_seconds {
                    metrics.delivery_delay(&delivery.provider, seconds);
                }
            }
            Outcome::Retry { error, wait } => {
                self.report.retried += 1;
                metrics.send_finished(provider, DeliveryOutcome::Retry);
                tracing::warn!(
                    delivery_id = delivery.id,
                    provider = %delivery.provider,
                    attempt = delivery.attempts,
                    wait_seconds = wait.as_secs(),
                    // A provider error can quote the receiver (security F07).
                    error = %crate::security::redact_receiver(error, &delivery.receiver),
                    "a delivery will try again"
                );
            }
            Outcome::Failed { error } => {
                self.report.failed += 1;
                metrics.send_finished(provider, DeliveryOutcome::Failed);
                tracing::warn!(
                    delivery_id = delivery.id,
                    provider = %delivery.provider,
                    attempt = delivery.attempts,
                    // A provider error can quote the receiver (security F07).
                    error = %crate::security::redact_receiver(error, &delivery.receiver),
                    "a delivery failed"
                );
            }
            Outcome::Refused { reason } => {
                // The alert log of the organization shows the reason. The
                // reason is a fixed text with no receiver.
                self.report.refused += 1;
                metrics.send_finished(provider, DeliveryOutcome::Refused);
                tracing::debug!(
                    delivery_id = delivery.id,
                    provider = %delivery.provider,
                    reason = %reason,
                    "the receiver rules refused a delivery"
                );
            }
        }
    }

    /// Stop the sends in flight and give back their leases and attempts.
    async fn release_all(&mut self) {
        self.sends.abort_all();
        // A send can complete before the abort: count it, and do not give it
        // back. Only the sends that the abort stopped stay in `in_flight`.
        while let Some(joined) = self.sends.join_next_with_id().await {
            match joined {
                Err(error) if error.is_cancelled() => {}
                joined => self.finish(joined),
            }
        }
        let stopped: Vec<InFlight> = self.in_flight.drain().map(|(_, send)| send).collect();
        if stopped.is_empty() {
            return;
        }
        let in_flight: Vec<(i64, i32)> = stopped
            .iter()
            .map(|send| (send.delivery, send.attempt))
            .collect();
        // A send whose lease ended (another claim owns the row now) is not
        // given back: its result is not recorded.
        let released = match self.dispatcher.release_ids(&in_flight).await {
            Ok(released) => {
                tracing::warn!(
                    count = released.len(),
                    "the stop ended sends in progress; they are tried again"
                );
                released
            }
            Err(error) => {
                tracing::error!(error = %error, "cannot give back the leases at the stop");
                Vec::new()
            }
        };
        for send in stopped {
            let outcome = if released.contains(&send.delivery) {
                DeliveryOutcome::Released
            } else {
                DeliveryOutcome::NotRecorded
            };
            self.dispatcher
                .metrics
                .send_finished(send.provider, outcome);
        }
    }
}

/// A pump that stops with sends in flight (an error of `run_cycle`, or an
/// abort of the dispatcher task) stops their tasks: count them as
/// `not_recorded`, so that the in-flight gauge goes back to 0.
impl Drop for Pump {
    fn drop(&mut self) {
        for (_, send) in self.in_flight.drain() {
            self.dispatcher
                .metrics
                .send_finished(send.provider, DeliveryOutcome::NotRecorded);
        }
    }
}

/// Send the due deliveries until `stop` turns true. Then claim no more, wait
/// for the sends in flight until `grace` after the stop signal (the time in
/// `signal`, or the time when the dispatcher sees the stop), and give back
/// the leases of the sends that did not complete.
pub async fn run(
    dispatcher: Arc<Dispatcher>,
    mut stop: watch::Receiver<bool>,
    signal: Arc<OnceLock<Instant>>,
    grace: Duration,
) {
    let mut pump = Pump::new(dispatcher);
    let mut ticker = tokio::time::interval(POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut report = DispatchReport::default();
    loop {
        // A claim is never cancelled: Postgres can commit it after the
        // future is gone, and the rows would keep their leases. The claimed
        // rows go into `in_flight` before the next wait, so the stop can give
        // them back.
        if let Err(error) = pump.fill().await {
            tracing::error!(error = %error, "cannot claim deliveries");
        }
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break,
            Some(joined) = pump.sends.join_next_with_id() => pump.finish(joined),
            _ = ticker.tick() => {}
        }
        if pump.report != report {
            report = pump.report;
            tracing::debug!(
                sent = report.sent,
                retried = report.retried,
                failed = report.failed,
                refused = report.refused,
                "dispatcher totals"
            );
        }
    }
    let deadline = signal.get().copied().unwrap_or_else(Instant::now) + grace;
    let waited = tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), async {
        while let Some(joined) = pump.sends.join_next_with_id().await {
            pump.finish(joined);
        }
    })
    .await;
    if waited.is_err() {
        pump.release_all().await;
    }
    tracing::info!("dispatcher stopped");
}

/// The outcome of attempt number `attempt`.
pub fn outcome(attempt: i32, result: Result<(), SendError>) -> Outcome {
    match result {
        Ok(()) => Outcome::Sent,
        Err(SendError::Permanent(error)) => Outcome::Failed { error },
        Err(SendError::Retry { reason, after }) => {
            let index = usize::try_from(attempt.max(1) - 1).unwrap_or(usize::MAX);
            match RETRY_DELAYS.get(index) {
                Some(delay) => Outcome::Retry {
                    error: reason,
                    wait: after.map_or(*delay, |after| after.max(*delay)),
                },
                None => Outcome::Failed {
                    error: format!("{reason} (no more tries after {attempt} attempts)"),
                },
            }
        }
    }
}

/// An error text for the database: at most `MAX_ERROR_CHARS` characters.
fn cut(error: &str) -> String {
    error.chars().take(MAX_ERROR_CHARS).collect()
}

/// Check the settings of each configured provider at the start, then again
/// each `interval` (`provider_check_interval_minutes`). This task does not
/// stop by itself: `serve` aborts it at the stop.
pub async fn run_provider_checks(
    catalog: Arc<Catalog>,
    status: Arc<ProviderStatus>,
    interval: Duration,
) {
    loop {
        check_providers(catalog.clone(), status.clone()).await;
        tokio::time::sleep(interval).await;
    }
}

/// Check the settings of each configured provider with the provider (an
/// online check), and record each result in `status`.
///
/// The first check of a provider logs its result. A later check logs only a
/// change of the result: a WARN line when the provider changes from `ok`
/// to failed or no answer in time (or from one of these to the other), and
/// an INFO line when it works again. A check with the same result logs at
/// DEBUG.
pub async fn check_providers(catalog: Arc<Catalog>, status: Arc<ProviderStatus>) {
    let mut checks = JoinSet::new();
    // The provider of each check, for a check that stops with a panic.
    let mut kinds = HashMap::new();
    for kind in catalog.kinds() {
        let Some(provider) = catalog.get(kind).cloned() else {
            continue;
        };
        let handle = checks.spawn(async move {
            let result = tokio::time::timeout(SEND_TIMEOUT, provider.check_settings()).await;
            (kind, result)
        });
        kinds.insert(handle.id(), kind);
    }
    while let Some(joined) = checks.join_next_with_id().await {
        let joined = joined.map(|(_, result)| result);
        let (kind, result, error) = match joined {
            Ok((kind, Ok(Ok(())))) => (kind, CheckResult::Ok, None),
            Ok((kind, Ok(Err(error)))) => (
                kind,
                CheckResult::Failed,
                Some(crate::security::redact(&error.to_string())),
            ),
            Ok((kind, Err(_))) => (kind, CheckResult::TimedOut, None),
            Err(error) => {
                tracing::error!(error = %error, "a provider check stopped with a panic");
                match kinds.get(&error.id()) {
                    Some(kind) => (*kind, CheckResult::Failed, None),
                    None => continue,
                }
            }
        };
        let previous = status.get(kind).map(|check| check.result);
        status.record(kind, result);
        log_check(kind, previous, result, error.as_deref());
    }
}

/// Log the result of a provider check, as `check_providers` says.
fn log_check(kind: &str, previous: Option<CheckResult>, result: CheckResult, error: Option<&str>) {
    let changed = previous != Some(result);
    match result {
        // The first check, or the provider works again.
        CheckResult::Ok if changed => match previous {
            None => tracing::info!(provider = kind, "the provider settings work"),
            Some(_) => tracing::info!(provider = kind, "the provider settings work again"),
        },
        // The first check, a change from ok, or a change from one failure
        // to another (such as from a refused token to no answer).
        CheckResult::TimedOut if changed => tracing::warn!(
            provider = kind,
            "the provider settings check did not complete in time"
        ),
        CheckResult::Failed if changed => tracing::warn!(
            provider = kind,
            error = error.unwrap_or("-"),
            "the provider settings check failed"
        ),
        // The same result as the last check.
        _ => tracing::debug!(
            provider = kind,
            ok = result == CheckResult::Ok,
            error = error.unwrap_or("-"),
            "the provider settings check has the same result"
        ),
    }
}
