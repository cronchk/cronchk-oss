//! The load test tool of cronchk (T23).
//!
//! It sends pings to an install and reads the `/metrics` of the engine.
//! `scripts/load-test.sh` starts a clean install for each job count and runs
//! this tool in a container on the Compose network. docs/capacity.md has the
//! method and the results.
//!
//! The tests, in this order:
//! 1. Jobs: a start and a success for each job. The first ping makes the job.
//! 2. Throughput: each client sends a start, then its success, again and
//!    again (closed loop), for each number of clients.
//! 3. Steady load: a fixed ping rate (open loop) while some runs turn Late.
//! 4. Late batch: a fixed ping rate while 100 runs turn Late together.
//! 5. Stats read: the time of a scrape that reads the install stats, and of
//!    a scrape from the cache.
//!
//! The results go to stdout as Markdown. The progress goes to stderr.

mod measure;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::Parser;
use reqwest::header::AUTHORIZATION;
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, interval_at, sleep, sleep_until};

use measure::{Buckets, Outcome, Sample, Summary};

/// The labels of the ping histogram.
const PING_ROUTE: &[&str] = &["route=\"/api/v1/ping\""];
const HTTP_DURATION: &str = "cronchk_http_request_duration_seconds";
const CHECKER_CYCLE: &str = "cronchk_checker_cycle_duration_seconds";
const CHECKER_LAG: &str = "cronchk_checker_lag_seconds";
const RUNS_LATE: &str = "cronchk_checker_runs_late_total";
const STATS_UP: &str = "cronchk_db_stats_up";

/// The expected duration of a normal run, in seconds: it never turns Late
/// during the test.
const LONG_RUN: u64 = 3600;
/// The expected duration of a run that turns Late in the steady test.
const STEADY_LATE_RUN: u64 = 10;
/// The expected duration of the runs of the Late batch: the shortest one.
const BATCH_LATE_RUN: u64 = 5;
/// The runs that turn Late together in the Late batch test: the batch size
/// of the checker (`checker::BATCH_SIZE`).
const BATCH_RUNS: usize = 100;
/// The time from the start of the Late batch test to the batch starts.
const BATCH_SEND_AT: Duration = Duration::from_secs(5);
/// The most pairs (a start and its success) in flight in an open-loop test.
/// A pair that finds no free place is not sent, and the report counts it.
/// The engine accepts 512 connections.
const MAX_IN_FLIGHT: usize = 256;
/// The clients of the job test and of the closes of the Late runs.
const SETUP_CLIENTS: usize = 32;
/// The cache time of the install stats of a scrape (15 s, `metrics.rs`),
/// and a margin.
const STATS_CACHE: Duration = Duration::from_secs(16);
/// The time from one checker lag sample to the next one: each sample is a
/// new install stats read.
const LAG_SAMPLE_EVERY: Duration = STATS_CACHE;
/// The time limit of one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Measure the pings and the checker of a cronchk install.
#[derive(Debug, Parser)]
#[command(version)]
struct Args {
    /// The base URL of the engine.
    #[arg(long, default_value = "http://engine:8080")]
    url: String,
    /// The URL of the metrics of the engine.
    #[arg(long, default_value = "http://engine:9464/metrics")]
    metrics_url: String,
    /// The API key of the test organization.
    #[arg(long, env = "CRONCHK_LOADTEST_KEY", hide_env_values = true)]
    key: String,
    /// The number of jobs (200 or more).
    #[arg(long)]
    jobs: usize,
    /// The numbers of clients of the throughput test.
    #[arg(long, value_delimiter = ',', default_value = "8,32,128")]
    clients: Vec<usize>,
    /// The time of each throughput level, in seconds.
    #[arg(long, default_value_t = 15)]
    level_seconds: u64,
    /// The ping rate of the steady test and of the Late batch test, in pings
    /// each second.
    #[arg(long, default_value_t = 500)]
    rate: u32,
    /// The time of the steady test, in seconds.
    #[arg(long, default_value_t = 60)]
    steady_seconds: u64,
    /// The `check_interval_seconds` of the install, in seconds.
    #[arg(long, default_value_t = 5)]
    check_interval: u64,
}

/// The jobs of the test: `load-000000` and up. The steady load and the
/// throughput test use the normal jobs. The Late runs use the jobs of the
/// Late pool, so that no success of the load closes them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    jobs: usize,
    /// The jobs from 0 to `normal - 1` are normal jobs; the others are the
    /// Late pool.
    normal: usize,
}

