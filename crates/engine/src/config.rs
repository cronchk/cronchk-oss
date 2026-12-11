//! Read and check the engine configuration (`cronchk.toml`).
//!
//! The order of the sources is:
//! 1. The TOML file.
//! 2. Settings that end in `_env`. Each one gives the name of an environment
//!    variable that holds the value. This also applies in provider tables.
//! 3. Environment variables `CRONCHK_<SETTING>`. They override the file.
//!
//! The check collects all errors. Each error names the setting and the problem.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use std::str::FromStr;

use cronchk_providers::Catalog;
use ipnet::IpNet;
use sqlx::postgres::PgConnectOptions;
use toml::{Table, Value};
use url::Url;

use crate::limits::{self, Limits};
use crate::logs::{self, LogFormat};
use crate::retention;

/// The config file that the engine reads when no path is given.
pub const DEFAULT_PATH: &str = "cronchk.toml";

/// The prefix of the environment variables that override settings.
pub const ENV_PREFIX: &str = "CRONCHK_";

/// The suffix of a setting that names an environment variable.
const ENV_SUFFIX: &str = "_env";

const DEFAULT_LISTEN: &str = "0.0.0.0:8080";
const DEFAULT_RATE_LIMIT: i64 = 20;
const MAX_RATE_LIMIT: i64 = 10_000;
const DEFAULT_CHECK_INTERVAL: i64 = 5;
const CHECK_INTERVAL_RANGE: std::ops::RangeInclusive<i64> = 1..=10;
const EXAMPLE_METRICS_LISTEN: &str = "127.0.0.1:9464";
const MIN_METRICS_TOKEN_CHARS: usize = 32;
const JOBS_PER_ORGANIZATION_RANGE: std::ops::RangeInclusive<i64> = 1..=100_000;
const OPEN_RUNS_PER_JOB_RANGE: std::ops::RangeInclusive<i64> = 1..=10_000;
const CHANNELS_PER_ORGANIZATION_RANGE: std::ops::RangeInclusive<i64> = 1..=1_000;
/// The top of this range also bounds the count of each alert (`alerts::write_alert`).
const DELIVERIES_PER_ORGANIZATION_PER_DAY_RANGE: std::ops::RangeInclusive<i64> = 1..=100_000;
const RETENTION_DAYS_RANGE: std::ops::RangeInclusive<i64> = 1..=3_650;
/// The default time between two settings checks of each provider.
const DEFAULT_PROVIDER_CHECK_MINUTES: i64 = 60;
/// One minute to one week.
const PROVIDER_CHECK_MINUTES_RANGE: std::ops::RangeInclusive<i64> = 1..=10_080;

/// Optional settings that an empty `CRONCHK_<SETTING>` value clears.
const CLEARABLE: &[&str] = &[
    "api_url",
    "watchdog_url",
    "terms_url",
    "privacy_url",
    "trusted_proxies",
    "allowed_email_domains",
    "metrics_listen",
    "metrics_token",
];

/// The settings of the top level of the file, in the order of the documentation.
pub const SETTINGS: &[&str] = &[
    "database_url",
    "listen",
    "public_url",
    "api_url",
    "watchdog_url",
    "signup",
    "terms_url",
    "privacy_url",
    "rate_limit_per_second",
    "check_interval_seconds",
    "trusted_proxies",
    "metrics_listen",
    "metrics_token",
    "log_format",
    "log_level",
    "allowed_providers",
    "allowed_email_domains",
    "max_jobs_per_organization",
    "max_open_runs_per_job",
    "max_channels_per_organization",
    "max_deliveries_per_organization_per_day",
    "retention_days",
    "provider_check_interval_minutes",
    "providers",
];

/// Who can sign up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signup {
    /// Each person can sign up.
    Open,
    /// Only people with an invitation, also for the first user of the
    /// install. The operator makes the first user with `cronchk create-user`.
    InviteOnly,
}

/// The engine configuration after all checks.
#[derive(Clone)]
pub struct Config {
    /// The Postgres connection URL.
    pub database_url: String,
    /// The address of the HTTP server.
    pub listen: SocketAddr,
    /// The public URL of the install, with no slash at the end. Alerts use it for links.
    pub public_url: String,
    /// The public URL of the ping API, with no slash at the end: `api_url`,
    /// else `public_url`. An install can serve the ping API on another host,
    /// such as `api.cronchk.com`. The webapp shows it to the users.
    pub api_url: String,
    /// The URL that the engine pings every minute. `None` turns the watchdog off.
    pub watchdog_url: Option<String>,
    /// Who can sign up.
    pub signup: Signup,
    /// The terms of use of the install. The sign-up and invitation pages and
    /// the footer link them when they are set.
    pub terms_url: Option<String>,
    /// The privacy policy of the install, linked as `terms_url`.
    pub privacy_url: Option<String>,
    /// The ping rate limit for each API key.
    pub rate_limit_per_second: u32,
    /// The time between two checker cycles.
    pub check_interval: Duration,
    /// The proxies that can give the client IP address in `X-Forwarded-For`
    /// and the request id in `X-Request-Id`.
    pub trusted_proxies: Vec<IpNet>,
    /// The address of the metrics listener (`GET /metrics`). `None` turns
    /// it off.
    pub metrics_listen: Option<SocketAddr>,
    /// The bearer token of `/metrics`. `None`: no token. A secret.
    pub metrics_token: Option<String>,
    /// The format of the log lines on stderr.
    pub log_format: LogFormat,
    /// The log filter in the `RUST_LOG` syntax. `RUST_LOG` wins when it is set.
    pub log_level: String,
    /// The providers that organizations can use for their channels (security
    /// F02). `None` allows each configured provider. Each name in the list
    /// has a provider table.
    pub allowed_providers: Option<Vec<String>>,
    /// The domains that email receivers can have, in lowercase ASCII form.
    /// Only the domain itself matches, not its subdomains. Empty allows each
    /// domain.
    pub allowed_email_domains: Vec<String>,
    /// The limits for each organization (security F03): the `max_*`
    /// settings.
    pub limits: Limits,
    /// The retention task deletes closed runs, alerts and deliveries that are
    /// older than this number of days.
    pub retention_days: u32,
    /// The time between two settings checks of each provider.
    pub provider_check_interval: Duration,
    /// The provider tables, with the `_env` settings resolved. The provider
    /// catalog reads these tables.
    pub providers: BTreeMap<String, Table>,
}

/// Hide the database URL, the watchdog URL, the metrics token and the
/// provider settings, because they contain secrets. The watchdog URL can
/// contain an API key.
impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &"<hidden>")
            .field("listen", &self.listen)
            .field("public_url", &self.public_url)
            .field("api_url", &self.api_url)
            .field(
                "watchdog_url",
                &self.watchdog_url.as_ref().map(|_| "<hidden>"),
            )
            .field("signup", &self.signup)
            .field("terms_url", &self.terms_url)
            .field("privacy_url", &self.privacy_url)
            .field("rate_limit_per_second", &self.rate_limit_per_second)
            .field("check_interval", &self.check_interval)
            .field("trusted_proxies", &self.trusted_proxies)
            .field("metrics_listen", &self.metrics_listen)
            .field(
                "metrics_token",
                &self.metrics_token.as_ref().map(|_| "<hidden>"),
            )
            .field("log_format", &self.log_format)
            .field("log_level", &self.log_level)
            .field("allowed_providers", &self.allowed_providers)
            .field("allowed_email_domains", &self.allowed_email_domains)
            .field("limits", &self.limits)
            .field("retention_days", &self.retention_days)
            .field("provider_check_interval", &self.provider_check_interval)
            .field("providers", &self.providers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Config {
    /// Build the provider catalog from the provider tables. The errors have
    /// the same form as the other config errors. (`load` already checked the
    /// settings.)
    pub fn catalog(&self) -> Result<Catalog, ConfigError> {
        Catalog::from_tables(&self.providers).map_err(|errors| ConfigError {
            errors: errors.lines().to_vec(),
        })
    }
}

/// All the problems that the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    /// One message for each problem.
    pub errors: Vec<String>,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.errors.join("\n"))
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    fn one(message: String) -> Self {
        ConfigError {
            errors: vec![message],
        }
    }
}

