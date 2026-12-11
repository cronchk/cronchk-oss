//! The numbers of the load test: the latency of each ping, and the values
//! of the `/metrics` text (OpenMetrics) of the engine.

use std::collections::BTreeMap;
use std::time::Duration;

/// The result of one ping request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// 202: the engine accepted the ping.
    Accepted,
    /// 429: a rate limit or an organization limit refused the ping.
    Limited,
    /// An other HTTP status.
    Other,
    /// No answer: a connection error or the client timeout.
    Failed,
}

/// One ping request.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    /// The send time, from the start of the test.
    pub at: Duration,
    /// The time to the full answer.
    pub latency: Duration,
    pub outcome: Outcome,
}

/// The summary of a list of samples.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Summary {
    pub requests: usize,
    pub accepted: usize,
    pub limited: usize,
    pub other: usize,
    pub failed: usize,
    /// The latencies of the accepted pings, in milliseconds.
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

impl Summary {
    /// The summary of the samples. The latencies are of the accepted pings
    /// only; 0 when no ping was accepted.
    pub fn of<'a>(samples: impl IntoIterator<Item = &'a Sample>) -> Summary {
        let mut summary = Summary::default();
        let mut latencies = Vec::new();
        for sample in samples {
            summary.requests += 1;
            match sample.outcome {
                Outcome::Accepted => {
                    summary.accepted += 1;
                    latencies.push(sample.latency.as_secs_f64() * 1000.0);
                }
                Outcome::Limited => summary.limited += 1,
                Outcome::Other => summary.other += 1,
                Outcome::Failed => summary.failed += 1,
            }
        }
        latencies.sort_by(f64::total_cmp);
        summary.p50_ms = percentile(&latencies, 0.5);
        summary.p99_ms = percentile(&latencies, 0.99);
        summary.max_ms = latencies.last().copied().unwrap_or(0.0);
        summary
    }

    /// The requests that did not get a 202.
    pub fn errors(&self) -> usize {
        self.limited + self.other + self.failed
    }
}

