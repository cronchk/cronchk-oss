//! A rate limit for each key (an API key id, a client IP address): a token
//! bucket in memory.
//!
//! Each engine instance counts on its own, so two instances allow two times
//! the limit (PLAN.md, "Decisions beyond PROPOSAL.md").

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The time between two removals of the buckets that are full again. A full
/// bucket holds no limit state: a new bucket for its key is the same.
const IDLE: Duration = Duration::from_secs(600);

/// The limiter holds at most this number of buckets. When it is full, it
/// removes the buckets that are full again (at most once a second). If it is
/// still full, it removes one bucket for each new key, so a full limiter
/// never refuses all new keys.
const MAX_BUCKETS: usize = 100_000;

/// The buckets to look at for one that can go, when the limiter is full.
const EVICTION_CANDIDATES: usize = 64;

/// The log lines each minute that all new keys of a full log limiter share.
const OVERFLOW_LOG_LINES_PER_MINUTE: f64 = 60.0;

/// The rate limiter. One bucket for each key.
pub struct RateLimiter<K = i64> {
    /// The tokens that come back each second.
    rate: f64,
    /// The size of a bucket: the most requests at one time.
    capacity: f64,
    /// For a new key when the limiter is full and each bucket is in use: the
    /// requests each minute that all such keys share. None (a request limit)
    /// refuses them. A log limit gives them a small share, so that new events
    /// still show and the log stays small.
    overflow_per_minute: Option<f64>,
    /// For a new key when the limiter is full and each bucket is in use:
    /// remove the bucket that is nearest to full. A slow limit (each hour or
    /// each day) sets this: its buckets take hours to fill, and new keys must
    /// not wait that long. A fast limit keeps each bucket in use (such as the
    /// account under attack) and refuses the new key.
    evict_nearest_full: bool,
    buckets: Mutex<Buckets<K>>,
}

