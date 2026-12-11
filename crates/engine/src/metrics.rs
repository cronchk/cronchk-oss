//! The metrics of the instance, in the OpenMetrics text format.
//!
//! The metrics listener (`metrics_listen`, off by default) serves them at
//! `GET /metrics` (`router`). docs/proposals/observability.md, sections 4.2
//! to 4.4.1, gives the list and the rules. Each instance counts its own work.
//!
//! Label rules:
//! - Each label has a fixed set of values. An unknown value maps to a fixed
//!   value: `other`, or `(no route)` for a path with no route. HTTP metrics
//!   use the route pattern, never the path.
//! - A label never holds an organization, job, run, key, user, receiver,
//!   host, IP address, URL, path or error text.
//! - Each known label value starts at 0, so that `rate()` and alert rules
//!   work before the first event. The HTTP series are the exception: they
//!   start with the first request of their route.
//! - Count a state change only after its transaction commits. The store
//!   functions give what they wrote; the callers count it after the commit.
//!
//! A metric update never runs a database query and never holds a lock across
//! an await. A scrape reads the pool, the checker health, the provider status
//! and the Argon2 slots from memory.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::error_handling::HandleErrorLayer;
use axum::extract::{ConnectInfo, MatchedPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Router};
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::metrics::info::Info;
use prometheus_client::registry::{Registry, Unit};
use sha2::{Digest, Sha256};
use tower::ServiceBuilder;

use crate::alerts::{AlertKind, WrittenAlert};
use crate::ping::Event;
use crate::provider_status::CheckResult;
use crate::server::AppState;
use crate::watchdog::Turn;

/// The content type of the OpenMetrics text format.
pub const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// The longest time of one request to the metrics listener.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The most open connections of the metrics listener. A scraper uses one or
/// two.
pub const MAX_CONNECTIONS: usize = 16;

/// The `route` label of a request that no route matched.
pub const NO_ROUTE: &str = "(no route)";

/// The `provider` label values: the providers of the catalog (Slack and
/// WhatsApp are optional there). Each other provider name counts as `other`.
pub const PROVIDERS: &[&str] = cronchk_providers::KINDS;

/// The label value for a value that is not in the fixed set.
const OTHER: &str = "other";

/// The `method` label values. Each other method counts as `other`.
const METHODS: [Method; 7] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

const HTTP_BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
const CHECKER_BUCKETS: [f64; 11] = [0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 15.0];
const SEND_BUCKETS: [f64; 10] = [0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 75.0];
const DELAY_BUCKETS: [f64; 10] = [1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 900.0, 3600.0];

/// An enum of label values, with `ALL` (each value, in the documented order)
/// and `as_str` (the label value).
macro_rules! label_values {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$doc])* $variant,)+
        }

        impl $name {
            /// Each value, in the documented order.
            pub const ALL: &'static [$name] = &[$($name::$variant,)+];

            /// The label value.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                }
            }
        }
    };
}

label_values! {
    /// The outcome of a ping request (`cronchk_ping_requests_total`). The
    /// ping handlers put it in the response extensions. A ping answer with no
    /// outcome (a timeout) counts as `busy`.
    PingOutcome {
        Accepted = "accepted",
        BadRequest = "bad_request",
        Unauthorized = "unauthorized",
        TooLarge = "too_large",
        /// The limit of each key.
        RateLimited = "rate_limited",
        /// The rate limit of the organization: all its keys together (S3).
        OrganizationRateLimited = "organization_rate_limited",
        /// A limit of the organization, such as its job limit (S3).
        LimitReached = "limit_reached",
        /// The limit of unknown keys for each client address.
        LookupLimited = "lookup_limited",
        Busy = "busy",
        Error = "error",
    }
}

label_values! {
    /// Where the API key of a ping came from.
    PingAuth {
        Header = "header",
        Path = "path",
    }
}

label_values! {
    /// The source of an API key check (`cronchk_api_key_lookups_total`).
    KeySource {
        Cache = "cache",
        /// A cache miss: one database query.
        Database = "database",
    }
}

label_values! {
    /// The outcome of a log-in attempt (`cronchk_login_attempts_total`).
    LoginOutcome {
        Ok = "ok",
        BadCredentials = "bad_credentials",
        RateLimited = "rate_limited",
    }
}