impl Layout {
    fn new(jobs: usize) -> anyhow::Result<Layout> {
        // 1 % of the jobs, and at least one Late batch.
        let late = (jobs / 100).max(BATCH_RUNS);
        if jobs < 2 * BATCH_RUNS {
            bail!("--jobs must be {} or more", 2 * BATCH_RUNS);
        }
        Ok(Layout {
            jobs,
            normal: jobs - late,
        })
    }

    fn late_jobs(&self) -> std::ops::Range<usize> {
        self.normal..self.jobs
    }
}

/// The HTTP client of the test.
struct Client {
    http: reqwest::Client,
    ping_url: String,
    metrics_url: String,
    auth: String,
    /// The number of the next run name: each run name is new.
    next_run: AtomicU64,
}

impl Client {
    fn new(args: &Args) -> anyhow::Result<Client> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .tcp_nodelay(true)
            .pool_max_idle_per_host(MAX_IN_FLIGHT * 2)
            .build()
            .context("cannot make the HTTP client")?;
        Ok(Client {
            http,
            ping_url: format!("{}/api/v1/ping", args.url.trim_end_matches('/')),
            metrics_url: args.metrics_url.clone(),
            auth: format!("Bearer {}", args.key),
            next_run: AtomicU64::new(0),
        })
    }

    /// A new run name.
    fn run_name(&self) -> String {
        format!("r{}", self.next_run.fetch_add(1, Ordering::Relaxed))
    }

    /// Send one ping and record it.
    async fn ping(&self, recorder: &Recorder, body: String) -> Outcome {
        let sent = Instant::now();
        let outcome = match self
            .http
            .post(&self.ping_url)
            .header(AUTHORIZATION, &self.auth)
            .body(body)
            .send()
            .await
        {
            // Read the body, so that the connection can take the next request.
            Ok(response) => match (response.status().as_u16(), response.bytes().await) {
                (_, Err(_)) => Outcome::Failed,
                (202, Ok(_)) => Outcome::Accepted,
                (429, Ok(_)) => Outcome::Limited,
                (_, Ok(_)) => Outcome::Other,
            },
            Err(_) => Outcome::Failed,
        };
        recorder.record(sent, sent.elapsed(), outcome);
        outcome
    }

    /// A start, then its success when the start is accepted.
    async fn pair(&self, recorder: &Recorder, job: usize, run: &str, expected: u64) {
        if self.ping(recorder, start_body(job, run, expected)).await == Outcome::Accepted {
            self.ping(recorder, success_body(job, run)).await;
        }
    }

    /// The text of `/metrics`.
    async fn metrics(&self) -> anyhow::Result<String> {
        let response = self
            .http
            .get(&self.metrics_url)
            .send()
            .await
            .context("cannot read /metrics")?
            .error_for_status()
            .context("/metrics answered an error")?;
        response.text().await.context("cannot read /metrics")
    }

    /// The time of a `/metrics` request, and its text.
    async fn timed_metrics(&self) -> anyhow::Result<(Duration, String)> {
        let sent = Instant::now();
        let text = self.metrics().await?;
        Ok((sent.elapsed(), text))
    }
}

fn job_name(job: usize) -> String {
    format!("load-{job:06}")
}

fn start_body(job: usize, run: &str, expected: u64) -> String {
    format!(
        r#"{{"job":"{}","run_id":"{run}","expected_duration":{expected}}}"#,
        job_name(job)
    )
}

fn success_body(job: usize, run: &str) -> String {
    format!(
        r#"{{"job":"{}","event":"success","run_id":"{run}"}}"#,
        job_name(job)
    )
}

/// The samples of one test.
struct Recorder {
    start: Instant,
    samples: Mutex<Vec<Sample>>,
}

impl Recorder {
    fn new() -> Arc<Recorder> {
        Arc::new(Recorder {
            start: Instant::now(),
            samples: Mutex::new(Vec::new()),
        })
    }

