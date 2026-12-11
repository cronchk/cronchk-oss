//! The status of each configured provider: the result of its last settings
//! check (`Provider::check_settings`, an online check).
//!
//! `serve` checks each provider at the start and then every
//! `provider_check_interval_minutes` (`dispatcher::run_provider_checks`), and
//! records each result here. The settings page of each organization shows
//! it. The page does not start a check: a check calls the outside service,
//! and the page can load many times. The details of a failed check go only
//! to the server log, for the operator.

use std::collections::BTreeMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};

/// The result of a settings check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckResult {
    /// The provider accepted the settings.
    Ok,
    /// The provider refused the settings, or a network error occurred.
    Failed,
    /// The provider did not answer in time.
    TimedOut,
}

/// The last check of one provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCheck {
    pub result: CheckResult,
    /// The time of the check (the clock of this instance).
    pub checked_at: DateTime<Utc>,
}

/// The last check of each provider, in this instance.
#[derive(Debug, Default)]
pub struct ProviderStatus {
    checks: Mutex<BTreeMap<String, ProviderCheck>>,
}

impl ProviderStatus {
    /// Record the result of a check of the provider `kind`, now.
    pub fn record(&self, kind: &str, result: CheckResult) {
        let check = ProviderCheck {
            result,
            checked_at: Utc::now(),
        };
        self.checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(kind.to_string(), check);
    }

    /// The last check of the provider `kind`. `None`: no check completed yet.
    pub fn get(&self, kind: &str) -> Option<ProviderCheck> {
        self.checks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(kind)
            .copied()
    }
}