/// The value at rank `q` (0 to 1) of sorted values, with the nearest-rank
/// method; 0 for no values.
pub fn percentile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    // The nearest rank is ceil(q × n), from 1.
    let rank = (q * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// The value of a sample line of the metrics text, when its name is `name`
/// and its labels contain each text in `labels` (such as `route="/x"`).
fn line_value(line: &str, name: &str, labels: &[&str]) -> Option<f64> {
    let rest = line.strip_prefix(name)?;
    let (label_text, value) = if let Some(rest) = rest.strip_prefix('{') {
        let end = label_set_end(rest)?;
        (&rest[..end], &rest[end + 1..])
    } else if rest.starts_with(' ') {
        ("", rest)
    } else {
        // A longer name that starts with `name`.
        return None;
    };
    if !labels.iter().all(|label| label_text.contains(label)) {
        return None;
    }
    // The value is the first field. An exemplar (`# {…} value`) can follow.
    value.split_whitespace().next()?.parse().ok()
}

/// The place of the `}` that ends a label set, in the text after its `{`.
/// A label value is quoted and can contain `}` (such as the route
/// `/api/v1/ping/{key}`) and escaped quotes.
fn label_set_end(text: &str) -> Option<usize> {
    let mut quoted = false;
    let mut escaped = false;
    for (at, character) in text.char_indices() {
        match character {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '}' if !quoted => return Some(at),
            _ => {}
        }
    }
    None
}

/// The sum of the samples called `name` with the labels `labels`; `None`
/// when the text has no such sample.
pub fn value(text: &str, name: &str, labels: &[&str]) -> Option<f64> {
    text.lines()
        .filter_map(|line| line_value(line, name, labels))
        .reduce(|sum, value| sum + value)
}

/// The cumulative buckets of a histogram: the upper bound (`le`) and the
/// count, from the lowest bound to `+Inf`. Samples of the same bound with
/// other labels are added.
pub type Buckets = Vec<(f64, f64)>;

/// The buckets of the histogram `name` (with no `_bucket` suffix) with the
/// labels `labels`.
pub fn buckets(text: &str, name: &str, labels: &[&str]) -> Buckets {
    let bucket_name = format!("{name}_bucket");
    let mut by_bound: BTreeMap<u64, (f64, f64)> = BTreeMap::new();
    for line in text.lines() {
        let Some(count) = line_value(line, &bucket_name, labels) else {
            continue;
        };
        let Some(bound) = le(line) else { continue };
        // The bits of a positive f64 sort as the number does.
        let entry = by_bound.entry(bound.to_bits()).or_insert((bound, 0.0));
        entry.1 += count;
    }
    by_bound.into_values().collect()
}

/// The `le` label of a bucket line.
fn le(line: &str) -> Option<f64> {
    // `le` is a full label name: after `{` or `,`, not the end of a name
    // such as `rule`.
    let start = ["{le=\"", ",le=\""]
        .iter()
        .find_map(|label| line.find(label).map(|at| at + label.len()))?;
    let end = start + line[start..].find('"')?;
    match &line[start..end] {
        "+Inf" => Some(f64::INFINITY),
        bound => bound.parse().ok(),
    }
}

/// The buckets of `after` minus the buckets of `before`: the requests
/// between two scrapes.
pub fn delta(before: &Buckets, after: &Buckets) -> Buckets {
    after
        .iter()
        .map(|&(bound, count)| {
            let old = before
                .iter()
                .find(|(old_bound, _)| old_bound.to_bits() == bound.to_bits())
                .map_or(0.0, |&(_, old)| old);
            (bound, count - old)
        })
        .collect()
}

/// The upper bound of the first bucket that holds the rank `q` (0 to 1) of
/// the samples: the value at rank `q` is at most this bound. `bound(1.0, …)`
/// is the bound of the largest sample. The result is `+Inf` when the rank is
/// above the highest finite bound, and `None` when the buckets have no
/// samples. The buckets are too wide for an estimate in a bucket: the lowest
/// bucket of the HTTP histogram is 0 to 5 ms.
pub fn bound(q: f64, buckets: &Buckets) -> Option<f64> {
    let total = buckets.last()?.1;
    if total <= 0.0 {
        return None;
    }
    let rank = q * total;
    buckets
        .iter()
        .find(|&&(_, count)| count >= rank)
        .map(|&(bound, _)| bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ms: u64, outcome: Outcome) -> Sample {
        Sample {
            at: Duration::ZERO,
            latency: Duration::from_millis(ms),
            outcome,
        }
    }

    #[test]
    fn percentile_uses_the_nearest_rank() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&values, 0.5), 50.0);
        assert_eq!(percentile(&values, 0.99), 99.0);
        assert_eq!(percentile(&values, 1.0), 100.0);
        assert_eq!(percentile(&values, 0.0), 1.0);
        assert_eq!(percentile(&[7.0], 0.99), 7.0);
        assert_eq!(percentile(&[], 0.99), 0.0);
    }

    #[test]
    fn summary_counts_outcomes_and_uses_accepted_latencies() {
        let samples = [
            sample(10, Outcome::Accepted),
            sample(30, Outcome::Accepted),
            sample(20, Outcome::Accepted),
            sample(900, Outcome::Limited),
            sample(5, Outcome::Other),
            sample(30_000, Outcome::Failed),
        ];
        let summary = Summary::of(&samples);
        assert_eq!(summary.requests, 6);
        assert_eq!(summary.accepted, 3);
        assert_eq!((summary.limited, summary.other, summary.failed), (1, 1, 1));
        assert_eq!(summary.errors(), 3);
        assert_eq!(summary.p50_ms, 20.0);
        assert_eq!(summary.p99_ms, 30.0);
        assert_eq!(summary.max_ms, 30.0);
        assert_eq!(Summary::of(&[]), Summary::default());
    }

    const TEXT: &str = "\
# HELP cronchk_checker_lag_seconds The database time minus the oldest due time.
# TYPE cronchk_checker_lag_seconds gauge
cronchk_checker_lag_seconds 1.5
cronchk_checker_lag_seconds_other 9
cronchk_checker_runs_late_total 12
cronchk_http_request_duration_seconds_sum{route=\"/api/v1/ping\"} 3.0
cronchk_http_request_duration_seconds_count{route=\"/api/v1/ping\"} 100
cronchk_http_request_duration_seconds_bucket{le=\"0.005\",route=\"/api/v1/ping\"} 50
cronchk_http_request_duration_seconds_bucket{le=\"0.01\",route=\"/api/v1/ping\"} 90
cronchk_http_request_duration_seconds_bucket{le=\"0.025\",route=\"/api/v1/ping\"} 100
cronchk_http_request_duration_seconds_bucket{le=\"+Inf\",route=\"/api/v1/ping\"} 100
cronchk_http_request_duration_seconds_bucket{le=\"0.005\",route=\"/login\"} 7
cronchk_http_request_duration_seconds_bucket{le=\"0.01\",route=\"/login\"} 7
cronchk_http_request_duration_seconds_bucket{le=\"0.025\",route=\"/login\"} 7
cronchk_http_request_duration_seconds_bucket{le=\"+Inf\",route=\"/login\"} 8
cronchk_ping_requests_total{outcome=\"accepted\",auth=\"header\"} 40
cronchk_ping_requests_total{outcome=\"accepted\",auth=\"path\"} 2
cronchk_ping_requests_total{outcome=\"busy\",auth=\"header\"} 1
# EOF
";

    #[test]
    fn value_reads_a_gauge_and_adds_label_sets() {
        assert_eq!(value(TEXT, "cronchk_checker_lag_seconds", &[]), Some(1.5));
        assert_eq!(
            value(TEXT, "cronchk_checker_runs_late_total", &[]),
            Some(12.0)
        );
        assert_eq!(
            value(
                TEXT,
                "cronchk_ping_requests_total",
                &["outcome=\"accepted\""]
            ),
            Some(42.0)
        );
        assert_eq!(value(TEXT, "cronchk_ping_requests_total", &[]), Some(43.0));
        assert_eq!(value(TEXT, "cronchk_missing", &[]), None);
        // A `}` and an escaped quote in a label value, and an exemplar.
        let text = "x_total{route=\"/api/v1/ping/{key}\",note=\"a\\\"}\"} 7 # {trace=\"t\"} 0.5\n";
        assert_eq!(
            value(text, "x_total", &["route=\"/api/v1/ping/{key}\""]),
            Some(7.0)
        );
        // A longer name is a different metric.
        assert_eq!(value(TEXT, "cronchk_checker_lag", &[]), None);
    }

    #[test]
    fn buckets_read_one_route_from_lowest_bound() {
        let ping = buckets(
            TEXT,
            "cronchk_http_request_duration_seconds",
            &["route=\"/api/v1/ping\""],
        );
        assert_eq!(
            ping,
            vec![
                (0.005, 50.0),
                (0.01, 90.0),
                (0.025, 100.0),
                (f64::INFINITY, 100.0)
            ]
        );
        let all = buckets(TEXT, "cronchk_http_request_duration_seconds", &[]);
        assert_eq!(all.last(), Some(&(f64::INFINITY, 108.0)));
        assert!(buckets(TEXT, "cronchk_missing", &[]).is_empty());
        // `le` is a full label name, not the end of `rule`.
        let text = "x_bucket{rule=\"9\",le=\"0.1\"} 3\nx_bucket{rule=\"9\",le=\"+Inf\"} 4\n";
        assert_eq!(
            buckets(text, "x", &[]),
            vec![(0.1, 3.0), (f64::INFINITY, 4.0)]
        );
    }

    #[test]
    fn bound_is_the_upper_bound_of_the_bucket_of_the_rank() {
        let ping = buckets(
            TEXT,
            "cronchk_http_request_duration_seconds",
            &["route=\"/api/v1/ping\""],
        );
        // Rank 50 is the end of the first bucket; rank 70 is in the second.
        assert_eq!(bound(0.5, &ping), Some(0.005));
        assert_eq!(bound(0.7, &ping), Some(0.01));
        assert_eq!(bound(0.99, &ping), Some(0.025));
        assert_eq!(bound(1.0, &ping), Some(0.025));
        // A rank above the highest finite bound gives +Inf.
        let login = buckets(
            TEXT,
            "cronchk_http_request_duration_seconds",
            &["route=\"/login\""],
        );
        assert_eq!(bound(0.5, &login), Some(0.005));
        assert_eq!(bound(0.99, &login), Some(f64::INFINITY));
        assert_eq!(bound(0.99, &Vec::new()), None);
        assert_eq!(bound(0.99, &vec![(0.1, 0.0), (f64::INFINITY, 0.0)]), None);
    }

    #[test]
    fn delta_subtracts_the_first_scrape() {
        let before = vec![(0.005, 10.0), (0.01, 20.0), (f64::INFINITY, 20.0)];
        let after = vec![(0.005, 15.0), (0.01, 40.0), (f64::INFINITY, 41.0)];
        assert_eq!(
            delta(&before, &after),
            vec![(0.005, 5.0), (0.01, 20.0), (f64::INFINITY, 21.0)]
        );
        // No first scrape: the full counts.
        assert_eq!(delta(&Vec::new(), &after), after);
    }
}