    fn record(&self, sent: Instant, latency: Duration, outcome: Outcome) {
        let sample = Sample {
            at: sent.saturating_duration_since(self.start),
            latency,
            outcome,
        };
        self.samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sample);
    }

    fn take(&self) -> Vec<Sample> {
        std::mem::take(
            &mut self
                .samples
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

/// Run `clients` tasks at the same time. Each task calls `work` with the
/// next index from 0, until `work` gives false.
async fn closed_loop<F, Fut>(clients: usize, work: F)
where
    F: Fn(usize) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = bool> + Send + 'static,
{
    let work = Arc::new(work);
    let next = Arc::new(AtomicUsize::new(0));
    let mut tasks = JoinSet::new();
    for _ in 0..clients {
        let work = work.clone();
        let next = next.clone();
        tasks.spawn(async move { while work(next.fetch_add(1, Ordering::Relaxed)).await {} });
    }
    while tasks.join_next().await.is_some() {}
}

/// Start `unit(n)` at `rate` units each second for `duration` (open loop):
/// the start times do not wait for the answers. Give the units that were
/// not started, because `MAX_IN_FLIGHT` units were in flight.
async fn open_loop<F, Fut>(rate: f64, duration: Duration, unit: F) -> u64
where
    F: Fn(u64) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let places = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    // The tokio clock, so that a test can pause it.
    let start = tokio::time::Instant::now();
    let mut ticker = interval(Duration::from_millis(10));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let (mut started, mut not_started) = (0_u64, 0_u64);
    loop {
        ticker.tick().await;
        let elapsed = start.elapsed();
        if elapsed >= duration {
            break;
        }
        let due = (elapsed.as_secs_f64() * rate) as u64;
        while started < due {
            match places.clone().try_acquire_owned() {
                Ok(place) => {
                    let task = unit(started);
                    tokio::spawn(async move {
                        task.await;
                        drop(place);
                    });
                }
                Err(_) => not_started += 1,
            }
            started += 1;
        }
    }
    // Wait for the units in flight.
    let _all = places.acquire_many(MAX_IN_FLIGHT as u32).await;
    not_started
}

/// The two values of `cronchk_checker_lag_seconds` in one install stats
/// read, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lag {
    /// The Running runs after their deadline.
    deadline: f64,
    /// The Late runs with a due repeat alarm.
    repeat: f64,
}

impl Lag {
    /// The lag in a `/metrics` text; `None` when the stats read failed (the
    /// engine then clears the gauges).
    fn of(text: &str) -> Option<Lag> {
        Some(Lag {
            deadline: measure::value(text, CHECKER_LAG, &["kind=\"deadline\""])?,
            repeat: measure::value(text, CHECKER_LAG, &["kind=\"repeat\""])?,
        })
    }
}

/// Read the checker lag every `LAG_SAMPLE_EVERY` until `stop`.
async fn sample_lag(client: Arc<Client>, mut stop: oneshot::Receiver<()>) -> Vec<Lag> {
    let mut lags = Vec::new();
    // The scrape before the test has just read the stats: the first new
    // read comes one cache time later.
    let first = tokio::time::Instant::now() + LAG_SAMPLE_EVERY;
    let mut ticker = interval_at(first, LAG_SAMPLE_EVERY);
    loop {
        tokio::select! {
            _ = &mut stop => break,
            _ = ticker.tick() => {
                match client.metrics().await {
                    Ok(text) => lags.extend(Lag::of(&text)),
                    Err(error) => eprintln!("checker lag sample: {error:#}"),
                }
            }
        }
    }
    lags
}

/// The changes of the engine counters between two scrapes.
struct ServerDelta {
    ping: Buckets,
    cycles: Buckets,
    runs_late: f64,
}

impl ServerDelta {
    fn between(before: &str, after: &str) -> ServerDelta {
        fn delta(before: &str, after: &str, name: &str, labels: &[&str]) -> Buckets {
            measure::delta(
                &measure::buckets(before, name, labels),
                &measure::buckets(after, name, labels),
            )
        }
        fn runs_late(text: &str) -> f64 {
            measure::value(text, RUNS_LATE, &[]).unwrap_or(0.0)
        }
        ServerDelta {
            ping: delta(before, after, HTTP_DURATION, PING_ROUTE),
            cycles: delta(before, after, CHECKER_CYCLE, &[]),
            runs_late: runs_late(after) - runs_late(before),
        }
    }

    /// The p99 and the longest ping time in the engine: the bounds of their
    /// histogram buckets, in milliseconds. A wait before the engine reads
    /// the request (a new connection, the network) is not in these times.
    fn ping_times(&self) -> String {
        fn bucket(q: f64, buckets: &measure::Buckets) -> String {
            match measure::bound(q, buckets) {
                Some(bound) if bound.is_infinite() => "> 30000".into(),
                Some(bound) => format!("≤ {}", ms(bound * 1000.0)),
                None => "-".into(),
            }
        }
        format!("{} / {}", bucket(0.99, &self.ping), bucket(1.0, &self.ping))
    }

