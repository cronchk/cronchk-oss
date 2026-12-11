//! The watchdog: the engine pings an outside URL every minute while the
//! checker works. When the pings stop, the outside service sends an alarm:
//! the install is down, or the checker is stuck.
//!
//! The engine pings only when the last checker cycle completed less than 30
//! seconds ago.
//!
//! The URL is one of two kinds ([`Target`]):
//!
//! - A heartbeat service: the engine sends `GET`, and the service sends an
//!   alarm when the pings stop.
//! - The ping API of another cronchk install (`…/api/v1/ping/ck_…`): each turn
//!   sends a start of a new run with an expected duration of `RUN_DURATION`,
//!   then a success of the run of the turn before. A success closes its own
//!   run and each earlier open run of the job, so the job always has an open
//!   run with a deadline, also when a request fails or the engine stops
//!   between two requests. Then the turn checks that the new run is still
//!   open (see `cronchk_turn`). When the pings stop, the last run passes its
//!   deadline, and the other install sends a Late alarm. The next success
//!   closes the Late run and sends Recovered. After a start of the engine,
//!   the first turn sends a start only; the second turn closes the runs from
//!   before the start.

use std::sync::Arc;
use std::time::Duration;

use cronchk_providers::reqwest::{self, Client, Response};
use serde_json::json;
use tokio::sync::watch;
use tracing::Instrument;

use crate::checker::CheckerHealth;
use crate::metrics::Metrics;

/// The time between two pings.
pub const INTERVAL: Duration = Duration::from_secs(60);

/// The engine pings only when the last checker cycle is younger than this.
pub const MAX_CHECKER_AGE: Duration = Duration::from_secs(30);

/// The expected duration of a watchdog run on another cronchk install. The
/// run of a turn closes at the next turn. After a restart, the runs from
/// before it close at the second turn, about two minutes after the start. So
/// a restart of less than about two minutes sends no alarm (up to three
/// minutes when the stop comes just after a turn).
pub const RUN_DURATION: &str = "5m";

/// The wait between two requests of one turn on another cronchk install.
/// The rate limit of a key and of an organization allows a burst of
/// `rate_limit_per_second` pings only, and that can be 1.
pub const REQUEST_GAP: Duration = Duration::from_secs(1);

/// The path of the ping API with the key in the path, before the key.
const PING_PATH: &str = "/api/v1/ping/";

/// What the watchdog pings.
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    /// A heartbeat service: `GET` the URL.
    Heartbeat { url: String },
    /// The ping API of another cronchk install: `POST` the starts and the
    /// successes of the job `job`.
    Cronchk { url: String, job: String },
}

/// Only the kind: the URL can hold a key, and the job name is ping content.
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Heartbeat { .. } => f.write_str("Heartbeat"),
            Target::Cronchk { .. } => f.write_str("Cronchk"),
        }
    }
}

impl Target {
    /// The target of `watchdog_url`. A URL whose path ends with
    /// `/api/v1/ping/` and an API key is the ping API of another cronchk
    /// install; its job name comes from `public_url`, so that one install
    /// can watch many. Each other URL is a heartbeat service.
    pub fn new(watchdog_url: &str, public_url: &str) -> Target {
        let is_cronchk = url::Url::parse(watchdog_url).is_ok_and(|url| {
            url.path()
                .rsplit_once(PING_PATH)
                .is_some_and(|(_, key)| crate::keys::is_key_format(key))
        });
        if is_cronchk {
            Target::Cronchk {
                url: watchdog_url.to_owned(),
                job: job_name(public_url),
            }
        } else {
            Target::Heartbeat {
                url: watchdog_url.to_owned(),
            }
        }
    }