label_values! {
    /// The result of a checker cycle (`cronchk_checker_cycles_total`).
    CycleResult {
        Completed = "completed",
        /// The cycle used its time budget; the next cycle continues.
        BudgetUsed = "budget_used",
        Stopped = "stopped",
        Failed = "failed",
        Panicked = "panicked",
    }
}

label_values! {
    /// The result of one send (`cronchk_delivery_attempts_total`).
    DeliveryOutcome {
        Sent = "sent",
        Retry = "retry",
        /// Final: the delivery failed.
        Failed = "failed",
        /// The result is not in the database: the lease ended first, the
        /// record failed, or the send task stopped with a panic. The
        /// delivery is tried again when its lease ends.
        NotRecorded = "not_recorded",
        /// The stop gave the lease back.
        Released = "released",
        /// Final, with no send: the receiver rules of S2 refused the delivery
        /// (provider or email domain not allowed, receiver not confirmed).
        /// Not a provider error.
        Refused = "refused",
    }
}

label_values! {
    /// The status of a provider (`cronchk_provider_status`).
    ProviderState {
        Ok = "ok",
        Failed = "failed",
        NotConfigured = "not_configured",
        Unchecked = "unchecked",
    }
}

label_values! {
    /// The result of a watchdog turn (`cronchk_watchdog_turns_total`).
    WatchdogResult {
        Pinged = "pinged",
        Skipped = "skipped",
        Failed = "failed",
    }
}

/// The alert kinds, in the documented order.
const ALERT_KINDS: [AlertKind; 4] = [
    AlertKind::Late,
    AlertKind::Failed,
    AlertKind::Recovered,
    AlertKind::Test,
];

/// The ping events, in the documented order.
const EVENTS: [Event; 3] = [Event::Start, Event::Success, Event::Fail];