    /// The bounds of the p99 and of the longest checker cycle.
    fn cycles(&self) -> String {
        match (
            measure::bound(0.99, &self.cycles),
            measure::bound(1.0, &self.cycles),
        ) {
            (Some(p99), Some(max)) => format!("≤ {} / ≤ {}", seconds(p99), seconds(max)),
            _ => "no cycle".into(),
        }
    }
}

fn ms(value: f64) -> String {
    format!("{value:.1}")
}

fn seconds(value: f64) -> String {
    if value.is_infinite() {
        "+Inf".into()
    } else {
        format!("{value:.3} s")
    }
}

fn rate(count: usize, elapsed: Duration) -> f64 {
    count as f64 / elapsed.as_secs_f64().max(f64::EPSILON)
}

/// The errors of a summary, as text.
fn errors(summary: &Summary) -> String {
    if summary.errors() == 0 {
        "0".into()
    } else {
        format!(
            "{} (429: {}, other status: {}, no answer: {})",
            summary.errors(),
            summary.limited,
            summary.other,
            summary.failed
        )
    }
}

/// Test 1: a start and a success for each job.
async fn make_jobs(client: &Arc<Client>, layout: Layout) {
    eprintln!("make {} jobs", layout.jobs);
    let recorder = Recorder::new();
    let started = Instant::now();
    let jobs = layout.jobs;
    // One ping first puts the key in the key cache of the engine. Else each
    // client looks up the key at the same time, and the lookup limit of a
    // client address (20 each second) refuses some of them with 429.
    client.pair(&recorder, 0, "first", LONG_RUN).await;
    let (work_client, work_recorder) = (client.clone(), recorder.clone());
    closed_loop(SETUP_CLIENTS, move |n| {
        let (client, recorder) = (work_client.clone(), work_recorder.clone());
        let job = n + 1;
        async move {
            if job >= jobs {
                return false;
            }
            client.pair(&recorder, job, "first", LONG_RUN).await;
            true
        }
    })
    .await;
    let elapsed = started.elapsed();
    let summary = Summary::of(&recorder.take());
    println!("### Jobs\n");
    println!(
        "{} clients made {} jobs (a start and a success each) in {:.1} s: {:.0} pings each \
         second, p99 {} ms. Errors: {}.\n",
        SETUP_CLIENTS,
        jobs,
        elapsed.as_secs_f64(),
        rate(summary.accepted, elapsed),
        ms(summary.p99_ms),
        errors(&summary),
    );
}

/// Test 2: the closed-loop throughput for each number of clients.
async fn throughput(client: &Arc<Client>, layout: Layout, args: &Args) -> anyhow::Result<()> {
    println!("### Throughput (closed loop)\n");
    println!(
        "Each client sends a start, then its success, again and again, for {} s.\n",
        args.level_seconds
    );
    println!(
        "| Clients | Pings/s | p50 (ms) | p99 (ms) | max (ms) | Engine p99 / max (ms, bucket) | Errors |"
    );
    println!("|---|---|---|---|---|---|---|");
    for &clients in &args.clients {
        eprintln!("throughput with {clients} clients");
        let before = client.metrics().await?;
        let recorder = Recorder::new();
        let started = Instant::now();
        let until = started + Duration::from_secs(args.level_seconds);
        let (work_client, work_recorder) = (client.clone(), recorder.clone());
        let normal = layout.normal;
        closed_loop(clients, move |n| {
            let (client, recorder) = (work_client.clone(), work_recorder.clone());
            async move {
                if Instant::now() >= until {
                    return false;
                }
                let run = client.run_name();
                client.pair(&recorder, n % normal, &run, LONG_RUN).await;
                true
            }
        })
        .await;
        let elapsed = started.elapsed();
        let after = client.metrics().await?;
        let summary = Summary::of(&recorder.take());
        let server = ServerDelta::between(&before, &after);
        println!(
            "| {clients} | {:.0} | {} | {} | {} | {} | {} |",
            rate(summary.accepted, elapsed),
            ms(summary.p50_ms),
            ms(summary.p99_ms),
            ms(summary.max_ms),
            server.ping_times(),
            errors(&summary),
        );
    }
    println!();
    Ok(())
}

