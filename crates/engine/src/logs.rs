//! The log output: the format (text or JSON), the filter, and the `starting`
//! line.
//!
//! The rules for each log line (docs/proposals/observability.md, section
//! 3.4): log ids, never secrets and never user text. A line never has a
//! password, a token, an API key, a session, an invitation token, an email
//! address, a receiver, ping content (job name, `run_id`, message, metadata,
//! host, tags), an organization name or slug, or a URL path. Error texts
//! from a provider go through `security::redact` or
//! `security::redact_receiver` first.

use sqlx::postgres::PgConnectOptions;
use tracing::Subscriber;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;
use url::Url;

use crate::config::{Config, Signup};

/// The filter when the config has no `log_level`.
pub const DEFAULT_LEVEL: &str = "info";

/// The environment variable that overrides `log_level`.
pub const RUST_LOG: &str = "RUST_LOG";

/// The format of the log lines on stderr.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogFormat {
    /// Text for a person. Colors only on a terminal.
    Text,
    /// One JSON object on each line, for a log platform.
    Json,
}

impl LogFormat {
    /// Read a format name: `text` or `json`.
    pub fn parse(name: &str) -> Option<LogFormat> {
        match name {
            "text" => Some(LogFormat::Text),
            "json" => Some(LogFormat::Json),
            _ => None,
        }
    }

    /// The name of the format, as in the config.
    pub fn as_str(self) -> &'static str {
        match self {
            LogFormat::Text => "text",
            LogFormat::Json => "json",
        }
    }
}

/// Check a filter in the `RUST_LOG` syntax, such as `warn,security=info`.
/// Return the filter with no spaces around its parts, or the error text of
/// the parser.
pub fn check_filter(filter: &str) -> Result<String, String> {
    let filter = normalize(filter);
    // The parser accepts an empty filter, which turns off all log lines.
    if filter.is_empty() {
        return Err("the filter is empty".to_string());
    }
    EnvFilter::builder()
        .parse(&filter)
        .map(|_| filter)
        .map_err(|error| error.to_string())
}

/// Remove the spaces around each part of a filter, and the empty parts.
fn normalize(filter: &str) -> String {
    filter
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// The active log filter and where it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filter {
    /// The filter text.
    pub text: String,
    /// True when `RUST_LOG` gives the filter. Else `log_level` gives it.
    pub from_rust_log: bool,
    /// The parser error of a `RUST_LOG` value that is not a valid filter.
    /// Then the engine uses `log_level`.
    pub rust_log_error: Option<String>,
}

impl Filter {
    /// Choose the filter: `RUST_LOG` wins when it is set and valid. Else use
    /// `log_level`, which the config check accepted.
    pub fn choose(log_level: &str, rust_log: Option<&str>) -> Filter {
        let mut rust_log_error = None;
        if let Some(value) = rust_log.filter(|value| !value.trim().is_empty()) {
            match check_filter(value) {
                Ok(text) => {
                    return Filter {
                        text,
                        from_rust_log: true,
                        rust_log_error: None,
                    };
                }
                Err(error) => rust_log_error = Some(error),
            }
        }
        Filter {
            text: log_level.to_string(),
            from_rust_log: false,
            rust_log_error,
        }
    }

    /// The name of the source of the filter, for the `starting` line.
    pub fn source(&self) -> &'static str {
        if self.from_rust_log {
            RUST_LOG
        } else {
            "log_level"
        }
    }

    /// The filter for the subscriber. A text that the parser refuses (only
    /// possible for a value that `choose` did not get) gives `info`.
    pub fn env_filter(&self) -> EnvFilter {
        EnvFilter::builder()
            .parse(&self.text)
            .unwrap_or_else(|_| EnvFilter::new(DEFAULT_LEVEL))
    }
}

/// Build the log subscriber. `writer` gets the lines; `ansi` turns on colors
/// (text only).
///
/// JSON: one object on each line, with `timestamp` (RFC 3339, UTC), `level`,
/// `target`, `message` and the event fields at the top level, and the current
/// span in `span` (its `name` and its fields). No span list, no colors.
pub fn subscriber<W>(
    format: LogFormat,
    filter: EnvFilter,
    writer: W,
    ansi: bool,
) -> Box<dyn Subscriber + Send + Sync>
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer);
    match format {
        LogFormat::Text => Box::new(builder.with_ansi(ansi).finish()),
        LogFormat::Json => Box::new(
            builder
                .json()
                .flatten_event(true)
                .with_current_span(true)
                .with_span_list(false)
                .with_ansi(false)
                .finish(),
        ),
    }
}