    /// The kind of the target, for the log.
    pub fn kind(&self) -> &'static str {
        match self {
            Target::Heartbeat { .. } => "heartbeat",
            Target::Cronchk { .. } => "cronchk",
        }
    }

    /// A problem of the URL that stops the watchdog from working as the
    /// operator wants, for a warning at the start. The text has no URL.
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Target::Cronchk { url, .. } if crate::server::is_clear_text_on_the_network(url) => {
                Some(
                    "the watchdog URL of another cronchk install uses http: the API key goes \
                     over the network in clear text, and a redirect to https would change each \
                     POST to a GET, which the ping API refuses. Use the https URL, unless the \
                     network between the two installs is private",
                )
            }
            // The ping URL with the key in a header, or with a key that is not
            // valid (such as a slash at the end): not a URL of another
            // heartbeat service that only has `/api/v1/ping/` in its path.
            Target::Heartbeat { url }
                if url::Url::parse(url).is_ok_and(|url| {
                    let path = url.path().trim_end_matches('/');
                    path.ends_with(PING_PATH.trim_end_matches('/'))
                        || path
                            .rsplit_once(PING_PATH)
                            .is_some_and(|(_, rest)| rest.starts_with(crate::keys::KEY_PREFIX))
                }) =>
            {
                Some(
                    "the watchdog URL looks like the ping API of a cronchk install, but its \
                     path does not end with an API key: the watchdog sends GET, which the ping \
                     API refuses. Use the ping URL with the key at the end of the path",
                )
            }
            _ => None,
        }
    }
}

/// The name of the watchdog job on another cronchk install: `cronchk` and the
/// host, port and path of `public_url`, at most `ping::MAX_NAME_CHARS`
/// characters.
pub fn job_name(public_url: &str) -> String {
    let place = match url::Url::parse(public_url) {
        Ok(url) => {
            let host = url.host_str().unwrap_or_default();
            let path = url.path().trim_end_matches('/');
            match url.port() {
                Some(port) => format!("{host}:{port}{path}"),
                None => format!("{host}{path}"),
            }
        }
        Err(_) => public_url.to_owned(),
    };
    format!("cronchk {place}")
        .chars()
        .filter(|c| !c.is_control())
        .take(crate::ping::MAX_NAME_CHARS)
        .collect()
}

/// The result of one watchdog turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Turn {
    /// The engine pinged the URL and got a success status.
    Pinged,
    /// The checker is not current, so the engine did not ping.
    Skipped,
    /// The ping failed. The text has no URL, because the URL can hold a key.
    Failed(String),
}

/// The watchdog of one engine instance.
pub struct Watchdog {
    client: Client,
    target: Target,
    /// The `run_id` of the last start that another cronchk install accepted.
    /// The next turn sends its success after its own start. `None` after the
    /// start of the engine.
    last_run: Option<String>,
    /// The wait between two requests of one turn (`REQUEST_GAP`).
    gap: Duration,
}

impl Watchdog {
    pub fn new(client: Client, target: Target) -> Watchdog {
        Watchdog {
            client,
            target,
            last_run: None,
            gap: REQUEST_GAP,
        }
    }

    /// A different wait between the requests of a turn, for tests.
    pub fn with_request_gap(mut self, gap: Duration) -> Watchdog {
        self.gap = gap;
        self
    }

    /// One turn in the `watchdog_turn` span: ping the target when the
    /// checker is current, and log the result. The log has no URL, because
    /// the URL can hold a key.
    pub async fn turn(&mut self, health: &CheckerHealth) -> Turn {
        let span = tracing::info_span!("watchdog_turn", kind = self.target.kind());
        async {
            let result = self.ping(health).await;
            match &result {
                Turn::Pinged => tracing::debug!("watchdog ping sent"),
                Turn::Skipped => {
                    tracing::warn!("the checker is not current: the watchdog did not ping");
                }
                Turn::Failed(error) => tracing::warn!(error = %error, "the watchdog ping failed"),
            }
            result
        }
        .instrument(span)
        .await
    }

    /// Ping the target when the checker is current.
    async fn ping(&mut self, health: &CheckerHealth) -> Turn {
        match health.since_last_cycle() {
            Some(age) if age < MAX_CHECKER_AGE => {}
            _ => return Turn::Skipped,
        }
        let result = match &self.target {
            Target::Heartbeat { url } => check(self.client.get(url).send().await, "")
                .map(drop)
                .map_err(|failure| failure.text),
            Target::Cronchk { url, job } => {
                let other = OtherInstall {
                    client: &self.client,
                    url,
                    job,
                    gap: self.gap,
                };
                other.turn(&mut self.last_run).await
            }
        };
        match result {
            Ok(()) => Turn::Pinged,
            Err(error) => Turn::Failed(error),
        }
    }
}

/// The ping API of another cronchk install, for one turn.
struct OtherInstall<'a> {
    client: &'a Client,
    url: &'a str,
    job: &'a str,
    gap: Duration,
}