/// Send a success for each run, with `SETUP_CLIENTS` clients. Give the
/// summary of the successes.
async fn close_runs(client: &Arc<Client>, runs: Vec<(usize, String)>) -> Summary {
    let recorder = Recorder::new();
    let runs = Arc::new(runs);
    let (work_client, work_recorder) = (client.clone(), recorder.clone());
    closed_loop(SETUP_CLIENTS, move |n| {
        let (client, recorder, runs) = (work_client.clone(), work_recorder.clone(), runs.clone());
        async move {
            let Some((job, run)) = runs.get(n) else {
                return false;
            };
            client.ping(&recorder, success_body(*job, run)).await;
            true
        }
    })
    .await;
    Summary::of(&recorder.take())
}

/// The open-loop pairs of the normal jobs at `rate` pings each second.
async fn steady_pairs(
    client: &Arc<Client>,
    recorder: &Arc<Recorder>,
    layout: Layout,
    rate: f64,
    duration: Duration,
) -> u64 {
    let (client, recorder) = (client.clone(), recorder.clone());
    open_loop(rate / 2.0, duration, move |n| {
        let (client, recorder) = (client.clone(), recorder.clone());
        let job = (n as usize) % layout.normal;
        async move {
            let run = client.run_name();
            client.pair(&recorder, job, &run, LONG_RUN).await;
        }
    })
    .await
}

/// Test 3: a steady ping rate while the runs of the Late pool turn Late, one
/// after the other.
async fn steady(client: &Arc<Client>, layout: Layout, args: &Args) -> anyhow::Result<()> {
    let duration = Duration::from_secs(args.steady_seconds);
    let late_jobs: Vec<usize> = layout.late_jobs().collect();
    eprintln!(
        "steady load: {} pings/s for {} s, {} Late runs",
        args.rate,
        args.steady_seconds,
        late_jobs.len()
    );
    let before = client.metrics().await?;
    let (stop_sampler, stop) = oneshot::channel();
    let sampler = tokio::spawn(sample_lag(client.clone(), stop));
    let recorder = Recorder::new();
    // The Late starts have their own recorder: the rate and the latency of
    // the report are of the steady pairs only.
    let late_recorder = Recorder::new();
    let started = Instant::now();
    // The Late starts, evenly in the first two thirds of the test.
    let spacing = duration.mul_f64(2.0 / 3.0) / late_jobs.len() as u32;
    let late_starts = {
        let (client, recorder, jobs) = (client.clone(), late_recorder.clone(), late_jobs.clone());
        tokio::spawn(async move {
            let start = tokio::time::Instant::from_std(started);
            let mut sends = JoinSet::new();
            for (k, job) in jobs.into_iter().enumerate() {
                sleep_until(start + spacing * k as u32).await;
                let (client, recorder) = (client.clone(), recorder.clone());
                sends.spawn(async move {
                    let run = format!("late-{job}");
                    let body = start_body(job, &run, STEADY_LATE_RUN);
                    (client.ping(&recorder, body).await == Outcome::Accepted).then_some(job)
                });
            }
            accepted_jobs(sends).await
        })
    };
    let not_started = steady_pairs(client, &recorder, layout, f64::from(args.rate), duration).await;
    let late_accepted = late_starts.await.context("the Late start task failed")?;
    // Let the last Late runs turn Late: their deadline, then two checker
    // cycles.
    let last_deadline = spacing * late_jobs.len() as u32 + Duration::from_secs(STEADY_LATE_RUN);
    let settled = last_deadline + Duration::from_secs(2 * args.check_interval);
    if let Some(wait) = settled.checked_sub(started.elapsed()) {
        sleep(wait).await;
    }
    let _ = stop_sampler.send(());
    let lags = sampler.await.context("the lag sampler failed")?;
    let after = client.metrics().await?;
    let summary = Summary::of(&recorder.take());
    let server = ServerDelta::between(&before, &after);
    let closes = close_runs(
        client,
        late_accepted
            .iter()
            .map(|&job| (job, format!("late-{job}")))
            .collect(),
    )
    .await;

    let highest = |value: fn(&Lag) -> f64| {
        lags.iter()
            .map(value)
            .reduce(f64::max)
            .map_or_else(|| "-".into(), seconds)
    };
    println!("### Steady load with Late runs\n");
    println!(
        "A fixed rate of start and success pings (open loop) for {} s. In the first two \
         thirds, {} jobs of their own send a start with an expected duration of {} s and \
         no success: these runs turn Late.\n",
        args.steady_seconds,
        late_jobs.len(),
        STEADY_LATE_RUN
    );
    println!("| Value | Result |");
    println!("|---|---|");
    println!(
        "| Pings/s (target / accepted) | {} / {:.0} |",
        args.rate,
        // The pairs start only in the test time: their answers can come later.
        rate(summary.accepted, duration)
    );
    println!(
        "| p50 / p99 / max (ms) | {} / {} / {} |",
        ms(summary.p50_ms),
        ms(summary.p99_ms),
        ms(summary.max_ms)
    );
    println!(
        "| Engine p99 / max (ms, bucket) | {} |",
        server.ping_times()
    );
    println!(
        "| Runs that turned Late | {:.0} of {} (starts accepted: {}) |",
        server.runs_late,
        late_jobs.len(),
        late_accepted.len()
    );
    println!(
        "| Checker lag, highest of {} stats reads (deadline / repeat) | {} / {} |",
        lags.len(),
        highest(|lag| lag.deadline),
        highest(|lag| lag.repeat),
    );
    println!(
        "| Checker cycle p99 / longest (bucket) | {} |",
        server.cycles()
    );
    println!("| Pairs not sent (client full) | {not_started} |");
    println!("| Errors | {} |", errors(&summary));
    println!(
        "| Errors of the Late starts | {} |",
        errors(&Summary::of(&late_recorder.take()))
    );
    println!(
        "| Errors of the closing successes | {} |\n",
        errors(&closes)
    );
    warn_open_runs(&closes);
    Ok(())
}