/// Start the log output of the process on stderr, with `format` and the
/// filter (`RUST_LOG`, else `log_level`). Call it once, after the config
/// loads: a config error before this point goes to stderr as plain text.
/// Return the active filter, for the `starting` line.
pub fn init(format: LogFormat, log_level: &str) -> Filter {
    use std::io::IsTerminal;
    use tracing_subscriber::util::SubscriberInitExt;

    let rust_log = std::env::var(RUST_LOG);
    let mut filter = Filter::choose(log_level, rust_log.as_deref().ok());
    if let Err(std::env::VarError::NotUnicode(_)) = rust_log {
        filter.rust_log_error = Some("the value is not valid UTF-8".to_string());
    }
    let ansi = format == LogFormat::Text && std::io::stderr().is_terminal();
    // `try_init` also sends the records of the `log` crate (reqwest,
    // rustls) to this subscriber. It fails when a subscriber or a `log`
    // logger is set already: then tell the operator on stderr.
    if let Err(error) = subscriber(format, filter.env_filter(), std::io::stderr, ansi).try_init() {
        eprintln!("cannot start the log output: {error}");
    }
    if let Some(error) = &filter.rust_log_error {
        tracing::warn!(error = %error, "RUST_LOG is not a valid filter; the engine uses log_level");
    }
    filter
}

/// Log the `starting` line of `cronchk serve`: the version and the settings
/// that are not secret. It never has the user name, the password or the
/// options of `database_url`, the URL of `watchdog_url` (it can hold a key),
/// a URL path (`public_url` shows only its origin), the `metrics_token`, or a
/// provider setting (only the names of the configured providers).
pub fn log_starting(config: &Config, filter: &Filter) {
    let providers: Vec<&str> = config.providers.keys().map(String::as_str).collect();
    let trusted_proxies: Vec<String> = config
        .trusted_proxies
        .iter()
        .map(ToString::to_string)
        .collect();
    tracing::info!(
        version = crate::VERSION,
        listen = %config.listen,
        public_url = %url_origin(&config.public_url),
        api_url = %url_origin(&config.api_url),
        database = %database_label(&config.database_url),
        watchdog = %watchdog_label(config.watchdog_url.as_deref()),
        signup = match config.signup {
            Signup::Open => "open",
            Signup::InviteOnly => "invite_only",
        },
        // Only whether they are set: the pages of the operator need no log.
        terms = if config.terms_url.is_some() { "set" } else { "off" },
        privacy = if config.privacy_url.is_some() { "set" } else { "off" },
        rate_limit_per_second = config.rate_limit_per_second,
        check_interval_seconds = config.check_interval.as_secs(),
        // The address only: the token is a secret. `metrics_auth` tells
        // whether a scrape needs it (an empty CRONCHK_METRICS_TOKEN clears it).
        metrics_listen = %config
            .metrics_listen
            .map_or_else(|| "off".to_string(), |address| address.to_string()),
        metrics_auth = if config.metrics_token.is_some() { "token" } else { "none" },
        trusted_proxies = %list_or_none(&trusted_proxies),
        providers = %list_or_none(&providers),
        allowed_providers = %config
            .allowed_providers
            .as_deref()
            .map_or_else(|| "all".to_string(), list_or_none),
        allowed_email_domains = %if config.allowed_email_domains.is_empty() {
            "all".to_string()
        } else {
            list_or_none(&config.allowed_email_domains)
        },
        max_jobs_per_organization = config.limits.jobs_per_organization,
        max_open_runs_per_job = config.limits.open_runs_per_job,
        max_channels_per_organization = config.limits.channels_per_organization,
        max_deliveries_per_organization_per_day = config.limits.deliveries_per_organization_per_day,
        retention_days = config.retention_days,
        provider_check_interval_minutes = config.provider_check_interval.as_secs() / 60,
        log_format = config.log_format.as_str(),
        log_level = %filter.text,
        log_level_source = filter.source(),
        "starting"
    );
}

/// The items joined with commas, or `none`.
fn list_or_none<T: AsRef<str>>(items: &[T]) -> String {
    if items.is_empty() {
        return "none".to_string();
    }
    items
        .iter()
        .map(AsRef::as_ref)
        .collect::<Vec<_>>()
        .join(",")
}