impl OtherInstall<'_> {
    /// One turn: the start of a new run, the success of the run of the turn
    /// before, and a check that the new run is open: at most four requests.
    /// A wait of `gap` comes before each request after the first.
    async fn turn(&self, last_run: &mut Option<String>) -> Result<(), String> {
        // The start first: until the other install has the new run, the run
        // of the turn before keeps its deadline.
        let run_id = new_run_id();
        match self.start(&run_id).await {
            Ok(_) => {}
            // A limit of the organization (429 with `Retry-After: 60`): the
            // job has the most open runs (`max_open_runs_per_job`), for
            // example after many failed successes. Close its runs, then start
            // again; until this start, the job has no open run. The job limit
            // of the organization gives the same answer, and then each
            // request here gets it too.
            Err(failure) if failure.limit => {
                tokio::time::sleep(self.gap).await;
                self.success(last_run.clone()).await?;
                *last_run = None;
                tokio::time::sleep(self.gap).await;
                self.start(&run_id).await.map_err(|failure| failure.text)?;
                *last_run = Some(run_id);
                return Ok(());
            }
            Err(failure) => return Err(failure.text),
        }
        let Some(previous) = last_run.replace(run_id.clone()) else {
            // After a start of the engine: the next turn closes the runs from
            // before it.
            return Ok(());
        };
        tokio::time::sleep(self.gap).await;
        self.success(Some(previous)).await?;
        // A success of a run that the other install does not know (a deleted
        // job, a restored database) makes a new run that is later than each
        // other run, so it also closes the new run. Then start another one.
        tokio::time::sleep(self.gap).await;
        if !self.is_open(&run_id).await {
            let fresh = new_run_id();
            tokio::time::sleep(self.gap).await;
            self.start(&fresh).await.map_err(|failure| failure.text)?;
            *last_run = Some(fresh);
        }
        Ok(())
    }

    /// True when the other install says that the run `run_id` is open. A
    /// start with a known `run_id` changes nothing and gives the state of the
    /// run. A failed request, or an answer that is not clear, gives false:
    /// then the turn starts a fresh run, and an extra open run is safe (the
    /// next success closes it).
    async fn is_open(&self, run_id: &str) -> bool {
        let Ok(answer) = self.start(run_id).await else {
            return false;
        };
        answer
            .json::<serde_json::Value>()
            .await
            .is_ok_and(|state| state["status"] == "running")
    }

    /// Send the start of the run `run_id`.
    async fn start(&self, run_id: &str) -> Result<Response, Failure> {
        let start = json!({
            "job": self.job,
            "event": "start",
            "run_id": run_id,
            "expected_duration": RUN_DURATION,
        });
        check(
            self.client.post(self.url).json(&start).send().await,
            "the start ping: ",
        )
    }

    /// Send a success of the run `run_id`. A success closes its own run and
    /// each earlier open run; with no `run_id`, it closes each open run.
    async fn success(&self, run_id: Option<String>) -> Result<(), String> {
        let success = match run_id {
            Some(run_id) => json!({"job": self.job, "event": "success", "run_id": run_id}),
            None => json!({"job": self.job, "event": "success"}),
        };
        check(
            self.client.post(self.url).json(&success).send().await,
            "the success ping: ",
        )
        .map(drop)
        .map_err(|failure| failure.text)
    }
}

/// A new run name of the watchdog job.
fn new_run_id() -> String {
    format!("watchdog-{}", crate::keys::random_base32(12))
}

/// A request that failed or got an error status.
struct Failure {
    /// The error text. It has no URL.
    text: String,
    /// A 429 for a limit of the organization (`Retry-After: 60`), such as the
    /// open-run limit of a job. A rate limit has `Retry-After: 1`.
    limit: bool,
}

/// The response for a success status, or the failure with `prefix` in its
/// text.
fn check(result: Result<Response, reqwest::Error>, prefix: &str) -> Result<Response, Failure> {
    match result {
        Ok(response) if response.status().is_success() => Ok(response),
        Ok(response) => Err(Failure {
            text: format!("{prefix}HTTP {}", response.status().as_u16()),
            limit: response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                && response
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .is_some_and(|value| value == "60"),
        }),
        Err(error) => Err(Failure {
            text: format!("{prefix}{}", error.without_url()),
            limit: false,
        }),
    }
}