/// Write a warning when Late runs stay open: their repeat alarms add work
/// to the checker in the next tests.
fn warn_open_runs(closes: &Summary) {
    if closes.errors() > 0 {
        let text = format!(
            "Warning: {} Late runs stay open, because their closing success failed. Their \
             repeat alarms add work to the checker in the next tests.",
            closes.errors()
        );
        eprintln!("{text}");
        println!("{text}\n");
    }
}

/// The jobs of the accepted starts of a `JoinSet` of start sends.
async fn accepted_jobs(mut sends: JoinSet<Option<usize>>) -> Vec<usize> {
    let mut jobs = Vec::new();
    while let Some(result) = sends.join_next().await {
        jobs.extend(result.ok().flatten());
    }
    jobs
}

/// The p99 and the maximum of the accepted pings in a window, as a table row.
fn window_row(name: &str, samples: &[Sample]) -> String {
    let summary = Summary::of(samples);
    format!(
        "| {name} | {} | {} | {} |",
        summary.accepted,
        ms(summary.p99_ms),
        ms(summary.max_ms)
    )
}

/// The second (from the start of the test) with the highest p99 among the
/// samples, with at least 10 accepted pings.
fn worst_second(samples: &[Sample]) -> Option<(u64, Summary)> {
    let mut seconds: BTreeMap<u64, Vec<Sample>> = BTreeMap::new();
    for sample in samples {
        seconds
            .entry(sample.at.as_secs())
            .or_default()
            .push(*sample);
    }
    seconds
        .into_iter()
        .map(|(second, samples)| (second, Summary::of(&samples)))
        .filter(|(_, summary)| summary.accepted >= 10)
        .max_by(|(_, a), (_, b)| a.p99_ms.total_cmp(&b.p99_ms))
}