/// The origin of a URL (scheme, host and port), or `-` for a text that is
/// not an http or https URL. A log line has no URL path, no user name and no
/// password.
fn url_origin(url: &str) -> String {
    match Url::parse(url).map(|url| url.origin()) {
        Ok(origin) if origin.is_tuple() => origin.ascii_serialization(),
        _ => "-".to_string(),
    }
}

/// The database as `host:port/name` (or `socket-directory:port/name` for a
/// Unix socket), with no user name, password or option. The values come from
/// the sqlx parser, so they are the values of the connection (also the
/// defaults and the `PG*` environment variables).
fn database_label(database_url: &str) -> String {
    let Ok(options) = database_url.parse::<PgConnectOptions>() else {
        return "-".to_string();
    };
    let host = match options.get_socket() {
        Some(socket) => socket.display().to_string(),
        None => options.get_host().to_string(),
    };
    format!(
        "{host}:{}/{}",
        options.get_port(),
        options.get_database().unwrap_or("-")
    )
}

/// The host of the watchdog URL, or `off`. The rest of the URL can hold a
/// key.
fn watchdog_label(watchdog_url: Option<&str>) -> String {
    match watchdog_url {
        None => "off".to_string(),
        Some(url) => Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "on".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_log_wins_when_it_is_valid() {
        let filter = Filter::choose("info", Some(" debug, security=trace "));
        assert_eq!(filter.text, "debug,security=trace");
        assert!(filter.from_rust_log);
        assert_eq!(filter.source(), "RUST_LOG");
        assert_eq!(filter.rust_log_error, None);
    }

    #[test]
    fn log_level_applies_with_no_rust_log() {
        for rust_log in [None, Some(""), Some("  ")] {
            let filter = Filter::choose("warn,security=info", rust_log);
            assert_eq!(filter.text, "warn,security=info");
            assert!(!filter.from_rust_log);
            assert_eq!(filter.source(), "log_level");
            assert_eq!(filter.rust_log_error, None);
        }
    }

    #[test]
    fn a_bad_rust_log_gives_log_level_and_an_error() {
        let filter = Filter::choose("warn", Some("info,cronchk=loud"));
        assert_eq!(filter.text, "warn");
        assert!(!filter.from_rust_log);
        assert_eq!(
            filter.rust_log_error.as_deref(),
            Some(
                "error parsing level filter: expected one of \"off\", \"error\", \"warn\", \
                 \"info\", \"debug\", \"trace\", or a number 0-5"
            )
        );
    }

    #[test]
    fn check_filter_removes_spaces_and_refuses_bad_levels() {
        assert_eq!(
            check_filter(" info , security=warn ,").as_deref(),
            Ok("info,security=warn")
        );
        assert!(check_filter("cronchk=loud").is_err());
        assert_eq!(check_filter(" , ,"), Err("the filter is empty".to_string()));
        // An empty RUST_LOG filter does not turn off the logs.
        let filter = Filter::choose("warn", Some(","));
        assert_eq!(filter.text, "warn");
        assert_eq!(
            filter.rust_log_error.as_deref(),
            Some("the filter is empty")
        );
    }

    #[test]
    fn format_names() {
        assert_eq!(LogFormat::parse("text"), Some(LogFormat::Text));
        assert_eq!(LogFormat::parse("json"), Some(LogFormat::Json));
        assert_eq!(LogFormat::parse("JSON"), None);
        assert_eq!(LogFormat::Json.as_str(), "json");
        assert_eq!(LogFormat::Text.as_str(), "text");
    }

    #[test]
    fn labels_hide_the_secrets() {
        assert_eq!(
            database_label("postgres://app:s3cret@db.example.com:6432/cronchk?sslmode=require"),
            "db.example.com:6432/cronchk"
        );
        assert_eq!(
            database_label("postgres:///cronchk?host=/run/postgresql"),
            "/run/postgresql:5432/cronchk"
        );
        assert_eq!(
            watchdog_label(Some("https://hc.example.com/ping/ck_secret")),
            "hc.example.com"
        );
        assert_eq!(watchdog_label(None), "off");
        assert_eq!(
            url_origin("https://ana:pw@c.example.com/cronchk/?x=1#y"),
            "https://c.example.com"
        );
        assert_eq!(
            url_origin("http://localhost:8080/"),
            "http://localhost:8080"
        );
        assert_eq!(url_origin("not a url"), "-");
        assert_eq!(list_or_none::<&str>(&[]), "none");
        assert_eq!(list_or_none(&["email", "telegram"]), "email,telegram");
    }
}