impl Config {
    /// Read the config file and use the process environment.
    ///
    /// With no `path`, read `cronchk.toml` in the current directory. If that
    /// file does not exist, the environment must give all required settings.
    /// A `path` that is given must exist.
    pub fn load(path: Option<&Path>) -> Result<Config, ConfigError> {
        let read_error = |path: &Path, e: std::io::Error| {
            ConfigError::one(format!(
                "cannot read the config file {}: {e}",
                path.display()
            ))
        };
        let text = match path {
            Some(path) => std::fs::read_to_string(path).map_err(|e| read_error(path, e))?,
            None => match std::fs::read_to_string(DEFAULT_PATH) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(read_error(Path::new(DEFAULT_PATH), e)),
            },
        };
        Config::from_toml_checked(&text, |name| std::env::var(name).ok(), true)
    }

    /// A name for the source of the configuration, for messages: the file
    /// path, or a note that only the environment gives the settings.
    pub fn source_label(path: Option<&Path>) -> String {
        match path {
            Some(path) => path.display().to_string(),
            None => match std::fs::metadata(DEFAULT_PATH) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    format!("environment ({DEFAULT_PATH} not found)")
                }
                _ => DEFAULT_PATH.to_string(),
            },
        }
    }

    /// Read the config from TOML text. `env` gives the value of an environment variable.
    pub fn from_toml(
        text: &str,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, ConfigError> {
        Config::from_toml_checked(text, env, false)
    }

    /// Like `from_toml`. With `check_providers`, also check the provider
    /// settings with the provider catalog, and report these errors with the
    /// other errors (`load` does this).
    fn from_toml_checked(
        text: &str,
        env: impl Fn(&str) -> Option<String>,
        check_providers: bool,
    ) -> Result<Config, ConfigError> {
        let mut table: Table = text.parse().map_err(|e: toml::de::Error| {
            let place = e
                .span()
                .map(|span| {
                    let line = text[..span.start].matches('\n').count() + 1;
                    format!(" (line {line})")
                })
                .unwrap_or_default();
            ConfigError::one(format!(
                "the config file is not valid TOML{place}: {}",
                e.message().trim()
            ))
        })?;

        let mut errors = Errors::default();

        // Report unknown settings with the key as written, before the `_env`
        // settings change their names.
        let unknown: Vec<String> = table
            .keys()
            .filter(|key| !SETTINGS.contains(&base_name(key)))
            .cloned()
            .collect();
        for key in unknown {
            table.remove(&key);
            errors.add(&key, format!("{key}: unknown setting"));
        }

        // Top-level `<setting>_env` values. The reader parses them in the same
        // way as `CRONCHK_<SETTING>` overrides, so they work for all types.
        let from_env = resolve_top_level_env(&mut table, &env, &mut errors);
        // Provider tables keep the resolved values as strings. Each provider
        // reads its own table.
        if let Some(Value::Table(providers)) = table.get_mut("providers") {
            for (name, settings) in providers.iter_mut() {
                if let Value::Table(settings) = settings {
                    resolve_env_settings(
                        settings,
                        &format!("providers.{name}."),
                        &env,
                        &mut errors,
                    );
                }
            }
        }

        let mut reader = Reader {
            table: &table,
            from_env: &from_env,
            env: &env,
            errors: &mut errors,
        };
        let database_url = reader.database_url();
        let listen = reader.listen();
        let public_url = reader.url("public_url", Required::Yes, Secret::No, Slash::Remove);
        let api_url = reader.url("api_url", Required::No, Secret::No, Slash::Remove);
        let watchdog_url = reader.url("watchdog_url", Required::No, Secret::Yes, Slash::Keep);
        let signup = reader.signup();
        let terms_url = reader.url("terms_url", Required::No, Secret::No, Slash::Keep);
        let privacy_url = reader.url("privacy_url", Required::No, Secret::No, Slash::Keep);
        let rate_limit = reader.integer(
            "rate_limit_per_second",
            DEFAULT_RATE_LIMIT,
            1..=MAX_RATE_LIMIT,
        );
        let check_interval = reader.integer(
            "check_interval_seconds",
            DEFAULT_CHECK_INTERVAL,
            CHECK_INTERVAL_RANGE,
        );
        let trusted_proxies = reader.trusted_proxies();
        let metrics_listen = reader.metrics_listen(listen);
        let metrics_token = reader.metrics_token(metrics_listen.is_some());
        let log_format = reader.log_format();
        let log_level = reader.log_level();
        let providers = reader.providers();
        let allowed_providers = reader.allowed_providers(&providers);
        let allowed_email_domains = reader.allowed_email_domains();
        let limits = Limits {
            jobs_per_organization: reader.integer(
                "max_jobs_per_organization",
                limits::DEFAULT_JOBS_PER_ORGANIZATION,
                JOBS_PER_ORGANIZATION_RANGE,
            ),
            open_runs_per_job: reader.integer(
                "max_open_runs_per_job",
                limits::DEFAULT_OPEN_RUNS_PER_JOB,
                OPEN_RUNS_PER_JOB_RANGE,
            ),
            channels_per_organization: reader.integer(
                "max_channels_per_organization",
                limits::DEFAULT_CHANNELS_PER_ORGANIZATION,
                CHANNELS_PER_ORGANIZATION_RANGE,
            ),
            deliveries_per_organization_per_day: reader.integer(
                "max_deliveries_per_organization_per_day",
                limits::DEFAULT_DELIVERIES_PER_ORGANIZATION_PER_DAY,
                DELIVERIES_PER_ORGANIZATION_PER_DAY_RANGE,
            ),
        };
        let provider_check_interval = reader.integer(
            "provider_check_interval_minutes",
            DEFAULT_PROVIDER_CHECK_MINUTES,
            PROVIDER_CHECK_MINUTES_RANGE,
        );
        let retention_days = reader.integer(
            "retention_days",
            i64::from(retention::DEFAULT_RETENTION_DAYS),
            RETENTION_DAYS_RANGE,
        );
        if check_providers && let Err(provider_errors) = Catalog::from_tables(&providers) {
            errors
                .messages
                .extend(provider_errors.lines().iter().cloned());
        }

        if !errors.messages.is_empty() {
            return Err(ConfigError {
                errors: errors.messages,
            });
        }
        Ok(Config {
            database_url: database_url.unwrap_or_default(),
            listen: listen.unwrap_or_else(|| DEFAULT_LISTEN.parse().expect("valid default")),
            api_url: api_url.unwrap_or_else(|| public_url.clone().unwrap_or_default()),
            public_url: public_url.unwrap_or_default(),
            watchdog_url,
            signup: signup.unwrap_or(Signup::InviteOnly),
            terms_url,
            privacy_url,
            rate_limit_per_second: u32::try_from(rate_limit).unwrap_or(1),
            check_interval: Duration::from_secs(u64::try_from(check_interval).unwrap_or(1)),
            trusted_proxies,
            metrics_listen,
            metrics_token,
            log_format,
            log_level,
            allowed_providers,
            allowed_email_domains,
            limits,
            retention_days: u32::try_from(retention_days)
                .unwrap_or(retention::DEFAULT_RETENTION_DAYS),
            provider_check_interval: Duration::from_secs(
                u64::try_from(provider_check_interval).unwrap_or(60) * 60,
            ),
            providers,
        })
    }
}

/// The error messages, and the settings that have an error. A setting with an
/// error gets no second error for the same cause.
#[derive(Default)]
struct Errors {
    messages: Vec<String>,
    failed: HashSet<String>,
}

impl Errors {
    /// Record an error for `setting`, the full name such as `providers.slack.bot_token`.
    fn add(&mut self, setting: &str, message: String) {
        self.failed.insert(setting.to_string());
        self.messages.push(message);
    }

    fn has(&self, setting: &str) -> bool {
        self.failed.contains(setting)
    }
}

/// True when two listen addresses use the same port on the same address, or
/// when one of them listens on all addresses of the other: `0.0.0.0` for an
/// IPv4 address, `::` for each address (a dual-stack socket). Port 0 (a
/// free port) never collides.
fn same_socket(first: SocketAddr, second: SocketAddr) -> bool {
    let (first_ip, second_ip) = (first.ip().to_canonical(), second.ip().to_canonical());
    let covers = |wide: IpAddr, other: IpAddr| match wide {
        IpAddr::V4(v4) => v4.is_unspecified() && other.is_ipv4(),
        IpAddr::V6(v6) => v6.is_unspecified(),
    };
    first.port() == second.port()
        && first.port() != 0
        && (first_ip == second_ip || covers(first_ip, second_ip) || covers(second_ip, first_ip))
}

/// The setting name without the `_env` suffix.
fn base_name(key: &str) -> &str {
    key.strip_suffix(ENV_SUFFIX)
        .filter(|name| !name.is_empty())
        .unwrap_or(key)
}

/// The name of the environment variable that overrides `setting`.
fn override_name(setting: &str) -> String {
    format!("{ENV_PREFIX}{}", setting.to_uppercase())
}

/// The value of `CRONCHK_<SETTING>`, with spaces removed at the ends. An empty
/// value clears a setting in `CLEARABLE`. For other settings, an empty value
/// counts as not set.
fn override_value(env: &impl Fn(&str) -> Option<String>, setting: &str) -> Option<String> {
    let value = env(&override_name(setting)).map(|value| value.trim().to_string());
    if CLEARABLE.contains(&setting) {
        value
    } else {
        value.filter(|value| !value.is_empty())
    }
}