/// Test 4: a steady ping rate while `BATCH_RUNS` runs turn Late together.
async fn late_batch(client: &Arc<Client>, layout: Layout, args: &Args) -> anyhow::Result<()> {
    let batch_jobs: Vec<usize> = layout.late_jobs().take(BATCH_RUNS).collect();
    let deadline = BATCH_SEND_AT + Duration::from_secs(BATCH_LATE_RUN);
    // The checker handles the batch in its first cycle after the deadline.
    let window = deadline..deadline + Duration::from_secs(args.check_interval + 2);
    let duration = window.end + Duration::from_secs(args.check_interval);
    eprintln!("Late batch: {} runs", batch_jobs.len());
    let before = client.metrics().await?;
    let recorder = Recorder::new();
    let batch_recorder = Recorder::new();
    let started = Instant::now();
    let batch = {
        let (client, recorder, jobs) = (client.clone(), batch_recorder.clone(), batch_jobs.clone());
        tokio::spawn(async move {
            sleep_until(tokio::time::Instant::from_std(started + BATCH_SEND_AT)).await;
            let mut sends = JoinSet::new();
            for job in jobs {
                let (client, recorder) = (client.clone(), recorder.clone());
                sends.spawn(async move {
                    let run = format!("batch-{job}");
                    let body = start_body(job, &run, BATCH_LATE_RUN);
                    (client.ping(&recorder, body).await == Outcome::Accepted).then_some(job)
                });
            }
            accepted_jobs(sends).await
        })
    };
    let not_started = steady_pairs(client, &recorder, layout, f64::from(args.rate), duration).await;
    let batch_accepted = batch.await.context("the batch task failed")?;
    let after = client.metrics().await?;
    let samples = recorder.take();
    let server = ServerDelta::between(&before, &after);
    let closes = close_runs(
        client,
        batch_accepted
            .iter()
            .map(|&job| (job, format!("batch-{job}")))
            .collect(),
    )
    .await;

    let baseline: Vec<Sample> = samples
        .iter()
        .filter(|s| s.at < BATCH_SEND_AT)
        .copied()
        .collect();
    let in_window: Vec<Sample> = samples
        .iter()
        .filter(|s| window.contains(&s.at))
        .copied()
        .collect();
    println!("### Late batch\n");
    println!(
        "The same fixed rate ({} pings/s) for {} s. At {} s, {} jobs of their own send a \
         start with an expected duration of {} s together: the checker finds these runs \
         due in one cycle, from {} s to {} s.\n",
        args.rate,
        duration.as_secs(),
        BATCH_SEND_AT.as_secs(),
        batch_jobs.len(),
        BATCH_LATE_RUN,
        window.start.as_secs(),
        window.end.as_secs()
    );
    println!("| Pings | Accepted | p99 (ms) | max (ms) |");
    println!("|---|---|---|---|");
    println!(
        "{}",
        window_row(
            &format!("Before the batch (0 to {} s)", BATCH_SEND_AT.as_secs()),
            &baseline
        )
    );
    println!(
        "{}",
        window_row(
            &format!(
                "Checker window ({} to {} s)",
                window.start.as_secs(),
                window.end.as_secs()
            ),
            &in_window
        )
    );
    if let Some((second, worst)) = worst_second(&in_window) {
        println!(
            "| Worst second of the window (from {second} s) | {} | {} | {} |",
            worst.accepted,
            ms(worst.p99_ms),
            ms(worst.max_ms)
        );
    }
    let batch_samples = batch_recorder.take();
    println!("{}", window_row("The batch starts", &batch_samples));
    println!();
    println!(
        "Runs that turned Late: {:.0} of {}. Checker cycle p99 / longest (bucket): {}. Pairs not \
         sent: {not_started}. Errors: {}. Errors of the batch starts: {}. Errors of the closing \
         successes: {}.\n",
        server.runs_late,
        batch_jobs.len(),
        server.cycles(),
        errors(&Summary::of(&samples)),
        errors(&Summary::of(&batch_samples)),
        errors(&closes),
    );
    warn_open_runs(&closes);
    Ok(())
}