/// Ping every `INTERVAL` until `stop` turns true. The first ping comes one
/// interval after the start, when the checker has completed its first
/// cycles. The stop also ends a turn in progress: a cronchk turn can make
/// up to four requests, and it is safe to stop between them.
pub async fn run(
    client: Client,
    target: Target,
    health: Arc<CheckerHealth>,
    metrics: Arc<Metrics>,
    mut stop: watch::Receiver<bool>,
) {
    if let Some(problem) = target.problem() {
        tracing::warn!("{problem}");
    }
    tracing::info!(kind = target.kind(), "watchdog started");
    let mut watchdog = Watchdog::new(client, target);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + INTERVAL, INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break,
            _ = ticker.tick() => {}
        }
        let result = tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => break,
            result = watchdog.turn(&health) => result,
        };
        metrics.watchdog_turn(&result);
    }
    tracing::info!("watchdog stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ck_abcdefghijklmnopqrstuvwxyz234567abcdefgh";

    #[test]
    fn a_cronchk_ping_url_is_a_cronchk_target() {
        let public = "https://cronchk.example.com";
        for url in [
            format!("https://watch.example.net/api/v1/ping/{KEY}"),
            format!("https://example.net/cronchk/api/v1/ping/{KEY}"),
        ] {
            assert_eq!(
                Target::new(&url, public),
                Target::Cronchk {
                    url: url.clone(),
                    job: "cronchk cronchk.example.com".into()
                }
            );
        }
    }

    #[test]
    fn other_urls_are_heartbeats() {
        for url in [
            "https://hc.example.com/ping/abc".to_string(),
            // Not a key: a heartbeat service with its own token.
            "https://watch.example.net/api/v1/ping/ck_secret".to_string(),
            // The key in a header: the watchdog cannot send it.
            "https://watch.example.net/api/v1/ping".to_string(),
            format!("https://watch.example.net/api/v1/ping/{KEY}/more"),
        ] {
            assert_eq!(
                Target::new(&url, "https://cronchk.example.com").kind(),
                "heartbeat",
                "{url}"
            );
        }
    }

    #[test]
    fn a_url_that_cannot_work_gets_a_warning() {
        let public = "https://cronchk.example.com";
        let warns = |url: &str| Target::new(url, public).problem().is_some();
        assert!(warns(&format!(
            "http://watch.example.net/api/v1/ping/{KEY}"
        )));
        assert!(warns(&format!(
            "https://watch.example.net/api/v1/ping/{KEY}/"
        )));
        assert!(warns("https://watch.example.net/api/v1/ping"));
        assert!(warns("https://watch.example.net/api/v1/ping/ck_short"));
        assert!(!warns("https://hc.example.com/api/v1/pings/abc"));
        assert!(!warns("https://hc.example.com/api/v1/ping-check"));
        // Another heartbeat service with `/api/v1/ping/` in its path.
        assert!(!warns(
            "https://monitor.example.org/api/v1/ping/0b9d6c1e-0000-4000-8000-000000000000"
        ));
        assert!(!warns(&format!(
            "https://watch.example.net/api/v1/ping/{KEY}"
        )));
        assert!(!warns("https://hc.example.com/ping/abc"));
        assert!(!warns("http://hc.example.com/ping/abc"));
        // http on the same host: no clear text on the network.
        assert!(!warns(&format!("http://127.0.0.1:8080/api/v1/ping/{KEY}")));
    }

    #[test]
    fn the_job_name_has_the_host_port_and_path_of_the_public_url() {
        assert_eq!(
            job_name("https://cronchk.example.com/"),
            "cronchk cronchk.example.com"
        );
        assert_eq!(
            job_name("http://10.0.0.5:8080/monitor/"),
            "cronchk 10.0.0.5:8080/monitor"
        );
        let long = format!("https://{}.example.com", "a".repeat(120));
        assert_eq!(job_name(&long).chars().count(), crate::ping::MAX_NAME_CHARS);
    }

    #[test]
    fn debug_shows_only_the_kind() {
        let url = format!("https://watch.example.net/api/v1/ping/{KEY}");
        let cronchk = Target::new(&url, "https://cronchk.example.com");
        assert_eq!(format!("{cronchk:?}"), "Cronchk");
        let heartbeat = Target::new("https://hc.example.com/x", "");
        assert_eq!(format!("{heartbeat:?}"), "Heartbeat");
    }
}
