//! API keys and other random tokens.
//!
//! An API key is `ck_` and 40 characters from the lowercase base32 alphabet
//! (`a` to `z`, `2` to `7`): 200 random bits. The database keeps only the
//! SHA-256 hash of a key and its first characters, to show in the webapp.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// The prefix of each API key.
pub const KEY_PREFIX: &str = "ck_";

/// The number of characters after the prefix.
const KEY_BODY_CHARS: usize = 40;

/// The number of characters of a key that the webapp shows.
pub const SHOWN_CHARS: usize = 10;

const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

/// A new API key, its hash and the characters to show.
pub struct NewKey {
    /// The full key. Show it to the user one time, then forget it.
    pub key: String,
    /// The SHA-256 hash of the key, for the database.
    pub hash: Vec<u8>,
    /// The first characters of the key, for the webapp.
    pub shown: String,
}

/// Make a new random API key.
pub fn generate_key() -> NewKey {
    let key = format!("{KEY_PREFIX}{}", random_base32(KEY_BODY_CHARS));
    NewKey {
        hash: hash(&key),
        shown: key[..SHOWN_CHARS].to_string(),
        key,
    }
}

/// True if `key` has the format of an API key. Use this check before a
/// database lookup.
pub fn is_key_format(key: &str) -> bool {
    key.strip_prefix(KEY_PREFIX).is_some_and(|body| {
        body.len() == KEY_BODY_CHARS && body.bytes().all(|b| BASE32.contains(&b))
    })
}

/// The SHA-256 hash of a key or a token.
pub fn hash(value: &str) -> Vec<u8> {
    Sha256::digest(value.as_bytes()).to_vec()
}

/// A random string of `chars` characters from the lowercase base32 alphabet.
/// Each character has 5 random bits.
pub fn random_base32(chars: usize) -> String {
    let mut bytes = vec![0u8; chars];
    getrandom::fill(&mut bytes).expect("the operating system gives random bytes");
    bytes
        .iter()
        .map(|byte| char::from(BASE32[usize::from(byte & 0x1f)]))
        .collect()
}

/// A short cache of API keys that the database confirmed. It saves a
/// database query on most pings. A revoked key can work for up to `ttl` on
/// an instance that has it in its cache: the revoke must call `forget`.
pub struct KeyCache {
    ttl: Duration,
    entries: Mutex<HashMap<Vec<u8>, CachedKey>>,
    /// The last time that this instance recorded the use of each key.
    recorded_use: Mutex<HashMap<i64, Instant>>,
    /// The keys that a revoke on this instance removed, and when. A lookup
    /// that started before the revoke cannot put such a key back.
    forgotten: Mutex<HashMap<i64, Instant>>,
}

/// The size at which `put` removes the old entries of the revoked keys.
const FORGOTTEN_PRUNE_AT: usize = 1000;

/// The time between two records of the use of one key.
const RECORD_USE_EVERY: Duration = Duration::from_secs(60);

/// A confirmed API key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedKey {
    /// The id of the key.
    pub key_id: i64,
    /// The organization of the key.
    pub organization_id: i64,
    added: Instant,
}

/// The cache holds at most this number of keys.
const CACHE_CAPACITY: usize = 10_000;

impl KeyCache {
    /// A cache that keeps each key for `ttl`.
    pub fn new(ttl: Duration) -> Self {
        KeyCache {
            ttl,
            entries: Mutex::new(HashMap::new()),
            recorded_use: Mutex::new(HashMap::new()),
            forgotten: Mutex::new(HashMap::new()),
        }
    }

    /// The cached key for a key hash, if it is in the cache and not too old.
    pub fn get(&self, hash: &[u8]) -> Option<CachedKey> {
        let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries
            .get(hash)
            .filter(|entry| entry.added.elapsed() < self.ttl)
            .copied()
    }