/// Test 5: the time of a scrape that reads the install stats, and of a
/// scrape from the cache.
async fn stats_read(client: &Arc<Client>) -> anyhow::Result<()> {
    eprintln!("stats read: wait {} s for the cache", STATS_CACHE.as_secs());
    sleep(STATS_CACHE).await;
    let (fresh, text) = client.timed_metrics().await?;
    let (cached, _) = client.timed_metrics().await?;
    let up = measure::value(&text, STATS_UP, &[]) == Some(1.0);
    println!("### Stats read\n");
    println!("| Scrape of /metrics | Time (ms) |");
    println!("|---|---|");
    println!(
        "| With the install stats read{} | {} |",
        if up { "" } else { " (the read failed)" },
        ms(fresh.as_secs_f64() * 1000.0)
    );
    println!(
        "| From the cache | {} |\n",
        ms(cached.as_secs_f64() * 1000.0)
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let layout = Layout::new(args.jobs)?;
    let client = Arc::new(Client::new(&args)?);
    // Fail early when the metrics URL is wrong.
    client.metrics().await?;
    println!("## {} jobs\n", args.jobs);
    make_jobs(&client, layout).await;
    throughput(&client, layout, &args).await?;
    steady(&client, layout, &args).await?;
    late_batch(&client, layout, &args).await?;
    stats_read(&client).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_keeps_one_percent_and_at_least_one_batch_for_late_runs() {
        assert_eq!(Layout::new(1_000).expect("valid").normal, 900);
        assert_eq!(Layout::new(10_000).expect("valid").normal, 9_900);
        let large = Layout::new(100_000).expect("valid");
        assert_eq!(large.normal, 99_000);
        assert_eq!(large.late_jobs(), 99_000..100_000);
        assert!(Layout::new(199).is_err());
        assert_eq!(Layout::new(200).expect("valid").late_jobs().len(), 100);
    }

    #[test]
    fn bodies_are_pings_of_the_api() {
        assert_eq!(
            start_body(7, "r1", 60),
            r#"{"job":"load-000007","run_id":"r1","expected_duration":60}"#
        );
        assert_eq!(
            success_body(123_456, "late-9"),
            r#"{"job":"load-123456","event":"success","run_id":"late-9"}"#
        );
    }

    fn sample(at_ms: u64, latency_ms: u64) -> Sample {
        Sample {
            at: Duration::from_millis(at_ms),
            latency: Duration::from_millis(latency_ms),
            outcome: Outcome::Accepted,
        }
    }

    #[test]
    fn worst_second_needs_ten_pings_and_takes_the_highest_p99() {
        let mut samples: Vec<Sample> = (0..10).map(|n| sample(1_000 + n, 5)).collect();
        samples.extend((0..10).map(|n| sample(2_000 + n, 50)));
        // Second 3 has the slowest ping, but too few pings.
        samples.push(sample(3_000, 900));
        let (second, worst) = worst_second(&samples).expect("a second");
        assert_eq!(second, 2);
        assert_eq!(worst.p99_ms, 50.0);
        assert!(worst_second(&samples[..5]).is_none());
    }

    #[test]
    fn lag_reads_each_kind() {
        let text = "cronchk_checker_lag_seconds{kind=\"deadline\"} 1.5\n\
                    cronchk_checker_lag_seconds{kind=\"repeat\"} 2.25\n";
        assert_eq!(
            Lag::of(text),
            Some(Lag {
                deadline: 1.5,
                repeat: 2.25
            })
        );
        // A failed stats read clears the gauges.
        assert_eq!(Lag::of("cronchk_db_stats_up 0\n"), None);
    }

    #[test]
    fn ping_times_give_the_buckets_of_the_p99_and_of_the_longest_ping() {
        let server = |ping: measure::Buckets| ServerDelta {
            ping,
            cycles: Vec::new(),
            runs_late: 0.0,
        };
        // 100 pings: 99 in the 5 ms bucket, 1 in the 2.5 s bucket.
        let one_slow = vec![
            (0.005, 99.0),
            (1.0, 99.0),
            (2.5, 100.0),
            (f64::INFINITY, 100.0),
        ];
        assert_eq!(server(one_slow).ping_times(), "≤ 5.0 / ≤ 2500.0");
        let too_slow = vec![(0.005, 99.0), (30.0, 99.0), (f64::INFINITY, 100.0)];
        assert_eq!(server(too_slow).ping_times(), "≤ 5.0 / > 30000");
        assert_eq!(server(Vec::new()).ping_times(), "- / -");
    }

    // The tests pause the tokio clock: it moves only when each task waits, so
    // the timing does not depend on the load of the machine.
    #[tokio::test(start_paused = true)]
    async fn open_loop_starts_units_at_the_rate() {
        let count = Arc::new(AtomicU64::new(0));
        let counter = count.clone();
        let not_started = open_loop(200.0, Duration::from_millis(500), move |_| {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        })
        .await;
        assert_eq!(not_started, 0);
        // The last tick before 0.5 s is at 0.49 s: 98 units are due.
        let started = count.load(Ordering::Relaxed);
        assert!((97..=98).contains(&started), "{started}");
    }

    #[tokio::test(start_paused = true)]
    async fn open_loop_counts_units_with_no_free_place() {
        let not_started = open_loop(10_000.0, Duration::from_millis(200), |_| async {
            sleep(Duration::from_secs(1)).await;
        })
        .await;
        // 1,900 units are due at the last tick (0.19 s), and each one waits
        // for 1 s: only MAX_IN_FLIGHT of them start.
        let expected = 1_900 - MAX_IN_FLIGHT as u64;
        assert!(
            (expected - 1..=expected).contains(&not_started),
            "{not_started}"
        );
    }
}