fn event_label(event: Event) -> &'static str {
    match event {
        Event::Start => "start",
        Event::Success => "success",
        Event::Fail => "fail",
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct HttpLabels {
    route: String,
    method: &'static str,
    status: u16,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct RouteLabel {
    route: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct PingLabels {
    outcome: &'static str,
    auth: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct EventLabel {
    event: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct SourceLabel {
    source: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct OutcomeLabel {
    outcome: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ResultLabel {
    result: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct AlertLabels {
    kind: &'static str,
    routed: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderLabel {
    provider: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabel {
    kind: &'static str,
}

/// The label set of a metric with no labels, in a family: a family can be
/// cleared, so the metric can leave the output (an install gauge after a
/// failed stats read).
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct NoLabels {}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct DeliveryLabels {
    provider: &'static str,
    outcome: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ProviderStatusLabels {
    provider: &'static str,
    status: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct StateLabel {
    state: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct BuildLabels {
    version: &'static str,
    providers_version: &'static str,
}

/// A family of histograms with the same buckets.
type Histograms<L> = Family<L, Histogram, fn() -> Histogram>;

fn http_histogram() -> Histogram {
    Histogram::new(HTTP_BUCKETS)
}

fn send_histogram() -> Histogram {
    Histogram::new(SEND_BUCKETS)
}

fn delay_histogram() -> Histogram {
    Histogram::new(DELAY_BUCKETS)
}

/// The metrics of one instance and their registry. `AppState::metrics` holds
/// them.
///
/// To add a metric: add a field, register it in `new` with the `cronchk_`
/// prefix (with no `_total` for a counter and with `Unit::Seconds` for a
/// time: the encoder adds the suffixes), set each known label value to 0
/// there, and add a method that counts it. Add it to README.md and to the
/// tests in `tests/metrics.rs`.
pub struct Metrics {
    registry: Registry,
    /// The time of the start. `cronchk_checker_last_cycle_age_seconds`
    /// counts from it before the first cycle.
    started: Instant,
    http_requests: Family<HttpLabels, Counter>,
    http_duration: Histograms<RouteLabel>,
    ping_requests: Family<PingLabels, Counter>,
    ping_events: Family<EventLabel, Counter>,
    key_lookups: Family<SourceLabel, Counter>,
    login_attempts: Family<OutcomeLabel, Counter>,
    checker_cycles: Family<ResultLabel, Counter>,
    checker_cycle_duration: Histogram,
    checker_last_cycle_age: Gauge<f64, AtomicU64>,
    runs_late: Counter,
    checker_job_errors: Counter,
    alerts_written: Family<AlertLabels, Counter>,
    delivery_attempts: Family<DeliveryLabels, Counter>,
    send_duration: Histograms<ProviderLabel>,
    delivery_delay: Histograms<ProviderLabel>,
    in_flight: Family<ProviderLabel, Gauge>,
    provider_status: Family<ProviderStatusLabels, Gauge>,
    watchdog_turns: Family<ResultLabel, Counter>,
    pool_connections: Family<StateLabel, Gauge>,
    pool_max: Gauge,
    argon2_jobs: Family<StateLabel, Gauge>,
    // The install gauges 22 to 28 (O4), from the stats query. Gauges 22 to 27
    // are empty when the last stats read failed.
    due_runs: Family<KindLabel, Gauge>,
    checker_lag: Family<KindLabel, Gauge<f64, AtomicU64>>,
    runs_open: Family<StateLabel, Gauge>,
    deliveries_pending: Family<ProviderLabel, Gauge>,
    oldest_pending_age: Family<ProviderLabel, Gauge<f64, AtomicU64>>,
    dispatcher_lag: Family<NoLabels, Gauge<f64, AtomicU64>>,
    db_stats_up: Gauge,
    /// The time of the last stats read. The lock lets one read run at a time.
    stats_read: tokio::sync::Mutex<Option<Instant>>,
}

/// The time that a stats read stays current: a scrape in this time uses it.
const STATS_CACHE: Duration = Duration::from_secs(15);

impl Default for Metrics {
    /// The metrics of an instance with no watchdog.
    fn default() -> Metrics {
        Metrics::new(false)
    }
}

impl Metrics {
    /// Register the instance metrics and set each known label value to 0.
    /// With `watchdog` false (no `watchdog_url`), the output has no watchdog
    /// series.
    pub fn new(watchdog: bool) -> Metrics {
        let metrics = Metrics {
            registry: Registry::default(),
            started: Instant::now(),
            http_requests: Family::default(),
            http_duration: Family::new_with_constructor(http_histogram),
            ping_requests: Family::default(),
            ping_events: Family::default(),
            key_lookups: Family::default(),
            login_attempts: Family::default(),
            checker_cycles: Family::default(),
            checker_cycle_duration: Histogram::new(CHECKER_BUCKETS),
            checker_last_cycle_age: Gauge::default(),
            runs_late: Counter::default(),
            checker_job_errors: Counter::default(),
            alerts_written: Family::default(),
            delivery_attempts: Family::default(),
            send_duration: Family::new_with_constructor(send_histogram),
            delivery_delay: Family::new_with_constructor(delay_histogram),
            in_flight: Family::default(),
            provider_status: Family::default(),
            watchdog_turns: Family::default(),
            pool_connections: Family::default(),
            pool_max: Gauge::default(),
            argon2_jobs: Family::default(),
            due_runs: Family::default(),
            checker_lag: Family::default(),
            runs_open: Family::default(),
            deliveries_pending: Family::default(),
            oldest_pending_age: Family::default(),
            dispatcher_lag: Family::default(),
            db_stats_up: Gauge::default(),
            stats_read: tokio::sync::Mutex::new(None),
        };
        metrics.set_known_values_to_zero();
        metrics.register(watchdog)
    }

    /// Make the series of each known label value, with the value 0.
    fn set_known_values_to_zero(&self) {
        for outcome in PingOutcome::ALL {
            for auth in PingAuth::ALL {
                self.ping_requests.get_or_create_owned(&PingLabels {
                    outcome: outcome.as_str(),
                    auth: auth.as_str(),
                });
            }
        }
        for event in EVENTS {
            self.ping_events.get_or_create_owned(&EventLabel {
                event: event_label(event),
            });
        }
        for source in KeySource::ALL {
            self.key_lookups.get_or_create_owned(&SourceLabel {
                source: source.as_str(),
            });
        }
        for outcome in LoginOutcome::ALL {
            self.login_attempts.get_or_create_owned(&OutcomeLabel {
                outcome: outcome.as_str(),
            });
        }
        for result in CycleResult::ALL {
            self.checker_cycles.get_or_create_owned(&ResultLabel {
                result: result.as_str(),
            });
        }
        for kind in ALERT_KINDS {
            for routed in ["true", "false"] {
                self.alerts_written.get_or_create_owned(&AlertLabels {
                    kind: kind.as_str(),
                    routed,
                });
            }
        }
        for provider in PROVIDERS.iter().copied().chain([OTHER]) {
            for outcome in DeliveryOutcome::ALL {
                self.delivery_attempts.get_or_create_owned(&DeliveryLabels {
                    provider,
                    outcome: outcome.as_str(),
                });
            }
            let label = ProviderLabel { provider };
            self.send_duration.get_or_create_owned(&label);
            self.delivery_delay.get_or_create_owned(&label);
            self.in_flight.get_or_create_owned(&label);
        }
        for &provider in PROVIDERS {
            for status in ProviderState::ALL {
                self.provider_status
                    .get_or_create_owned(&ProviderStatusLabels {
                        provider,
                        status: status.as_str(),
                    });
            }
        }
        for result in WatchdogResult::ALL {
            self.watchdog_turns.get_or_create_owned(&ResultLabel {
                result: result.as_str(),
            });
        }
        for state in ["idle", "in_use"] {
            self.pool_connections
                .get_or_create_owned(&StateLabel { state });
        }
        for state in ["in_use", "max"] {
            self.argon2_jobs.get_or_create_owned(&StateLabel { state });
        }
    }

    /// Register each metric (numbers 1 to 21 of section 4.3, then 29 and 30).
    fn register(mut self, watchdog: bool) -> Metrics {
        let registry = &mut self.registry;
        registry.register(
            "cronchk_build",
            "The versions of the engine and of the provider catalog",
            Info::new(BuildLabels {
                version: crate::VERSION,
                providers_version: cronchk_providers::VERSION,
            }),
        );
        let start_time = Gauge::<f64, AtomicU64>::default();
        start_time.set(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |since| since.as_secs_f64()),
        );
        registry.register_with_unit(
            "process_start_time",
            "The start time of the process, in Unix seconds",
            Unit::Seconds,
            start_time,
        );
        registry.register(
            "cronchk_http_requests",
            "The requests of the main listener, by route pattern, method and status",
            self.http_requests.clone(),
        );
        registry.register_with_unit(
            "cronchk_http_request_duration",
            "The time to the response, by route pattern",
            Unit::Seconds,
            self.http_duration.clone(),
        );
        registry.register(
            "cronchk_ping_requests",
            "The ping requests, by outcome and by the place of the key",
            self.ping_requests.clone(),
        );
        registry.register(
            "cronchk_ping_events",
            "The accepted pings, by event",
            self.ping_events.clone(),
        );
        registry.register(
            "cronchk_api_key_lookups",
            "The API key checks: from the cache, or from the database (a cache miss)",
            self.key_lookups.clone(),
        );
        registry.register(
            "cronchk_login_attempts",
            "The log-in attempts, by outcome",
            self.login_attempts.clone(),
        );
        registry.register(
            "cronchk_checker_cycles",
            "The checker cycles, by result",
            self.checker_cycles.clone(),
        );
        registry.register_with_unit(
            "cronchk_checker_cycle_duration",
            "The time of a checker cycle",
            Unit::Seconds,
            self.checker_cycle_duration.clone(),
        );
        registry.register_with_unit(
            "cronchk_checker_last_cycle_age",
            "The time since the last completed checker cycle (since the start, before the \
             first cycle)",
            Unit::Seconds,
            self.checker_last_cycle_age.clone(),
        );
        registry.register(
            "cronchk_checker_runs_late",
            "The runs that turned Late",
            self.runs_late.clone(),
        );
        registry.register(
            "cronchk_checker_job_errors",
            "The jobs that a checker cycle did not check because of an error of that job",
            self.checker_job_errors.clone(),
        );
        registry.register(
            "cronchk_alerts_written",
            "The alerts written, by kind; routed=\"false\": no delivery, nobody gets the alert",
            self.alerts_written.clone(),
        );
        registry.register(
            "cronchk_delivery_attempts",
            "The send results, by provider and outcome",
            self.delivery_attempts.clone(),
        );
        registry.register_with_unit(
            "cronchk_delivery_send_duration",
            "The time of a provider send, by provider",
            Unit::Seconds,
            self.send_duration.clone(),
        );
        registry.register(
            "cronchk_deliveries_in_flight",
            "The sends in progress, by provider",
            self.in_flight.clone(),
        );
        registry.register(
            "cronchk_provider_status",
            "The result of the last provider settings check: 1 for the current status",
            self.provider_status.clone(),
        );
        if watchdog {
            registry.register(
                "cronchk_watchdog_turns",
                "The watchdog turns, by result",
                self.watchdog_turns.clone(),
            );
        }
        registry.register(
            "cronchk_db_pool_connections",
            "The connections of the database pool, by state",
            self.pool_connections.clone(),
        );
        registry.register(
            "cronchk_db_pool_max_connections",
            "The most connections of the database pool",
            self.pool_max.clone(),
        );
        registry.register_with_unit(
            "cronchk_alert_delivery_delay",
            "The time from an alert to its sent delivery, by provider",
            Unit::Seconds,
            self.delivery_delay.clone(),
        );
        registry.register(
            "cronchk_argon2_jobs",
            "The Argon2 slots of the log-in, the sign-up and the password change",
            self.argon2_jobs.clone(),
        );
        // The install gauges 22 to 28 of section 4.4. Each instance reports
        // the same values: aggregate them with max, not sum.
        registry.register(
            "cronchk_checker_due_runs",
            "Running runs after their deadline (deadline), and open Late runs with a due repeat alarm (repeat)",
            self.due_runs.clone(),
        );
        registry.register_with_unit(
            "cronchk_checker_lag",
            "The database time minus the oldest due time of the checker; 0 when nothing is due",
            Unit::Seconds,
            self.checker_lag.clone(),
        );
        registry.register(
            "cronchk_runs_open",
            "Open runs, by state",
            self.runs_open.clone(),
        );
        registry.register(
            "cronchk_deliveries_pending",
            "Deliveries with the status pending, by provider",
            self.deliveries_pending.clone(),
        );
        registry.register_with_unit(
            "cronchk_deliveries_oldest_pending_age",
            "The age of the oldest pending delivery, from its creation (retry waits included), by provider",
            Unit::Seconds,
            self.oldest_pending_age.clone(),
        );
        registry.register_with_unit(
            "cronchk_dispatcher_lag",
            "The database time minus the oldest next attempt time of the due deliveries with no lease; 0 when none is due",
            Unit::Seconds,
            self.dispatcher_lag.clone(),
        );
        registry.register(
            "cronchk_db_stats_up",
            "1 when the last install stats read worked, else 0",
            self.db_stats_up.clone(),
        );
        self
    }

    /// Read the install stats again when the last read is older than
    /// `STATS_CACHE`. One read runs at a time: a scrape during a read waits
    /// for it and uses its result. After a failure, gauges 22 to 27 leave
    /// the output and `cronchk_db_stats_up` is 0, so that old values do not
    /// look current.
    pub async fn refresh_install_stats(&self, pool: &sqlx::PgPool) {
        let mut last = self.stats_read.lock().await;
        self.refresh_locked(&mut last, pool).await;
    }

    /// The metrics text of a scrape: the install stats (read again when
    /// they are old), the samples of the instance, then the encoding. The
    /// stats lock covers the encoding too, so that a scrape never sees the
    /// install gauges in the middle of a refresh.
    pub async fn scrape(&self, state: &AppState) -> String {
        let mut last = self.stats_read.lock().await;
        self.refresh_locked(&mut last, &state.stats_pool).await;
        self.sample(state);
        self.encode()
    }

    async fn refresh_locked(&self, last: &mut Option<Instant>, pool: &sqlx::PgPool) {
        if last.is_some_and(|at| at.elapsed() < STATS_CACHE) {
            return;
        }
        // Unknown until the read completes: a scrape that stops during the
        // read (a client that goes away) leaves no old values that look
        // current. The lock covers the encoding, so no other scrape sees
        // this state.
        self.clear_install_stats();
        self.db_stats_up.set(0);
        match crate::stats::read(pool).await {
            Ok(stats) => {
                self.set_install_stats(&stats);
                self.db_stats_up.set(1);
            }
            Err(error) => tracing::warn!(error = %error, "cannot read the install stats"),
        }
        *last = Some(Instant::now());
    }

    fn clear_install_stats(&self) {
        self.due_runs.clear();
        self.checker_lag.clear();
        self.runs_open.clear();
        self.deliveries_pending.clear();
        self.oldest_pending_age.clear();
        self.dispatcher_lag.clear();
    }

    fn set_install_stats(&self, stats: &crate::stats::InstallStats) {
        self.clear_install_stats();
        for (kind, due, lag) in [
            ("deadline", stats.due_deadline, stats.deadline_lag_seconds),
            ("repeat", stats.due_repeat, stats.repeat_lag_seconds),
        ] {
            self.due_runs.get_or_create(&KindLabel { kind }).set(due);
            self.checker_lag.get_or_create(&KindLabel { kind }).set(lag);
        }
        for (state, count) in [("running", stats.open_running), ("late", stats.open_late)] {
            self.runs_open
                .get_or_create(&StateLabel { state })
                .set(count);
        }
        // Each provider of the catalog starts at 0. The deliveries of other
        // provider names count together as `other`.
        for &provider in PROVIDERS {
            let label = ProviderLabel { provider };
            self.deliveries_pending.get_or_create(&label).set(0);
            self.oldest_pending_age.get_or_create(&label).set(0.0);
        }
        for queue in &stats.providers {
            let label = ProviderLabel {
                provider: provider_label(&queue.provider),
            };
            self.deliveries_pending
                .get_or_create(&label)
                .inc_by(queue.pending);
            let age = self.oldest_pending_age.get_or_create(&label);
            if queue.oldest_age_seconds > age.get() {
                age.set(queue.oldest_age_seconds);
            }
        }
        self.dispatcher_lag
            .get_or_create(&NoLabels {})
            .set(stats.dispatcher_lag_seconds);
    }

    /// Count a request of the main listener. `route` is the route pattern
    /// (`None` when no route matched). A POST to a ping route also counts a
    /// ping request, with the outcome that the handler put in the response
    /// extensions.
    fn http_request(
        &self,
        route: Option<&str>,
        method: &'static str,
        response: &Response,
        elapsed: Duration,
    ) {
        let route = route.unwrap_or(NO_ROUTE);
        self.http_requests
            .get_or_create(&HttpLabels {
                route: route.to_owned(),
                method,
                status: response.status().as_u16(),
            })
            .inc();
        self.http_duration
            .get_or_create(&RouteLabel {
                route: route.to_owned(),
            })
            .observe(elapsed.as_secs_f64());
        let auth = match route {
            crate::api::PING_ROUTE => PingAuth::Header,
            crate::api::PING_KEY_ROUTE => PingAuth::Path,
            _ => return,
        };
        if method != Method::POST.as_str() {
            return;
        }
        let outcome = response
            .extensions()
            .get::<PingOutcome>()
            .copied()
            .unwrap_or(PingOutcome::Busy);
        self.ping_requests
            .get_or_create(&PingLabels {
                outcome: outcome.as_str(),
                auth: auth.as_str(),
            })
            .inc();
    }

    /// Count an accepted ping (after its commit).
    pub fn ping_event(&self, event: Event) {
        self.ping_events
            .get_or_create(&EventLabel {
                event: event_label(event),
            })
            .inc();
    }

    /// Count an API key check.
    pub fn key_lookup(&self, source: KeySource) {
        self.key_lookups
            .get_or_create(&SourceLabel {
                source: source.as_str(),
            })
            .inc();
    }

    /// Count a log-in attempt.
    pub fn login_attempt(&self, outcome: LoginOutcome) {
        self.login_attempts
            .get_or_create(&OutcomeLabel {
                outcome: outcome.as_str(),
            })
            .inc();
    }

    /// Count an alert that a committed transaction wrote.
    pub fn alert_written(&self, alert: &WrittenAlert) {
        self.alerts_written(alert.kind, alert.routed(), 1);
    }

    /// Count `count` alerts of one kind that committed transactions wrote.
    /// `routed` is false for alerts with no delivery.
    pub fn alerts_written(&self, kind: AlertKind, routed: bool, count: u64) {
        self.alerts_written
            .get_or_create(&AlertLabels {
                kind: kind.as_str(),
                routed: if routed { "true" } else { "false" },
            })
            .inc_by(count);
    }

    /// Count a checker cycle and its time.
    pub fn checker_cycle(&self, result: CycleResult, elapsed: Duration) {
        self.checker_cycles
            .get_or_create(&ResultLabel {
                result: result.as_str(),
            })
            .inc();
        self.checker_cycle_duration.observe(elapsed.as_secs_f64());
    }

    /// Count the runs that turned Late (after the commit).
    pub fn runs_late(&self, count: u64) {
        self.runs_late.inc_by(count);
    }

    /// Count the jobs that a checker cycle did not check because of an error.
    pub fn checker_job_errors(&self, count: u64) {
        self.checker_job_errors.inc_by(count);
    }

    /// Count a send that starts, for the provider `provider`.
    pub fn send_started(&self, provider: &str) {
        let provider = provider_label(provider);
        self.in_flight
            .get_or_create(&ProviderLabel { provider })
            .inc();
    }

    /// Count a send that is not in flight any more, with its outcome.
    pub fn send_finished(&self, provider: &str, outcome: DeliveryOutcome) {
        let provider = provider_label(provider);
        self.in_flight
            .get_or_create(&ProviderLabel { provider })
            .dec();
        self.delivery_attempts
            .get_or_create(&DeliveryLabels {
                provider,
                outcome: outcome.as_str(),
            })
            .inc();
    }

    /// Record the time of a provider send.
    pub fn send_duration(&self, provider: &str, elapsed: Duration) {
        self.send_duration
            .get_or_create(&ProviderLabel {
                provider: provider_label(provider),
            })
            .observe(elapsed.as_secs_f64());
    }

    /// Record the time from an alert to its sent delivery, in seconds.
    pub fn delivery_delay(&self, provider: &str, seconds: f64) {
        self.delivery_delay
            .get_or_create(&ProviderLabel {
                provider: provider_label(provider),
            })
            .observe(seconds.max(0.0));
    }

    /// Count a watchdog turn.
    pub fn watchdog_turn(&self, turn: &Turn) {
        let result = match turn {
            Turn::Pinged => WatchdogResult::Pinged,
            Turn::Skipped => WatchdogResult::Skipped,
            Turn::Failed(_) => WatchdogResult::Failed,
        };
        self.watchdog_turns
            .get_or_create(&ResultLabel {
                result: result.as_str(),
            })
            .inc();
    }

    /// Read the gauges that come from the state of the instance: the
    /// database pool, the checker age, the Argon2 slots and the provider
    /// status. Memory only: no database query.
    fn sample(&self, state: &AppState) {
        let size = state.pool.size();
        let idle = u32::try_from(state.pool.num_idle())
            .unwrap_or(u32::MAX)
            .min(size);
        self.pool_connections
            .get_or_create(&StateLabel { state: "idle" })
            .set(i64::from(idle));
        self.pool_connections
            .get_or_create(&StateLabel { state: "in_use" })
            .set(i64::from(size - idle));
        self.pool_max
            .set(i64::from(state.pool.options().get_max_connections()));
        let age = state
            .checker_health
            .since_last_cycle()
            .unwrap_or_else(|| self.started.elapsed());
        self.checker_last_cycle_age.set(age.as_secs_f64());
        let (in_use, max) = crate::users::argon2_jobs();
        for (label, value) in [("in_use", in_use), ("max", max)] {
            self.argon2_jobs
                .get_or_create(&StateLabel { state: label })
                .set(i64::try_from(value).unwrap_or(i64::MAX));
        }
        for &provider in PROVIDERS {
            let current = if state.catalog.get(provider).is_none() {
                ProviderState::NotConfigured
            } else {
                match state
                    .provider_status
                    .get(provider)
                    .map(|check| check.result)
                {
                    None => ProviderState::Unchecked,
                    Some(CheckResult::Ok) => ProviderState::Ok,
                    Some(CheckResult::Failed | CheckResult::TimedOut) => ProviderState::Failed,
                }
            };
            for status in ProviderState::ALL {
                self.provider_status
                    .get_or_create(&ProviderStatusLabels {
                        provider,
                        status: status.as_str(),
                    })
                    .set(i64::from(*status == current));
            }
        }
    }

    /// The metrics in the OpenMetrics text format.
    pub fn encode(&self) -> String {
        let mut text = String::new();
        // Writing to a String does not fail.
        let _ = prometheus_client::encoding::text::encode(&mut text, &self.registry);
        text
    }
}

/// The `provider` label of a provider name: the name for a provider of the
/// catalog, else `other`.
pub fn provider_label(provider: &str) -> &'static str {
    PROVIDERS
        .iter()
        .copied()
        .find(|known| *known == provider)
        .unwrap_or(OTHER)
}

/// The `method` label of an HTTP method: the name for a common method, else
/// `other`.
fn method_label(method: &Method) -> &'static str {
    METHODS
        .iter()
        .find(|known| *known == method)
        .map_or(OTHER, Method::as_str)
}

/// The middleware of the main router that counts each request
/// (`cronchk_http_requests_total`, `cronchk_http_request_duration_seconds`
/// and `cronchk_ping_requests_total`). It must be outside the timeout layer,
/// so that a request that times out counts too.
pub async fn track_http(
    State(metrics): State<Arc<Metrics>>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let method = method_label(request.method());
    let response = next.run(request).await;
    metrics.http_request(route.as_deref(), method, &response, started.elapsed());
    response
}

/// The router of the metrics listener: `GET /metrics` only, with the bearer
/// token when `metrics_token` is set, and a time limit of
/// `REQUEST_TIMEOUT`. Other paths get 404. Each request gets a request id,
/// as on the main listener.
pub fn router(state: AppState) -> Router {
    let trusted_proxies = Arc::<[ipnet::IpNet]>::from(state.config.trusted_proxies.as_slice());
    Router::new()
        .route("/metrics", get(metrics_page))
        .method_not_allowed_fallback(|| async {
            (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n")
        })
        .fallback(|| async { (StatusCode::NOT_FOUND, "not found\n") })
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(|_: tower::BoxError| async {
                    (StatusCode::SERVICE_UNAVAILABLE, "busy\n")
                }))
                .timeout(REQUEST_TIMEOUT),
        )
        .layer(axum::middleware::from_fn_with_state(
            trusted_proxies,
            crate::request_id::assign,
        ))
        .with_state(state)
}

async fn metrics_page(
    State(state): State<AppState>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
) -> Response {
    if let Some(token) = state.config.metrics_token.as_deref()
        && !token_matches(&headers, token)
    {
        let client = peer.map(|Extension(ConnectInfo(peer))| peer.ip());
        let key = client.map_or_else(
            || "-".to_owned(),
            |ip| crate::client_ip::limit_key(ip).to_string(),
        );
        if state.security_log_limiter.allow(format!("metrics:{key}")) {
            tracing::warn!(
                target: "security",
                event = "metrics_token_rejected",
                request_id = crate::request_id::current(),
                client = %client.map_or_else(|| "-".to_owned(), |ip| ip.to_string()),
                "a metrics request with no valid token"
            );
        }
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a valid token is required: send Authorization: Bearer <metrics_token>\n",
        )
            .into_response();
    }
    let text = state.metrics.scrape(&state).await;
    ([(header::CONTENT_TYPE, CONTENT_TYPE)], text).into_response()
}

/// True when the request has `Authorization: Bearer <token>`. The check
/// compares the SHA-256 hashes of the two values, so that the time of the
/// check does not show the token.
fn token_matches(headers: &HeaderMap, token: &str) -> bool {
    let Some(given) = crate::api::bearer_key(headers) else {
        return false;
    };
    Sha256::digest(given.as_bytes()) == Sha256::digest(token.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_values_map_to_fixed_labels() {
        assert_eq!(provider_label("telegram"), "telegram");
        assert_eq!(provider_label("email"), "email");
        assert_eq!(provider_label("fake"), "other");
        assert_eq!(provider_label(""), "other");
        assert_eq!(method_label(&Method::GET), "GET");
        assert_eq!(method_label(&Method::OPTIONS), "OPTIONS");
        assert_eq!(method_label(&Method::TRACE), "other");
        assert_eq!(
            method_label(&Method::from_bytes(b"BREW").expect("method")),
            "other"
        );
    }

    #[test]
    fn the_token_check_needs_the_exact_token() {
        let token = "t".repeat(32);
        let mut headers = HeaderMap::new();
        assert!(!token_matches(&headers, &token));
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {token}").parse().expect("header"),
        );
        assert!(token_matches(&headers, &token));
        assert!(!token_matches(&headers, &"t".repeat(33)));
        headers.insert(
            header::AUTHORIZATION,
            format!("Basic {token}").parse().expect("header"),
        );
        assert!(!token_matches(&headers, &token));
    }

    #[test]
    fn known_label_values_start_at_zero() {
        let text = Metrics::new(false).encode();
        assert!(
            text.contains(
                "cronchk_ping_requests_total{outcome=\"lookup_limited\",auth=\"path\"} 0\n"
            )
        );
        assert!(text.contains(
            "cronchk_delivery_attempts_total{provider=\"other\",outcome=\"released\"} 0\n"
        ));
        assert!(text.contains("cronchk_alerts_written_total{kind=\"test\",routed=\"false\"} 0\n"));
        assert!(!text.contains("cronchk_watchdog_turns_total"));
        let text = Metrics::new(true).encode();
        assert!(text.contains("cronchk_watchdog_turns_total{result=\"skipped\"} 0\n"));
        assert!(text.ends_with("# EOF\n"));
    }
}