/// The value of an environment variable that an `_env` setting names, with
/// spaces removed at the ends. An empty value counts as not set.
fn env_value(env: &impl Fn(&str) -> Option<String>, variable: &str) -> Option<String> {
    env(variable)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The trimmed variable name in an `_env` setting, if the value is a string
/// that is not empty.
fn variable_name(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Remove each top-level `<setting>_env` key and return the names and the
/// values of the environment variables that they name. A `CRONCHK_<SETTING>` override
/// replaces the value, so the variable is not read then. A setting that is
/// given two times in the file is an error, with or without an override.
fn resolve_top_level_env(
    table: &mut Table,
    env: &impl Fn(&str) -> Option<String>,
    errors: &mut Errors,
) -> HashMap<String, (String, String)> {
    let mut values = HashMap::new();
    let keys: Vec<String> = table
        .keys()
        .filter(|key| base_name(key) != key.as_str())
        .cloned()
        .collect();
    for key in keys {
        let value = table.remove(&key);
        let name = base_name(&key).to_string();
        if name == "providers" {
            errors.add(
                &name,
                format!("{key}: providers cannot come from an environment variable"),
            );
            continue;
        }
        let Some(variable) = variable_name(value.as_ref()) else {
            errors.add(
                &name,
                format!("{key}: must be the name of an environment variable"),
            );
            continue;
        };
        if table.contains_key(&name) {
            errors.add(&name, format!("{name}: set {name} or {key}, not both"));
            continue;
        }
        if override_value(env, &name).is_some() {
            continue;
        }
        match env_value(env, variable) {
            Some(value) => {
                values.insert(name, (variable.to_string(), value));
            }
            None => errors.add(
                &name,
                format!("{key}: the environment variable {variable} is not set"),
            ),
        }
    }
    values
}

/// Replace each `<name>_env` setting with `<name>` and the value of the
/// environment variable. Do this in all tables, so that provider tables can
/// keep their secrets in the environment. A setting whose real name ends in
/// `_env` is not possible, except for a table or an array.
///
/// A resolved value is always a string. Provider config types must accept a
/// number or a boolean that comes as a string.
fn resolve_env_settings(
    table: &mut Table,
    path: &str,
    env: &impl Fn(&str) -> Option<String>,
    errors: &mut Errors,
) {
    let env_keys: Vec<String> = table
        .iter()
        .filter(|(key, value)| {
            key.ends_with(ENV_SUFFIX) && !matches!(value, Value::Table(_) | Value::Array(_))
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in env_keys {
        let full_key = format!("{path}{key}");
        let value = table.remove(&key);
        let name = base_name(&key).to_string();
        if name == key {
            errors.add(
                &full_key,
                format!("{full_key}: write the setting name before {ENV_SUFFIX}"),
            );
            continue;
        }
        let full_name = format!("{path}{name}");
        let Some(variable) = variable_name(value.as_ref()) else {
            errors.add(
                &full_name,
                format!("{full_key}: must be the name of an environment variable"),
            );
            continue;
        };
        if table.contains_key(&name) {
            errors.add(
                &full_name,
                format!("{full_name}: set {name} or {key}, not both"),
            );
            continue;
        }
        match env_value(env, variable) {
            Some(value) => {
                table.insert(name, Value::String(value));
            }
            None => errors.add(
                &full_name,
                format!("{full_key}: the environment variable {variable} is not set"),
            ),
        }
    }
    for (key, value) in table.iter_mut() {
        match value {
            Value::Table(inner) => {
                resolve_env_settings(inner, &format!("{path}{key}."), env, errors);
            }
            Value::Array(items) => {
                for (index, item) in items.iter_mut().enumerate() {
                    if let Value::Table(inner) = item {
                        resolve_env_settings(inner, &format!("{path}{key}[{index}]."), env, errors);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Is a setting required?
#[derive(Clone, Copy, PartialEq, Eq)]
enum Required {
    Yes,
    No,
}

/// Remove the slash at the end of a URL?
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slash {
    Remove,
    Keep,
}

/// Can the value of a setting contain a secret? Error messages do not show secrets.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Secret {
    Yes,
    No,
}

/// Reads typed settings from the table and from `CRONCHK_<SETTING>` overrides.
struct Reader<'a, E: Fn(&str) -> Option<String>> {
    table: &'a Table,
    /// Variable names and values of the top-level `<setting>_env` settings.
    from_env: &'a HashMap<String, (String, String)>,
    env: &'a E,
    errors: &'a mut Errors,
}

/// A raw setting value from the file or from the environment.
enum Raw<'a> {
    File(&'a Value),
    Env(String),
}

impl<'a, E: Fn(&str) -> Option<String>> Reader<'a, E> {
    fn raw(&self, key: &str) -> Option<Raw<'a>> {
        if let Some(value) = override_value(self.env, key) {
            return Some(Raw::Env(value));
        }
        if let Some((_, value)) = self.from_env.get(key) {
            return Some(Raw::Env(value.clone()));
        }
        self.table.get(key).map(Raw::File)
    }

    /// The setting name for an error message. It also names the environment
    /// variable when the value comes from the environment.
    fn label(&self, key: &str) -> String {
        if override_value(self.env, key).is_some() {
            format!("{key} (from {})", override_name(key))
        } else if let Some((variable, _)) = self.from_env.get(key) {
            format!("{key} (from {variable})")
        } else {
            key.to_string()
        }
    }

    fn string(&mut self, key: &str) -> Option<String> {
        match self.raw(key)? {
            Raw::Env(value) => Some(value),
            Raw::File(Value::String(value)) => Some(value.trim().to_string()),
            Raw::File(_) => {
                self.errors.add(key, format!("{key}: must be a string"));
                None
            }
        }
    }

    /// Record "missing value" for a required setting, unless it has an error already.
    fn missing(&mut self, key: &str) {
        if !self.errors.has(key) {
            self.errors.add(key, format!("{key}: missing value"));
        }
    }

    fn database_url(&mut self) -> Option<String> {
        let Some(value) = self.string("database_url").filter(|v| !v.is_empty()) else {
            self.missing("database_url");
            return None;
        };
        // Use the URL parser of sqlx, so that the check accepts the same URLs
        // as the connection: for example a Unix socket with no host.
        let postgres_scheme =
            Url::parse(&value).is_ok_and(|url| matches!(url.scheme(), "postgres" | "postgresql"));
        if postgres_scheme && PgConnectOptions::from_str(&value).is_ok() {
            return Some(value);
        }
        let label = self.label("database_url");
        self.errors.add(
            "database_url",
            format!("{label}: must be a URL such as postgres://user@host/database"),
        );
        None
    }

    fn listen(&mut self) -> Option<SocketAddr> {
        let value = self.string("listen")?;
        match value.parse() {
            Ok(address) => Some(address),
            Err(_) => {
                let label = self.label("listen");
                self.errors.add(
                    "listen",
                    format!(
                        "{label}: \"{value}\" is not an address and port such as {DEFAULT_LISTEN}"
                    ),
                );
                None
            }
        }
    }

    /// Read an http or https URL. An empty optional URL means "not set".
    fn url(
        &mut self,
        key: &str,
        required: Required,
        secret: Secret,
        slash: Slash,
    ) -> Option<String> {
        let Some(value) = self.string(key).filter(|v| !v.is_empty()) else {
            if required == Required::Yes {
                self.missing(key);
            }
            return None;
        };
        match Url::parse(&value) {
            Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => {
                match slash {
                    Slash::Remove => Some(value.trim_end_matches('/').to_string()),
                    Slash::Keep => Some(value),
                }
            }
            _ => {
                let label = self.label(key);
                let message = match secret {
                    Secret::Yes => format!("{label}: the value is not an http or https URL"),
                    Secret::No => format!("{label}: \"{value}\" is not an http or https URL"),
                };
                self.errors.add(key, message);
                None
            }
        }
    }

    fn signup(&mut self) -> Option<Signup> {
        let value = self.string("signup")?;
        match value.as_str() {
            "open" => Some(Signup::Open),
            "invite_only" => Some(Signup::InviteOnly),
            _ => {
                let label = self.label("signup");
                self.errors.add(
                    "signup",
                    format!("{label}: \"{value}\" is not open or invite_only"),
                );
                None
            }
        }
    }

    fn integer(&mut self, key: &str, default: i64, range: std::ops::RangeInclusive<i64>) -> i64 {
        let value = match self.raw(key) {
            None => return default,
            Some(Raw::File(Value::Integer(value))) => *value,
            Some(Raw::Env(text)) => match text.trim().parse() {
                Ok(value) => value,
                Err(_) => {
                    let label = self.label(key);
                    self.errors
                        .add(key, format!("{label}: \"{text}\" is not a whole number"));
                    return default;
                }
            },
            Some(Raw::File(_)) => {
                self.errors
                    .add(key, format!("{key}: must be a whole number"));
                return default;
            }
        };
        if !range.contains(&value) {
            let label = self.label(key);
            self.errors.add(
                key,
                format!("{label}: must be from {} to {}", range.start(), range.end()),
            );
            return default;
        }
        value
    }

    /// Read a list of strings: a TOML array, or text with commas from the
    /// environment. Spaces at the ends of each item are removed. `None` when
    /// the setting is not set or has an error.
    fn list(&mut self, key: &str) -> Option<Vec<String>> {
        match self.raw(key)? {
            Raw::Env(text) => Some(
                text.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
            ),
            Raw::File(Value::Array(values)) => {
                let mut items = Vec::new();
                for value in values {
                    match value {
                        Value::String(s) => items.push(s.trim().to_string()),
                        _ => {
                            self.errors
                                .add(key, format!("{key}: must be a list of strings"));
                            return None;
                        }
                    }
                }
                Some(items)
            }
            Raw::File(_) => {
                self.errors
                    .add(key, format!("{key}: must be a list of strings"));
                None
            }
        }
    }

    fn trusted_proxies(&mut self) -> Vec<IpNet> {
        let items = self.list("trusted_proxies").unwrap_or_default();
        let mut networks = Vec::new();
        for item in items {
            if let Ok(network) = item.parse::<IpNet>() {
                networks.push(network);
            } else if let Ok(address) = item.parse::<IpAddr>() {
                networks.push(IpNet::from(address));
            } else {
                let label = self.label("trusted_proxies");
                self.errors.add(
                    "trusted_proxies",
                    format!(
                        "{label}: \"{item}\" is not an IP address or network such as 10.0.0.0/8"
                    ),
                );
            }
        }
        networks
    }

    /// Read `log_format`: `text` (the default) or `json`.
    fn log_format(&mut self) -> LogFormat {
        let Some(value) = self.string("log_format").filter(|v| !v.is_empty()) else {
            return LogFormat::Text;
        };
        LogFormat::parse(&value).unwrap_or_else(|| {
            let label = self.label("log_format");
            self.errors.add(
                "log_format",
                format!("{label}: must be \"text\" or \"json\""),
            );
            LogFormat::Text
        })
    }

    /// Read `metrics_listen`: the address of the metrics listener, or `None`
    /// (off). `listen` is the address of the main server (`None` when the
    /// setting is not set or has an error).
    fn metrics_listen(&mut self, listen: Option<SocketAddr>) -> Option<SocketAddr> {
        let value = self.string("metrics_listen").filter(|v| !v.is_empty())?;
        let label = self.label("metrics_listen");
        let Ok(address) = value.parse::<SocketAddr>() else {
            self.errors.add(
                "metrics_listen",
                format!("{label}: must be an address and a port, such as {EXAMPLE_METRICS_LISTEN}"),
            );
            return None;
        };
        let main = match listen {
            Some(listen) => Some(listen),
            None if self.errors.has("listen") => None,
            None => Some(DEFAULT_LISTEN.parse().expect("valid default")),
        };
        if main.is_some_and(|main| same_socket(main, address)) {
            self.errors.add(
                "metrics_listen",
                format!("{label}: must not be the address of listen"),
            );
            return None;
        }
        Some(address)
    }

    /// Read `metrics_token`, a secret: an error never shows the value.
    /// `listener` tells whether `metrics_listen` is set. An empty
    /// `CRONCHK_METRICS_LISTEN` turns the listener off: then the token is
    /// not used, and it needs no listener.
    fn metrics_token(&mut self, listener: bool) -> Option<String> {
        let token = self.string("metrics_token").filter(|v| !v.is_empty())?;
        let label = self.label("metrics_token");
        if token.chars().count() < MIN_METRICS_TOKEN_CHARS {
            self.errors.add(
                "metrics_token",
                format!("{label}: must have {MIN_METRICS_TOKEN_CHARS} characters or more"),
            );
            return None;
        }
        // A scraper sends the token in an HTTP header: other characters
        // cannot match.
        if !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            self.errors.add(
                "metrics_token",
                format!("{label}: must have only visible ASCII characters, with no spaces"),
            );
            return None;
        }
        if !listener {
            let turned_off =
                override_value(self.env, "metrics_listen").is_some_and(|value| value.is_empty());
            if !turned_off && !self.errors.has("metrics_listen") {
                self.errors
                    .add("metrics_token", format!("{label}: set metrics_listen too"));
            }
            return None;
        }
        Some(token)
    }

    /// Read `log_level`: a filter in the `RUST_LOG` syntax (default `info`).
    fn log_level(&mut self) -> String {
        let Some(value) = self.string("log_level").filter(|v| !v.is_empty()) else {
            return logs::DEFAULT_LEVEL.to_string();
        };
        logs::check_filter(&value).unwrap_or_else(|detail| {
            let label = self.label("log_level");
            self.errors.add(
                "log_level",
                format!("{label}: not a valid filter: {detail}"),
            );
            logs::DEFAULT_LEVEL.to_string()
        })
    }

    /// The providers that organizations can use. Each name must have a
    /// provider table. With no setting, each configured provider.
    fn allowed_providers(&mut self, providers: &BTreeMap<String, Table>) -> Option<Vec<String>> {
        let key = "allowed_providers";
        let items = self.list(key)?;
        let label = self.label(key);
        if items.is_empty() {
            self.errors.add(
                key,
                format!(
                    "{label}: the list is empty (remove the setting to allow each configured provider)"
                ),
            );
            return None;
        }
        let mut allowed: Vec<String> = Vec::new();
        let mut valid = true;
        for item in items {
            if !cronchk_providers::KINDS.contains(&item.as_str()) {
                self.errors.add(
                    key,
                    format!(
                        "{label}: \"{item}\" is not a provider (the providers are: {})",
                        cronchk_providers::KINDS.join(", ")
                    ),
                );
                valid = false;
            } else if !providers.contains_key(&item) {
                self.errors.add(
                    key,
                    format!(
                        "{label}: \"{item}\" is not configured (add a [providers.{item}] table)"
                    ),
                );
                valid = false;
            } else if !allowed.contains(&item) {
                allowed.push(item);
            }
        }
        valid.then_some(allowed)
    }

    /// The domains of email receivers, in lowercase ASCII form (an
    /// international domain in its `xn--` form). Empty: each domain.
    fn allowed_email_domains(&mut self) -> Vec<String> {
        let key = "allowed_email_domains";
        let items = self.list(key).unwrap_or_default();
        let mut domains: Vec<String> = Vec::new();
        for item in items {
            match email_domain(&item) {
                Some(domain) => {
                    if !domains.contains(&domain) {
                        domains.push(domain);
                    }
                }
                None => {
                    let label = self.label(key);
                    self.errors.add(
                        key,
                        format!("{label}: \"{item}\" is not a domain name such as example.com"),
                    );
                }
            }
        }
        domains
    }

    fn providers(&mut self) -> BTreeMap<String, Table> {
        let mut providers = BTreeMap::new();
        if override_value(self.env, "providers").is_some() {
            self.errors.add(
                "providers",
                format!("{ENV_PREFIX}PROVIDERS: providers cannot come from an environment variable. Use the config file"),
            );
        }
        match self.table.get("providers") {
            None => {}
            Some(Value::Table(tables)) => {
                for (name, value) in tables {
                    match value {
                        Value::Table(settings) => {
                            providers.insert(name.clone(), settings.clone());
                        }
                        _ => self.errors.add(
                            &format!("providers.{name}"),
                            format!("providers.{name}: must be a table"),
                        ),
                    }
                }
            }
            Some(_) => self.errors.add(
                "providers",
                "providers: must be a table of provider tables".to_string(),
            ),
        }
        providers
    }
}

/// A domain name for `allowed_email_domains`, in the form that the email
/// receiver check gives: lowercase ASCII, an international domain in its
/// `xn--` form. Each label has only letters, digits and hyphens, and the
/// name has at least two labels. `None` for other text, such as an address,
/// a wildcard or an IP address.
fn email_domain(text: &str) -> Option<String> {
    let Ok(url::Host::Domain(domain)) = url::Host::parse(text) else {
        return None;
    };
    let labels: Vec<&str> = domain.split('.').collect();
    let valid = labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    valid.then(|| domain.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const MINIMAL: &str = r#"
database_url = "postgres://cronchk@localhost/cronchk"
public_url = "https://cronchk.example.com/"
"#;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn no_env() -> impl Fn(&str) -> Option<String> {
        |_| None
    }

    /// Read `MINIMAL` plus `extra` and return the error list.
    fn errors_for(extra: &str, env: &[(&str, &str)]) -> Vec<String> {
        Config::from_toml(&format!("{MINIMAL}{extra}"), env_of(env))
            .expect_err("the config must fail")
            .errors
    }

    #[test]
    fn minimal_file_uses_the_defaults() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!(config.database_url, "postgres://cronchk@localhost/cronchk");
        assert_eq!(config.listen, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(config.public_url, "https://cronchk.example.com");
        assert_eq!(config.watchdog_url, None);
        assert_eq!(config.signup, Signup::InviteOnly);
        assert_eq!(config.rate_limit_per_second, 20);
        assert_eq!(config.check_interval, Duration::from_secs(5));
        assert!(config.trusted_proxies.is_empty());
        assert_eq!(config.allowed_providers, None);
        assert!(config.allowed_email_domains.is_empty());
        assert!(config.providers.is_empty());
    }

    #[test]
    fn file_values_are_read() {
        let text = format!(
            "{MINIMAL}{}",
            r#"
listen = "127.0.0.1:9000"
watchdog_url = "https://watchdog.example.com/api/v1/ping/ck_x"
signup = "open"
rate_limit_per_second = 50
check_interval_seconds = 2
trusted_proxies = ["10.0.0.0/8", "192.168.1.7"]

[providers.telegram]
bot_token = "123:abc"
"#
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.listen, "127.0.0.1:9000".parse().unwrap());
        assert_eq!(
            config.watchdog_url.as_deref(),
            Some("https://watchdog.example.com/api/v1/ping/ck_x")
        );
        assert_eq!(config.signup, Signup::Open);
        assert_eq!(config.rate_limit_per_second, 50);
        assert_eq!(config.check_interval, Duration::from_secs(2));
        assert_eq!(
            config.trusted_proxies,
            vec![
                "10.0.0.0/8".parse::<IpNet>().unwrap(),
                "192.168.1.7/32".parse::<IpNet>().unwrap()
            ]
        );
        assert_eq!(
            config.providers["telegram"]["bot_token"].as_str(),
            Some("123:abc")
        );
    }

    #[test]
    fn environment_overrides_the_file() {
        let text = format!("{MINIMAL}listen = \"127.0.0.1:9000\"\n");
        let env = env_of(&[
            ("CRONCHK_DATABASE_URL", "postgres://other/db"),
            ("CRONCHK_LISTEN", "127.0.0.1:7000"),
            ("CRONCHK_PUBLIC_URL", "http://localhost:7000"),
            ("CRONCHK_WATCHDOG_URL", "https://w.example.com/x"),
            ("CRONCHK_SIGNUP", "open"),
            ("CRONCHK_RATE_LIMIT_PER_SECOND", "7"),
            ("CRONCHK_CHECK_INTERVAL_SECONDS", "10"),
            ("CRONCHK_TRUSTED_PROXIES", "10.1.0.0/16, 127.0.0.1"),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.database_url, "postgres://other/db");
        assert_eq!(config.listen, "127.0.0.1:7000".parse().unwrap());
        assert_eq!(config.public_url, "http://localhost:7000");
        assert_eq!(
            config.watchdog_url.as_deref(),
            Some("https://w.example.com/x")
        );
        assert_eq!(config.signup, Signup::Open);
        assert_eq!(config.rate_limit_per_second, 7);
        assert_eq!(config.check_interval, Duration::from_secs(10));
        assert_eq!(config.trusted_proxies.len(), 2);
    }

    #[test]
    fn environment_can_give_a_required_setting() {
        let env = env_of(&[
            ("CRONCHK_DATABASE_URL", "postgres://db/cronchk"),
            ("CRONCHK_PUBLIC_URL", "https://c.example.com"),
        ]);
        let config = Config::from_toml("", env).expect("valid config");
        assert_eq!(config.database_url, "postgres://db/cronchk");
    }

    #[test]
    fn env_settings_are_resolved_at_the_top_level_and_in_providers() {
        let text = r#"
database_url_env = "DB_URL"
public_url = "https://cronchk.example.com"

[providers.telegram]
bot_token_env = "TELEGRAM_TOKEN"
channel_hint = "plain value"
"#;
        let env = env_of(&[
            ("DB_URL", "postgres://secret@db/x"),
            ("TELEGRAM_TOKEN", "1:a"),
        ]);
        let config = Config::from_toml(text, env).expect("valid config");
        assert_eq!(config.database_url, "postgres://secret@db/x");
        let telegram = &config.providers["telegram"];
        assert_eq!(telegram["bot_token"].as_str(), Some("1:a"));
        assert!(!telegram.contains_key("bot_token_env"));
        assert_eq!(telegram["channel_hint"].as_str(), Some("plain value"));
    }

    #[test]
    fn debug_output_hides_secrets() {
        let text = format!("{MINIMAL}[providers.telegram]\nbot_token = \"123:secret-token\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        let debug = format!("{config:?}");
        assert!(!debug.contains("secret-token"));
        assert!(!debug.contains("postgres://"));
        assert!(debug.contains("telegram"));
    }

    #[test]
    fn error_invalid_toml() {
        let errors = Config::from_toml("database_url = \n", no_env())
            .expect_err("must fail")
            .errors;
        assert_eq!(
            errors,
            vec![
                "the config file is not valid TOML (line 1): string values must be quoted, expected literal string"
            ]
        );
    }

    #[test]
    fn error_missing_required_settings() {
        let errors = Config::from_toml("", no_env())
            .expect_err("must fail")
            .errors;
        assert_eq!(
            errors,
            vec!["database_url: missing value", "public_url: missing value"]
        );
    }

    #[test]
    fn error_unknown_setting() {
        assert_eq!(
            errors_for("colour = \"red\"\n", &[]),
            vec!["colour: unknown setting"]
        );
    }

    #[test]
    fn error_wrong_type() {
        assert_eq!(
            errors_for("listen = 8080\n", &[]),
            vec!["listen: must be a string"]
        );
    }

    #[test]
    fn error_database_url_scheme() {
        let errors = Config::from_toml(
            "database_url = \"mysql://x/y\"\npublic_url = \"https://a.example\"\n",
            no_env(),
        )
        .expect_err("must fail")
        .errors;
        assert_eq!(
            errors,
            vec!["database_url: must be a URL such as postgres://user@host/database"]
        );
    }

    #[test]
    fn error_listen_address() {
        assert_eq!(
            errors_for("listen = \"localhost\"\n", &[]),
            vec!["listen: \"localhost\" is not an address and port such as 0.0.0.0:8080"]
        );
    }

    #[test]
    fn error_public_url() {
        let errors = Config::from_toml(
            "database_url = \"postgres://x/y\"\npublic_url = \"ftp://files.example\"\n",
            no_env(),
        )
        .expect_err("must fail")
        .errors;
        assert_eq!(
            errors,
            vec!["public_url: \"ftp://files.example\" is not an http or https URL"]
        );
    }

    #[test]
    fn error_watchdog_url_does_not_show_the_value() {
        assert_eq!(
            errors_for("watchdog_url = \"ck_secret not a url\"\n", &[]),
            vec!["watchdog_url: the value is not an http or https URL"]
        );
    }

    #[test]
    fn empty_watchdog_url_turns_the_watchdog_off() {
        let text = format!("{MINIMAL}watchdog_url = \"\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.watchdog_url, None);
    }

    #[test]
    fn api_url_defaults_to_the_public_url() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!(config.api_url, "https://cronchk.example.com");
        let text = format!("{MINIMAL}api_url = \"https://api.example.com/\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.api_url, "https://api.example.com");
        // An empty environment value clears it: the public URL again.
        let config =
            Config::from_toml(&text, env_of(&[("CRONCHK_API_URL", "")])).expect("valid config");
        assert_eq!(config.api_url, "https://cronchk.example.com");
    }

    #[test]
    fn legal_links_are_optional() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!((config.terms_url, config.privacy_url), (None, None));
        let text = format!(
            "{MINIMAL}terms_url = \"https://cronchk.example.com/terms/\"\n\
             privacy_url = \"https://cronchk.example.com/privacy/\"\n"
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(
            config.terms_url.as_deref(),
            Some("https://cronchk.example.com/terms/")
        );
        assert_eq!(
            config.privacy_url.as_deref(),
            Some("https://cronchk.example.com/privacy/")
        );
        let config =
            Config::from_toml(&text, env_of(&[("CRONCHK_TERMS_URL", "")])).expect("valid config");
        assert_eq!(config.terms_url, None);
        assert_eq!(
            errors_for("privacy_url = \"mailto:x@example.com\"\n", &[]),
            vec!["privacy_url: \"mailto:x@example.com\" is not an http or https URL"]
        );
    }

    #[test]
    fn error_signup() {
        assert_eq!(
            errors_for("signup = \"closed\"\n", &[]),
            vec!["signup: \"closed\" is not open or invite_only"]
        );
    }

    #[test]
    fn log_settings_have_defaults() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!(config.log_format, LogFormat::Text);
        assert_eq!(config.log_level, "info");
        // An empty value counts as not set.
        let text = format!("{MINIMAL}log_format = \"\"\nlog_level = \" \"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.log_format, LogFormat::Text);
        assert_eq!(config.log_level, "info");
        // Also in the environment; and spaces at the ends are removed.
        let env = env_of(&[("CRONCHK_LOG_LEVEL", " "), ("CRONCHK_LOG_FORMAT", " json ")]);
        let config = Config::from_toml(MINIMAL, env).expect("valid config");
        assert_eq!(config.log_format, LogFormat::Json);
        assert_eq!(config.log_level, "info");
    }

    #[test]
    fn log_settings_are_read_from_the_file_and_the_environment() {
        let text =
            format!("{MINIMAL}log_format = \"json\"\nlog_level = \" warn , security=info \"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.log_format, LogFormat::Json);
        // The spaces around each part are removed.
        assert_eq!(config.log_level, "warn,security=info");
        let env = env_of(&[
            ("CRONCHK_LOG_FORMAT", "text"),
            ("CRONCHK_LOG_LEVEL", "debug,sqlx=warn"),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.log_format, LogFormat::Text);
        assert_eq!(config.log_level, "debug,sqlx=warn");
        let text = format!("{MINIMAL}log_level_env = \"LEVEL\"\n");
        let config = Config::from_toml(&text, env_of(&[("LEVEL", "error")])).expect("valid config");
        assert_eq!(config.log_level, "error");
    }

    #[test]
    fn error_log_format() {
        assert_eq!(
            errors_for("log_format = \"xml\"\n", &[]),
            vec!["log_format: must be \"text\" or \"json\""]
        );
        assert_eq!(
            errors_for("", &[("CRONCHK_LOG_FORMAT", "JSON")]),
            vec!["log_format (from CRONCHK_LOG_FORMAT): must be \"text\" or \"json\""]
        );
        assert_eq!(
            errors_for("log_format = 1\n", &[]),
            vec!["log_format: must be a string"]
        );
    }

    #[test]
    fn error_log_level() {
        assert_eq!(
            errors_for("log_level = \"info,cronchk=loud\"\n", &[]),
            vec![
                "log_level: not a valid filter: error parsing level filter: expected one of \
                 \"off\", \"error\", \"warn\", \"info\", \"debug\", \"trace\", or a number 0-5"
            ]
        );
        assert_eq!(
            errors_for("", &[("CRONCHK_LOG_LEVEL", "cronchk[{")]),
            vec![
                "log_level (from CRONCHK_LOG_LEVEL): not a valid filter: invalid filter directive"
            ]
        );
        assert_eq!(
            errors_for("log_level = 3\n", &[]),
            vec!["log_level: must be a string"]
        );
        // Only commas: the parser accepts it, but it turns off all lines.
        assert_eq!(
            errors_for("log_level = \" , \"\n", &[]),
            vec!["log_level: not a valid filter: the filter is empty"]
        );
    }

    #[test]
    fn debug_output_shows_the_log_settings() {
        let text = format!("{MINIMAL}log_format = \"json\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        let debug = format!("{config:?}");
        assert!(debug.contains("log_format: Json"), "{debug}");
        assert!(debug.contains("log_level: \"info\""), "{debug}");
    }

    const METRICS_TOKEN: &str = "metrics-token-0123456789-abcdefghij";

    #[test]
    fn metrics_settings_are_off_by_default() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!(config.metrics_listen, None);
        assert_eq!(config.metrics_token, None);
        // An empty value counts as not set.
        let text = format!("{MINIMAL}metrics_listen = \"\"\nmetrics_token = \" \"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.metrics_listen, None);
        assert_eq!(config.metrics_token, None);
    }

    #[test]
    fn metrics_settings_are_read_from_the_file_and_the_environment() {
        let text = format!(
            "{MINIMAL}metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{METRICS_TOKEN}\"\n"
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(
            config.metrics_listen,
            Some("127.0.0.1:9464".parse().unwrap())
        );
        assert_eq!(config.metrics_token.as_deref(), Some(METRICS_TOKEN));
        let env = env_of(&[
            ("CRONCHK_METRICS_LISTEN", "0.0.0.0:9500"),
            ("CRONCHK_METRICS_TOKEN", &METRICS_TOKEN.to_uppercase()),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.metrics_listen, Some("0.0.0.0:9500".parse().unwrap()));
        assert_eq!(
            config.metrics_token.as_deref(),
            Some(METRICS_TOKEN.to_uppercase().as_str())
        );
        let text = format!(
            "{MINIMAL}metrics_listen = \"[::1]:9464\"\nmetrics_token_env = \"SCRAPE_TOKEN\"\n"
        );
        let config = Config::from_toml(&text, env_of(&[("SCRAPE_TOKEN", METRICS_TOKEN)]))
            .expect("valid config");
        assert_eq!(config.metrics_token.as_deref(), Some(METRICS_TOKEN));
        // An empty override turns the listener and the token off.
        let text = format!(
            "{MINIMAL}metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{METRICS_TOKEN}\"\n"
        );
        let env = env_of(&[
            ("CRONCHK_METRICS_LISTEN", ""),
            ("CRONCHK_METRICS_TOKEN", ""),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.metrics_listen, None);
        assert_eq!(config.metrics_token, None);
        // An empty CRONCHK_METRICS_LISTEN alone turns the metrics off: the
        // token of the file is not used, and it is not an error.
        let env = env_of(&[("CRONCHK_METRICS_LISTEN", " ")]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.metrics_listen, None);
        assert_eq!(config.metrics_token, None);
    }

    #[test]
    fn error_metrics_listen() {
        assert_eq!(
            errors_for("metrics_listen = \"localhost\"\n", &[]),
            vec!["metrics_listen: must be an address and a port, such as 127.0.0.1:9464"]
        );
        assert_eq!(
            errors_for("", &[("CRONCHK_METRICS_LISTEN", "9464")]),
            vec![
                "metrics_listen (from CRONCHK_METRICS_LISTEN): must be an address and a port, \
                 such as 127.0.0.1:9464"
            ]
        );
        assert_eq!(
            errors_for("metrics_listen = 9464\n", &[]),
            vec!["metrics_listen: must be a string"]
        );
        // The default listen address is 0.0.0.0:8080.
        for metrics_listen in ["0.0.0.0:8080", "127.0.0.1:8080"] {
            assert_eq!(
                errors_for(&format!("metrics_listen = \"{metrics_listen}\"\n"), &[]),
                vec!["metrics_listen: must not be the address of listen"]
            );
        }
        assert_eq!(
            errors_for(
                "listen = \"127.0.0.1:9000\"\nmetrics_listen = \"0.0.0.0:9000\"\n",
                &[]
            ),
            vec!["metrics_listen: must not be the address of listen"]
        );
        // `::` takes each address of its port; `0.0.0.0` only the IPv4 ones.
        assert_eq!(
            errors_for(
                "listen = \"[::]:9000\"\nmetrics_listen = \"127.0.0.1:9000\"\n",
                &[]
            ),
            vec!["metrics_listen: must not be the address of listen"]
        );
        let text = format!("{MINIMAL}metrics_listen = \"[::1]:8080\"\n");
        assert!(Config::from_toml(&text, no_env()).is_ok());
        // Another port, or another address of the same port, is valid.
        let text =
            format!("{MINIMAL}listen = \"127.0.0.1:9000\"\nmetrics_listen = \"10.0.0.5:9000\"\n");
        assert!(Config::from_toml(&text, no_env()).is_ok());
    }

    #[test]
    fn error_metrics_token_does_not_show_the_value() {
        let short = "short-secret-token";
        let errors = errors_for(
            &format!("metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{short}\"\n"),
            &[],
        );
        assert_eq!(
            errors,
            vec!["metrics_token: must have 32 characters or more"]
        );
        assert_eq!(
            errors_for(
                "metrics_listen = \"127.0.0.1:9464\"\n",
                &[("CRONCHK_METRICS_TOKEN", short)]
            ),
            vec!["metrics_token (from CRONCHK_METRICS_TOKEN): must have 32 characters or more"]
        );
        assert_eq!(
            errors_for(&format!("metrics_token = \"{METRICS_TOKEN}\"\n"), &[]),
            vec!["metrics_token: set metrics_listen too"]
        );
        // A metrics_listen error does not add a second error for the token.
        assert_eq!(
            errors_for(
                &format!("metrics_listen = \"x\"\nmetrics_token = \"{METRICS_TOKEN}\"\n"),
                &[]
            ),
            vec!["metrics_listen: must be an address and a port, such as 127.0.0.1:9464"]
        );
        assert_eq!(
            errors_for("metrics_token = 42\n", &[]),
            vec!["metrics_token: must be a string"]
        );
        for token in [
            format!("{METRICS_TOKEN} with spaces"),
            format!("{METRICS_TOKEN}é"),
        ] {
            assert_eq!(
                errors_for(
                    &format!("metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{token}\"\n"),
                    &[]
                ),
                vec!["metrics_token: must have only visible ASCII characters, with no spaces"]
            );
        }
    }

    #[test]
    fn debug_output_hides_the_metrics_token() {
        let text = format!(
            "{MINIMAL}metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{METRICS_TOKEN}\"\n"
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        let debug = format!("{config:?}");
        assert!(!debug.contains(METRICS_TOKEN), "{debug}");
        assert!(debug.contains("127.0.0.1:9464"), "{debug}");
    }

    #[test]
    fn error_rate_limit_range() {
        assert_eq!(
            errors_for("rate_limit_per_second = 0\n", &[]),
            vec!["rate_limit_per_second: must be from 1 to 10000"]
        );
    }

    #[test]
    fn error_check_interval_range() {
        assert_eq!(
            errors_for("check_interval_seconds = 30\n", &[]),
            vec!["check_interval_seconds: must be from 1 to 10"]
        );
    }

    #[test]
    fn error_integer_type_in_file() {
        assert_eq!(
            errors_for("check_interval_seconds = \"5\"\n", &[]),
            vec!["check_interval_seconds: must be a whole number"]
        );
    }

    #[test]
    fn error_integer_from_environment() {
        assert_eq!(
            errors_for("", &[("CRONCHK_RATE_LIMIT_PER_SECOND", "fast")]),
            vec![
                "rate_limit_per_second (from CRONCHK_RATE_LIMIT_PER_SECOND): \"fast\" is not a whole number"
            ]
        );
    }

    #[test]
    fn error_trusted_proxy() {
        assert_eq!(
            errors_for("trusted_proxies = [\"10.0.0.0/8\", \"proxy.local\"]\n", &[]),
            vec![
                "trusted_proxies: \"proxy.local\" is not an IP address or network such as 10.0.0.0/8"
            ]
        );
    }

    #[test]
    fn error_trusted_proxies_type() {
        assert_eq!(
            errors_for("trusted_proxies = \"10.0.0.0/8\"\n", &[]),
            vec!["trusted_proxies: must be a list of strings"]
        );
    }

    #[test]
    fn error_env_variable_not_set() {
        assert_eq!(
            errors_for(
                "[providers.telegram]\nbot_token_env = \"TELEGRAM_TOKEN\"\n",
                &[]
            ),
            vec![
                "providers.telegram.bot_token_env: the environment variable TELEGRAM_TOKEN is not set"
            ]
        );
    }

    #[test]
    fn error_env_variable_empty() {
        assert_eq!(
            errors_for(
                "[providers.telegram]\nbot_token_env = \"TELEGRAM_TOKEN\"\n",
                &[("TELEGRAM_TOKEN", "")]
            ),
            vec![
                "providers.telegram.bot_token_env: the environment variable TELEGRAM_TOKEN is not set"
            ]
        );
    }

    #[test]
    fn error_value_and_env_setting_together() {
        assert_eq!(
            errors_for(
                "[providers.telegram]\nbot_token = \"a\"\nbot_token_env = \"TELEGRAM_TOKEN\"\n",
                &[("TELEGRAM_TOKEN", "b")]
            ),
            vec!["providers.telegram.bot_token: set bot_token or bot_token_env, not both"]
        );
    }

    #[test]
    fn error_env_setting_type() {
        assert_eq!(
            errors_for("[providers.telegram]\nbot_token_env = 5\n", &[]),
            vec!["providers.telegram.bot_token_env: must be the name of an environment variable"]
        );
    }

    #[test]
    fn error_provider_not_a_table() {
        assert_eq!(
            errors_for("[providers]\ntelegram = \"yes\"\n", &[]),
            vec!["providers.telegram: must be a table"]
        );
    }

    #[test]
    fn error_providers_not_a_table() {
        assert_eq!(
            errors_for("providers = \"slack\"\n", &[]),
            vec!["providers: must be a table of provider tables"]
        );
    }

    #[test]
    fn all_errors_are_reported_together() {
        let errors = errors_for("signup = \"x\"\ncheck_interval_seconds = 0\n", &[]);
        assert_eq!(
            errors,
            vec![
                "signup: \"x\" is not open or invite_only",
                "check_interval_seconds: must be from 1 to 10"
            ]
        );
    }

    #[test]
    fn override_replaces_an_env_setting() {
        let text = "database_url_env = \"PROD_DB\"\npublic_url = \"https://c.example.com\"\n";
        let env = env_of(&[("CRONCHK_DATABASE_URL", "postgres://localhost/dev")]);
        let config = Config::from_toml(text, env).expect("valid config");
        assert_eq!(config.database_url, "postgres://localhost/dev");
    }

    #[test]
    fn missing_env_variable_gives_one_error_only() {
        let errors = Config::from_toml(
            "database_url = \"postgres://x/y\"\npublic_url_env = \"PUB\"\n",
            no_env(),
        )
        .expect_err("must fail")
        .errors;
        assert_eq!(
            errors,
            vec!["public_url_env: the environment variable PUB is not set"]
        );
    }

    #[test]
    fn similar_unknown_setting_does_not_hide_a_missing_one() {
        let errors = Config::from_toml(
            "database_urls = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n",
            no_env(),
        )
        .expect_err("must fail")
        .errors;
        assert_eq!(
            errors,
            vec![
                "database_urls: unknown setting",
                "database_url: missing value"
            ]
        );
    }

    #[test]
    fn unknown_env_setting_is_reported_as_written() {
        assert_eq!(
            errors_for("databse_url_env = \"DB\"\n", &[("DB", "postgres://x/y")]),
            vec!["databse_url_env: unknown setting"]
        );
    }

    #[test]
    fn error_bare_env_key_in_a_provider_table() {
        assert_eq!(
            errors_for("[providers.telegram]\n_env = \"X\"\n", &[("X", "value")]),
            vec!["providers.telegram._env: write the setting name before _env"]
        );
    }

    #[test]
    fn empty_override_is_ignored_for_a_required_setting() {
        let text = format!("{MINIMAL}listen = \"127.0.0.1:9000\"\n");
        let env = env_of(&[("CRONCHK_LISTEN", ""), ("CRONCHK_PUBLIC_URL", " ")]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.listen, "127.0.0.1:9000".parse().unwrap());
        assert_eq!(config.public_url, "https://cronchk.example.com");
    }

    #[test]
    fn empty_override_clears_an_optional_setting() {
        let text = format!(
            "{MINIMAL}watchdog_url = \"https://w.example.com/x\"\ntrusted_proxies = [\"10.0.0.0/8\"]\n"
        );
        let env = env_of(&[
            ("CRONCHK_WATCHDOG_URL", ""),
            ("CRONCHK_TRUSTED_PROXIES", "  "),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.watchdog_url, None);
        assert!(config.trusted_proxies.is_empty());
    }

    #[test]
    fn override_values_are_trimmed() {
        let env = env_of(&[("CRONCHK_SIGNUP", "open \n")]);
        let config = Config::from_toml(MINIMAL, env).expect("valid config");
        assert_eq!(config.signup, Signup::Open);
    }

    #[test]
    fn debug_output_hides_the_watchdog_url() {
        let text =
            format!("{MINIMAL}watchdog_url = \"https://w.example.com/api/v1/ping/ck_secret\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert!(!format!("{config:?}").contains("ck_secret"));
    }

    #[test]
    fn env_settings_work_for_numbers_and_lists() {
        let text = format!(
            "{MINIMAL}rate_limit_per_second_env = \"RATE\"\ncheck_interval_seconds_env = \"INTERVAL\"\ntrusted_proxies_env = \"PROXIES\"\n"
        );
        let env = env_of(&[
            ("RATE", "50"),
            ("INTERVAL", "3"),
            ("PROXIES", "10.0.0.0/8, 127.0.0.1"),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.rate_limit_per_second, 50);
        assert_eq!(config.check_interval, Duration::from_secs(3));
        assert_eq!(config.trusted_proxies.len(), 2);
    }

    #[test]
    fn spaces_around_urls_are_removed() {
        let text =
            "database_url = \" postgres://x/y \"\npublic_url = \"https://c.example.com/ \"\n";
        let config = Config::from_toml(text, no_env()).expect("valid config");
        assert_eq!(config.database_url, "postgres://x/y");
        assert_eq!(config.public_url, "https://c.example.com");
    }

    #[test]
    fn env_settings_are_resolved_in_arrays_of_tables() {
        let text = format!("{MINIMAL}[[providers.email.accounts]]\npassword_env = \"SMTP_PW\"\n");
        let config =
            Config::from_toml(&text, env_of(&[("SMTP_PW", "secret")])).expect("valid config");
        let accounts = config.providers["email"]["accounts"]
            .as_array()
            .expect("array");
        let account = accounts[0].as_table().expect("table");
        assert_eq!(account["password"].as_str(), Some("secret"));
        assert!(!account.contains_key("password_env"));
    }

    #[test]
    fn error_env_variable_in_an_array_of_tables() {
        assert_eq!(
            errors_for(
                "[[providers.email.accounts]]\npassword_env = \"SMTP_PW\"\n",
                &[]
            ),
            vec![
                "providers.email.accounts[0].password_env: the environment variable SMTP_PW is not set"
            ]
        );
    }

    #[test]
    fn error_value_and_env_setting_together_with_an_override() {
        let text = "database_url = \"postgres://a/b\"\ndatabase_url_env = \"X\"\npublic_url = \"https://c.example.com\"\n";
        let errors = Config::from_toml(text, env_of(&[("CRONCHK_DATABASE_URL", "postgres://c/d")]))
            .expect_err("must fail")
            .errors;
        assert_eq!(
            errors,
            vec!["database_url: set database_url or database_url_env, not both"]
        );
    }

    #[test]
    fn error_providers_from_an_env_variable() {
        assert_eq!(
            errors_for("providers_env = \"P\"\n", &[("P", "x")]),
            vec!["providers_env: providers cannot come from an environment variable"]
        );
    }

    #[test]
    fn database_url_with_no_host_is_valid() {
        let text =
            "database_url = \"postgres:///cronchk\"\npublic_url = \"https://c.example.com\"\n";
        let config = Config::from_toml(text, no_env()).expect("valid config");
        assert_eq!(config.database_url, "postgres:///cronchk");
    }

    #[test]
    fn error_database_url_that_sqlx_refuses() {
        let errors = Config::from_toml(
            "database_url = \"postgres://x/y?sslmode=sometimes\"\npublic_url = \"https://c.example.com\"\n",
            no_env(),
        )
        .expect_err("must fail")
        .errors;
        assert_eq!(
            errors,
            vec!["database_url: must be a URL such as postgres://user@host/database"]
        );
    }

    #[test]
    fn error_trusted_proxies_item_type() {
        assert_eq!(
            errors_for("trusted_proxies = [\"10.0.0.0/8\", 5]\n", &[]),
            vec!["trusted_proxies: must be a list of strings"]
        );
    }

    #[test]
    fn error_cannot_read_a_given_file() {
        let errors = Config::load(Some(Path::new("/no/such/dir/cronchk.toml")))
            .expect_err("must fail")
            .errors;
        assert_eq!(
            errors,
            vec![
                "cannot read the config file /no/such/dir/cronchk.toml: No such file or directory (os error 2)"
            ]
        );
    }

    #[test]
    fn database_url_with_a_unix_socket_is_valid() {
        let text = "database_url = \"postgres:///cronchk?host=/var/run/postgresql\"\npublic_url = \"https://c.example.com\"\n";
        let config = Config::from_toml(text, no_env()).expect("valid config");
        assert_eq!(
            config.database_url,
            "postgres:///cronchk?host=/var/run/postgresql"
        );
    }

    #[test]
    fn spaces_around_trusted_proxies_and_variable_names_are_removed() {
        let text = format!(
            "{MINIMAL}trusted_proxies = [\" 10.0.0.0/8 \"]\nwatchdog_url_env = \" WATCHDOG \"\n"
        );
        let config = Config::from_toml(&text, env_of(&[("WATCHDOG", "https://w.example.com/x")]))
            .expect("valid config");
        assert_eq!(config.trusted_proxies.len(), 1);
        assert_eq!(
            config.watchdog_url.as_deref(),
            Some("https://w.example.com/x")
        );
    }

    #[test]
    fn provider_name_can_end_in_env() {
        let text = format!("{MINIMAL}[providers.my_env]\nbot_token = \"x\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.providers["my_env"]["bot_token"].as_str(), Some("x"));
    }

    #[test]
    fn error_providers_from_the_environment() {
        assert_eq!(
            errors_for("", &[("CRONCHK_PROVIDERS", "slack")]),
            vec![
                "CRONCHK_PROVIDERS: providers cannot come from an environment variable. Use the config file"
            ]
        );
    }

    #[test]
    fn watchdog_url_keeps_its_slash() {
        let text = format!("{MINIMAL}watchdog_url = \"https://hc.example.com/ping/abc/\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(
            config.watchdog_url.as_deref(),
            Some("https://hc.example.com/ping/abc/")
        );
    }

    #[test]
    fn error_names_the_variable_of_an_env_setting() {
        assert_eq!(
            errors_for("listen_env = \"LISTEN\"\n", &[("LISTEN", "localhost")]),
            vec![
                "listen (from LISTEN): \"localhost\" is not an address and port such as 0.0.0.0:8080"
            ]
        );
    }

    #[test]
    fn error_empty_variable_name() {
        assert_eq!(
            errors_for("[providers.telegram]\nbot_token_env = \" \"\n", &[]),
            vec!["providers.telegram.bot_token_env: must be the name of an environment variable"]
        );
    }

    /// Two provider tables for the tests of `allowed_providers`.
    const TWO_PROVIDERS: &str = "[providers.telegram]\nbot_token = \"1:a\"\n\
         [providers.email]\nsmtp_host = \"localhost\"\ntls = \"none\"\n\
         from = \"cronchk <cronchk@example.com>\"\n";

    #[test]
    fn allowed_providers_and_email_domains_are_read() {
        let text = format!(
            "{MINIMAL}allowed_providers = [\" email \", \"email\"]\n\
             allowed_email_domains = [\"Example.COM\", \"bücher.de\", \"example.com\"]\n\
             {TWO_PROVIDERS}"
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(config.allowed_providers, Some(vec!["email".to_string()]));
        assert_eq!(
            config.allowed_email_domains,
            vec!["example.com".to_string(), "xn--bcher-kva.de".to_string()]
        );
        let debug = format!("{config:?}");
        assert!(
            debug.contains("allowed_providers: Some([\"email\"])"),
            "{debug}"
        );
    }

    #[test]
    fn allowed_lists_come_from_the_environment() {
        let text = format!("{MINIMAL}allowed_email_domains = [\"example.com\"]\n{TWO_PROVIDERS}");
        let env = env_of(&[
            ("CRONCHK_ALLOWED_PROVIDERS", "telegram, email"),
            (
                "CRONCHK_ALLOWED_EMAIL_DOMAINS",
                "a.example.org, b.example.org",
            ),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(
            config.allowed_providers,
            Some(vec!["telegram".to_string(), "email".to_string()])
        );
        assert_eq!(
            config.allowed_email_domains,
            vec!["a.example.org".to_string(), "b.example.org".to_string()]
        );
        // An empty value clears the domains (each domain is allowed). For
        // the providers, an empty value has no effect.
        let env = env_of(&[
            ("CRONCHK_ALLOWED_PROVIDERS", ""),
            ("CRONCHK_ALLOWED_EMAIL_DOMAINS", " "),
        ]);
        let text = format!(
            "{MINIMAL}allowed_providers = [\"telegram\"]\n\
             allowed_email_domains = [\"example.com\"]\n{TWO_PROVIDERS}"
        );
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(config.allowed_providers, Some(vec!["telegram".to_string()]));
        assert!(config.allowed_email_domains.is_empty());
    }

    #[test]
    fn an_empty_domain_list_allows_each_domain() {
        let text = format!("{MINIMAL}allowed_email_domains = []\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert!(config.allowed_email_domains.is_empty());
    }

    #[test]
    fn error_allowed_provider_that_is_not_configured() {
        assert_eq!(
            errors_for(
                "allowed_providers = [\"telegram\", \"email\"]\n[providers.telegram]\nbot_token = \"1:a\"\n",
                &[]
            ),
            vec!["allowed_providers: \"email\" is not configured (add a [providers.email] table)"]
        );
    }

    #[test]
    fn error_allowed_provider_that_does_not_exist() {
        assert_eq!(
            errors_for("", &[("CRONCHK_ALLOWED_PROVIDERS", "sms")]),
            vec![format!(
                "allowed_providers (from CRONCHK_ALLOWED_PROVIDERS): \"sms\" is not a provider (the providers are: {})",
                cronchk_providers::KINDS.join(", ")
            )]
        );
    }

    #[test]
    fn error_empty_allowed_providers() {
        assert_eq!(
            errors_for("allowed_providers = []\n", &[]),
            vec![
                "allowed_providers: the list is empty (remove the setting to allow each configured provider)"
            ]
        );
    }

    #[test]
    fn error_allowed_providers_type() {
        assert_eq!(
            errors_for("allowed_providers = \"telegram\"\n", &[]),
            vec!["allowed_providers: must be a list of strings"]
        );
        assert_eq!(
            errors_for("allowed_email_domains = [\"example.com\", 1]\n", &[]),
            vec!["allowed_email_domains: must be a list of strings"]
        );
    }

    #[test]
    fn error_allowed_email_domain() {
        for bad in [
            "*.example.com",
            "@example.com",
            "ops@example.com",
            "localhost",
            "192.168.1.1",
            "example.com.",
            "-example.com",
            "exa_mple.com",
            "",
        ] {
            assert_eq!(
                errors_for(&format!("allowed_email_domains = [\"{bad}\"]\n"), &[]),
                vec![format!(
                    "allowed_email_domains: \"{bad}\" is not a domain name such as example.com"
                )],
                "{bad}"
            );
        }
        assert_eq!(
            errors_for(
                "",
                &[(
                    "CRONCHK_ALLOWED_EMAIL_DOMAINS",
                    "example.com, *.example.org"
                )]
            ),
            vec![
                "allowed_email_domains (from CRONCHK_ALLOWED_EMAIL_DOMAINS): \"*.example.org\" is not a domain name such as example.com"
            ]
        );
    }

    #[test]
    fn limits_and_retention_have_defaults() {
        let config = Config::from_toml(MINIMAL, no_env()).expect("valid config");
        assert_eq!(
            config.limits,
            Limits {
                jobs_per_organization: 1_000,
                open_runs_per_job: 100,
                channels_per_organization: 50,
                deliveries_per_organization_per_day: 5_000,
            }
        );
        assert_eq!(config.limits, Limits::default());
        assert_eq!(config.retention_days, 90);
    }

    #[test]
    fn limits_and_retention_are_read_from_the_file_and_the_environment() {
        let text = format!(
            "{MINIMAL}max_jobs_per_organization = 10\nmax_open_runs_per_job = 3\n\
             max_channels_per_organization = 4\n\
             max_deliveries_per_organization_per_day = 500\nretention_days = 30\n"
        );
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(
            config.limits,
            Limits {
                jobs_per_organization: 10,
                open_runs_per_job: 3,
                channels_per_organization: 4,
                deliveries_per_organization_per_day: 500,
            }
        );
        assert_eq!(config.retention_days, 30);
        let env = env_of(&[
            ("CRONCHK_MAX_JOBS_PER_ORGANIZATION", "100000"),
            ("CRONCHK_MAX_OPEN_RUNS_PER_JOB", "10000"),
            ("CRONCHK_MAX_CHANNELS_PER_ORGANIZATION", " 1000 "),
            ("CRONCHK_MAX_DELIVERIES_PER_ORGANIZATION_PER_DAY", "100000"),
            ("CRONCHK_RETENTION_DAYS", "3650"),
        ]);
        let config = Config::from_toml(&text, env).expect("valid config");
        assert_eq!(
            config.limits,
            Limits {
                jobs_per_organization: 100_000,
                open_runs_per_job: 10_000,
                channels_per_organization: 1_000,
                deliveries_per_organization_per_day: 100_000,
            }
        );
        assert_eq!(config.retention_days, 3_650);
        let text = format!("{MINIMAL}retention_days_env = \"DAYS\"\n");
        let config = Config::from_toml(&text, env_of(&[("DAYS", "1")])).expect("valid config");
        assert_eq!(config.retention_days, 1);
        let debug = format!("{config:?}");
        assert!(debug.contains("jobs_per_organization: 1000"), "{debug}");
        assert!(debug.contains("retention_days: 1"), "{debug}");
    }

    #[test]
    fn provider_check_interval_minutes() {
        let config = Config::from_toml(MINIMAL, |_| None).expect("valid");
        assert_eq!(config.provider_check_interval, Duration::from_secs(3600));
        let config = Config::from_toml(
            &format!("{MINIMAL}provider_check_interval_minutes = 5\n"),
            |_| None,
        )
        .expect("valid");
        assert_eq!(config.provider_check_interval, Duration::from_secs(300));
        for (text, error) in [
            (
                "provider_check_interval_minutes = 0\n",
                "provider_check_interval_minutes: must be from 1 to 10080",
            ),
            (
                "provider_check_interval_minutes = 10081\n",
                "provider_check_interval_minutes: must be from 1 to 10080",
            ),
            (
                "provider_check_interval_minutes = \"60\"\n",
                "provider_check_interval_minutes: must be a whole number",
            ),
        ] {
            assert_eq!(errors_for(text, &[]), vec![error], "{text}");
        }
    }

    #[test]
    fn error_limits_and_retention_ranges() {
        assert_eq!(
            errors_for(
                "max_jobs_per_organization = 0\nmax_open_runs_per_job = 10001\n\
                 max_channels_per_organization = -1\n\
                 max_deliveries_per_organization_per_day = 100001\nretention_days = 0\n",
                &[]
            ),
            vec![
                "max_jobs_per_organization: must be from 1 to 100000",
                "max_open_runs_per_job: must be from 1 to 10000",
                "max_channels_per_organization: must be from 1 to 1000",
                "max_deliveries_per_organization_per_day: must be from 1 to 100000",
                "retention_days: must be from 1 to 3650",
            ]
        );
        assert_eq!(
            errors_for(
                "max_jobs_per_organization = 100001\nretention_days = 3651\n",
                &[]
            ),
            vec![
                "max_jobs_per_organization: must be from 1 to 100000",
                "retention_days: must be from 1 to 3650",
            ]
        );
    }

    #[test]
    fn error_limits_and_retention_types() {
        assert_eq!(
            errors_for(
                "max_jobs_per_organization = \"10\"\nmax_open_runs_per_job = 1.5\n\
                 max_channels_per_organization = true\n\
                 max_deliveries_per_organization_per_day = [1]\nretention_days = \"90\"\n",
                &[]
            ),
            vec![
                "max_jobs_per_organization: must be a whole number",
                "max_open_runs_per_job: must be a whole number",
                "max_channels_per_organization: must be a whole number",
                "max_deliveries_per_organization_per_day: must be a whole number",
                "retention_days: must be a whole number",
            ]
        );
        assert_eq!(
            errors_for(
                "",
                &[
                    ("CRONCHK_RETENTION_DAYS", "90d"),
                    ("CRONCHK_MAX_CHANNELS_PER_ORGANIZATION", "0"),
                ]
            ),
            vec![
                "max_channels_per_organization (from CRONCHK_MAX_CHANNELS_PER_ORGANIZATION): must be from 1 to 1000",
                "retention_days (from CRONCHK_RETENTION_DAYS): \"90d\" is not a whole number",
            ]
        );
    }

    #[test]
    fn table_whose_name_ends_in_env_is_kept() {
        let text = format!("{MINIMAL}[providers.x.prod_env]\ntoken = \"a\"\n");
        let config = Config::from_toml(&text, no_env()).expect("valid config");
        assert_eq!(
            config.providers["x"]["prod_env"]["token"].as_str(),
            Some("a")
        );
    }
}