    /// Add a key that the database confirmed.
    pub fn put(&self, hash: Vec<u8>, key_id: i64, organization_id: i64) {
        // Hold the `forgotten` lock until the insert ends, and take the locks
        // in the same order as `forget`: a revoke cannot run between the
        // check and the insert.
        let mut forgotten = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
        if forgotten.len() > FORGOTTEN_PRUNE_AT {
            let ttl = self.ttl;
            forgotten.retain(|_, at| at.elapsed() < ttl);
        }
        if forgotten
            .get(&key_id)
            .is_some_and(|at| at.elapsed() < self.ttl)
        {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= CACHE_CAPACITY && !entries.contains_key(&hash) {
            let ttl = self.ttl;
            entries.retain(|_, entry| entry.added.elapsed() < ttl);
            // Still full: remove the oldest entry only.
            if entries.len() >= CACHE_CAPACITY
                && let Some(oldest) = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.added)
                    .map(|(hash, _)| hash.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(
            hash,
            CachedKey {
                key_id,
                organization_id,
                added: Instant::now(),
            },
        );
    }

    /// Remove a key, for example after a revoke on this instance. For one
    /// cache time, `put` refuses the key: a lookup that read the key before
    /// the revoke cannot put it back.
    pub fn forget(&self, key_id: i64) {
        // The same lock order as `put`: first `forgotten`, then `entries`.
        let mut forgotten = self.forgotten.lock().unwrap_or_else(|e| e.into_inner());
        let ttl = self.ttl;
        forgotten.retain(|_, at| at.elapsed() < ttl);
        forgotten.insert(key_id, Instant::now());
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|_, entry| entry.key_id != key_id);
    }

    /// Forget the last record of the use of a key, after a record failed, so
    /// that the next ping tries again.
    pub fn forget_use(&self, key_id: i64) {
        let mut recorded = self.recorded_use.lock().unwrap_or_else(|e| e.into_inner());
        recorded.remove(&key_id);
    }

    /// True if this instance did not record the use of the key in the last
    /// minute. Then it counts the use as recorded now.
    pub fn should_record_use(&self, key_id: i64) -> bool {
        let mut recorded = self.recorded_use.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if recorded
            .get(&key_id)
            .is_some_and(|last| now.duration_since(*last) < RECORD_USE_EVERY)
        {
            return false;
        }
        if recorded.len() >= CACHE_CAPACITY {
            recorded.retain(|_, last| now.duration_since(*last) < RECORD_USE_EVERY);
        }
        recorded.insert(key_id, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_cache_keeps_keys_for_the_ttl() {
        let cache = KeyCache::new(Duration::from_secs(60));
        cache.put(vec![1], 7, 3);
        let cached = cache.get(&[1]).expect("cached");
        assert_eq!((cached.key_id, cached.organization_id), (7, 3));
        assert_eq!(cache.get(&[2]), None);
        cache.forget(7);
        assert_eq!(cache.get(&[1]), None);
        let short = KeyCache::new(Duration::ZERO);
        short.put(vec![1], 7, 3);
        assert_eq!(short.get(&[1]), None);
    }

    #[test]
    fn use_is_recorded_once_a_minute() {
        let cache = KeyCache::new(Duration::from_secs(60));
        assert!(cache.should_record_use(7));
        assert!(!cache.should_record_use(7));
        assert!(cache.should_record_use(8));
    }

    #[test]
    fn a_full_cache_removes_its_oldest_entry_only() {
        let cache = KeyCache::new(Duration::from_secs(600));
        for i in 0..CACHE_CAPACITY {
            cache.put(i.to_be_bytes().to_vec(), i64::try_from(i).unwrap(), 1);
        }
        cache.put(vec![255], 99_999, 1);
        let entries = cache.entries.lock().unwrap();
        assert_eq!(entries.len(), CACHE_CAPACITY);
        assert!(!entries.contains_key(&0usize.to_be_bytes().to_vec()));
        assert!(entries.contains_key(&vec![255]));
    }

    #[test]
    fn generated_keys_have_the_key_format() {
        let first = generate_key();
        let second = generate_key();
        assert!(is_key_format(&first.key), "{}", first.key);
        assert_eq!(first.key.len(), 43);
        assert_ne!(first.key, second.key);
        assert_eq!(first.hash, hash(&first.key));
        assert_eq!(first.hash.len(), 32);
        assert_eq!(first.shown, &first.key[..10]);
    }

    #[test]
    fn key_format() {
        let body = "a".repeat(40);
        assert!(is_key_format(&format!("ck_{body}")));
        assert!(!is_key_format(&format!("ck_{}", "a".repeat(39))));
        assert!(!is_key_format(&format!("ck_{}", "a".repeat(41))));
        assert!(!is_key_format(&format!("xx_{body}")));
        assert!(!is_key_format(&format!("ck_{}", "A".repeat(40))));
        assert!(!is_key_format(&format!("ck_{}", "1".repeat(40))));
        assert!(!is_key_format(""));
    }

    #[test]
    fn a_forgotten_key_cannot_come_back_at_once() {
        let cache = KeyCache::new(Duration::from_secs(30));
        cache.put(vec![1], 7, 1);
        cache.forget(7);
        // A lookup that read the key before the revoke tries to put it back.
        cache.put(vec![1], 7, 1);
        assert!(cache.get(&[1]).is_none());
        // Another key is not affected.
        cache.put(vec![2], 8, 1);
        assert!(cache.get(&[2]).is_some());
    }
}