struct Buckets<K> {
    by_key: HashMap<K, Bucket>,
    last_sweep: Instant,
    /// The shared bucket of the new keys when the limiter is full.
    overflow: Bucket,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl<K: Hash + Eq + Clone> RateLimiter<K> {
    /// A limiter that allows `per_second` requests each second for each key.
    pub fn new(per_second: u32) -> Self {
        let rate = f64::from(per_second.max(1));
        RateLimiter::with_rate(rate, rate)
    }

    /// A limiter that allows `per_minute` requests each minute for each key
    /// (also all at one time).
    pub fn per_minute(per_minute: u32) -> Self {
        let capacity = f64::from(per_minute.max(1));
        RateLimiter::with_rate(capacity / 60.0, capacity)
    }

    /// A limiter that allows `per_hour` requests each hour for each key (also
    /// all at one time).
    pub fn per_hour(per_hour: u32) -> Self {
        let capacity = f64::from(per_hour.max(1));
        let mut limiter = RateLimiter::with_rate(capacity / 3600.0, capacity);
        limiter.evict_nearest_full = true;
        limiter
    }

    /// A limiter that allows `per_day` requests each day for each key (also
    /// all at one time).
    pub fn per_day(per_day: u32) -> Self {
        let capacity = f64::from(per_day.max(1));
        let mut limiter = RateLimiter::with_rate(capacity / 86_400.0, capacity);
        limiter.evict_nearest_full = true;
        limiter
    }

    /// The seconds until one request comes back to an empty bucket.
    pub fn seconds_for_one(&self) -> u64 {
        // The rate is never 0: each constructor takes at least 1.
        (1.0 / self.rate).ceil() as u64
    }

    /// A limiter for log lines: at most `per_minute` lines each minute for
    /// each key. When the limiter is full, all new keys share
    /// `OVERFLOW_LOG_LINES_PER_MINUTE` lines each minute.
    pub fn log_lines_per_minute(per_minute: u32) -> Self {
        let mut limiter = RateLimiter::per_minute(per_minute);
        limiter.overflow_per_minute = Some(OVERFLOW_LOG_LINES_PER_MINUTE);
        // The shared bucket starts full, as the bucket of each key does.
        limiter
            .buckets
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .overflow
            .tokens = OVERFLOW_LOG_LINES_PER_MINUTE;
        limiter
    }

    fn with_rate(rate: f64, capacity: f64) -> Self {
        RateLimiter {
            rate,
            capacity,
            overflow_per_minute: None,
            evict_nearest_full: false,
            buckets: Mutex::new(Buckets {
                by_key: HashMap::new(),
                last_sweep: Instant::now(),
                overflow: Bucket {
                    tokens: 0.0,
                    last: Instant::now(),
                },
            }),
        }
    }

    /// Count one request for `key`. Return false if the key is over its limit.
    pub fn allow(&self, key: K) -> bool {
        self.allow_at(key, Instant::now())
    }

    /// True when `allow` would count a request for `key` now. This takes no
    /// token. Use it before a second limit, so that a request that the second
    /// limit refuses does not use up the first one.
    pub fn would_allow(&self, key: &K) -> bool {
        self.would_allow_at(key, Instant::now())
    }

    fn would_allow_at(&self, key: &K, now: Instant) -> bool {
        let buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        match buckets.by_key.get(key) {
            Some(bucket) => {
                let elapsed = now.duration_since(bucket.last).as_secs_f64();
                (bucket.tokens + elapsed * self.rate).min(self.capacity) >= 1.0
            }
            // A new key has a full bucket. (A full limiter can still refuse
            // it: `allow` gives the answer.)
            None => true,
        }
    }

    fn allow_at(&self, key: K, now: Instant) -> bool {
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        // Remove only the buckets that are full again: a bucket of a slow
        // limit (such as 10 each hour) keeps its state while it fills.
        if now.duration_since(buckets.last_sweep) > IDLE {
            buckets
                .by_key
                .retain(|_, bucket| !self.is_full(bucket, now));
            buckets.last_sweep = now;
        }
        if buckets.by_key.len() >= MAX_BUCKETS && !buckets.by_key.contains_key(&key) {
            if now.duration_since(buckets.last_sweep) > Duration::from_secs(1) {
                buckets
                    .by_key
                    .retain(|_, bucket| !self.is_full(bucket, now));
                buckets.last_sweep = now;
            }
            if buckets.by_key.len() >= MAX_BUCKETS {
                // Remove a bucket that is full again: it holds no limit
                // state. A fast limit never removes a bucket that is in use
                // (such as the account under attack): with no such bucket,
                // it refuses the new key. A slow limit removes the bucket
                // that is nearest to full. Look at a few buckets only, so
                // that this stays cheap.
                let candidates = buckets.by_key.iter().take(EVICTION_CANDIDATES);
                let victim = if self.evict_nearest_full {
                    candidates
                        .max_by(|(_, a), (_, b)| {
                            self.tokens_at(a, now).total_cmp(&self.tokens_at(b, now))
                        })
                        .map(|(key, _)| key.clone())
                } else {
                    candidates
                        .filter(|(_, bucket)| self.is_full(bucket, now))
                        .map(|(key, _)| key.clone())
                        .next()
                };
                match victim {
                    Some(victim) => {
                        buckets.by_key.remove(&victim);
                    }
                    None => {
                        return match self.overflow_per_minute {
                            Some(per_minute) => {
                                take(&mut buckets.overflow, per_minute / 60.0, per_minute, now)
                            }
                            None => false,
                        };
                    }
                }
            }
        }
        let (rate, capacity) = (self.rate, self.capacity);
        let bucket = buckets.by_key.entry(key).or_insert(Bucket {
            tokens: capacity,
            last: now,
        });
        take(bucket, rate, capacity, now)
    }

    /// The tokens of the bucket at `now`, with no cap.
    fn tokens_at(&self, bucket: &Bucket, now: Instant) -> f64 {
        bucket.tokens + now.duration_since(bucket.last).as_secs_f64() * self.rate
    }

    /// True when the bucket is full again at `now`.
    fn is_full(&self, bucket: &Bucket, now: Instant) -> bool {
        self.tokens_at(bucket, now) >= self.capacity
    }
}

/// Refill the bucket for the time since its last use, then take one token.
/// Return false if there is no token.
fn take(bucket: &mut Bucket, rate: f64, capacity: f64, now: Instant) -> bool {
    let elapsed = now.duration_since(bucket.last).as_secs_f64();
    bucket.tokens = (bucket.tokens + elapsed * rate).min(capacity);
    bucket.last = now;
    if bucket.tokens >= 1.0 {
        bucket.tokens -= 1.0;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_rate_then_refuses() {
        let limiter: RateLimiter = RateLimiter::new(3);
        let start = Instant::now();
        assert!(limiter.allow_at(1, start));
        assert!(limiter.allow_at(1, start));
        assert!(limiter.allow_at(1, start));
        assert!(!limiter.allow_at(1, start));
        // Another key has its own bucket.
        assert!(limiter.allow_at(2, start));
    }

    #[test]
    fn per_minute_allows_the_count_then_one_each_period() {
        let limiter: RateLimiter = RateLimiter::per_minute(10);
        let start = Instant::now();
        for _ in 0..10 {
            assert!(limiter.allow_at(1, start));
        }
        assert!(!limiter.allow_at(1, start));
        // One token comes back each 6 seconds.
        assert!(!limiter.allow_at(1, start + Duration::from_secs(5)));
        assert!(limiter.allow_at(1, start + Duration::from_secs(7)));
        assert!(!limiter.allow_at(1, start + Duration::from_secs(8)));
    }

    #[test]
    fn tokens_come_back_with_time() {
        let limiter: RateLimiter = RateLimiter::new(2);
        let start = Instant::now();
        assert!(limiter.allow_at(1, start));
        assert!(limiter.allow_at(1, start));
        assert!(!limiter.allow_at(1, start));
        assert!(limiter.allow_at(1, start + Duration::from_millis(500)));
        assert!(!limiter.allow_at(1, start + Duration::from_millis(500)));
        // The bucket never holds more than one second of requests.
        let later = start + Duration::from_secs(60);
        assert!(limiter.allow_at(1, later));
        assert!(limiter.allow_at(1, later));
        assert!(!limiter.allow_at(1, later));
    }

    #[test]
    fn a_full_limiter_keeps_the_buckets_in_use() {
        let limiter: RateLimiter = RateLimiter::per_minute(10);
        let start = Instant::now();
        // Fill the limiter with buckets that are in use.
        for key in 0..MAX_BUCKETS as i64 {
            assert!(limiter.allow_at(key, start));
        }
        // A new key cannot push out a bucket in use: it is refused.
        assert!(!limiter.allow_at(-1, start + Duration::from_millis(500)));
        // Key 0 keeps its count: 9 more requests, then the limit.
        for _ in 0..9 {
            assert!(limiter.allow_at(0, start + Duration::from_millis(600)));
        }
        assert!(!limiter.allow_at(0, start + Duration::from_millis(700)));
        // When the buckets are full again (6 seconds give one token back, so
        // after 6 s each bucket with one use is full), a new key takes a place.
        assert!(limiter.allow_at(-1, start + Duration::from_secs(7)));
    }

    #[test]
    fn a_full_log_limiter_allows_a_new_key() {
        let limiter: RateLimiter = RateLimiter::log_lines_per_minute(1);
        let start = Instant::now();
        for key in 0..MAX_BUCKETS as i64 {
            assert!(limiter.allow_at(key, start));
        }
        // New keys share 60 lines; they get no bucket, so the buckets in use
        // keep their state.
        let soon = start + Duration::from_millis(500);
        for key in 1..=60 {
            assert!(limiter.allow_at(-key, soon), "new key {key}");
        }
        assert!(!limiter.allow_at(-61, soon));
        assert!(!limiter.allow_at(0, soon));
        // The shared lines come back with time (one each second).
        assert!(limiter.allow_at(-62, soon + Duration::from_secs(2)));
    }

    #[test]
    fn per_hour_allows_the_count_then_one_each_period() {
        let limiter: RateLimiter = RateLimiter::per_hour(10);
        let start = Instant::now();
        for _ in 0..10 {
            assert!(limiter.allow_at(1, start));
        }
        assert!(!limiter.allow_at(1, start));
        // One token comes back each 6 minutes.
        assert!(!limiter.allow_at(1, start + Duration::from_secs(5 * 60)));
        assert!(limiter.allow_at(1, start + Duration::from_secs(7 * 60)));
        assert!(!limiter.allow_at(1, start + Duration::from_secs(8 * 60)));
    }

    #[test]
    fn a_full_slow_limiter_still_takes_a_new_key() {
        let limiter: RateLimiter = RateLimiter::per_day(5);
        let start = Instant::now();
        // Fill the limiter with buckets that are in use: none is full again
        // for hours.
        for key in 0..MAX_BUCKETS as i64 {
            assert!(limiter.allow_at(key, start));
        }
        // A new key takes the place of a bucket that is nearest to full.
        let soon = start + Duration::from_secs(2);
        assert!(limiter.allow_at(-1, soon));
        assert_eq!(limiter.buckets.lock().unwrap().by_key.len(), MAX_BUCKETS);
    }

    #[test]
    fn would_allow_takes_no_token() {
        let limiter: RateLimiter = RateLimiter::per_day(2);
        let start = Instant::now();
        assert!(limiter.would_allow_at(&1, start));
        assert!(limiter.allow_at(1, start));
        assert!(limiter.would_allow_at(&1, start));
        assert!(limiter.would_allow_at(&1, start));
        assert!(limiter.allow_at(1, start));
        assert!(!limiter.would_allow_at(&1, start));
        // One request comes back each 12 hours.
        assert_eq!(limiter.seconds_for_one(), 43_200);
        assert!(limiter.would_allow_at(&1, start + Duration::from_secs(43_201)));
        assert!(limiter.would_allow_at(&2, start));
    }

    #[test]
    fn a_bucket_that_fills_slowly_is_not_removed() {
        let limiter: RateLimiter = RateLimiter::per_hour(10);
        let start = Instant::now();
        for _ in 0..10 {
            assert!(limiter.allow_at(1, start));
        }
        // After the sweep time, the bucket has fewer than 2 tokens again.
        // The sweep keeps it, so the key does not get 10 new requests.
        let later = start + IDLE + Duration::from_secs(1);
        assert!(limiter.allow_at(2, later));
        assert!(limiter.allow_at(1, later));
        assert!(!limiter.allow_at(1, later));
        assert!(limiter.buckets.lock().unwrap().by_key.contains_key(&1));
    }

    #[test]
    fn idle_buckets_are_removed() {
        let limiter: RateLimiter = RateLimiter::new(1);
        let start = Instant::now();
        assert!(limiter.allow_at(1, start));
        let later = start + IDLE + Duration::from_secs(1);
        assert!(limiter.allow_at(2, later));
        let buckets = limiter.buckets.lock().unwrap();
        assert!(!buckets.by_key.contains_key(&1));
    }
}
