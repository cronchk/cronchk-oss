//! The HTTP server: shared state, routes, request logs and a clean stop.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::error_handling::HandleErrorLayer;
use axum::extract::{MatchedPath, Request};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use cronchk_providers::Catalog;
use ipnet::IpNet;
use sqlx::PgPool;
use tower::ServiceBuilder;
use tower_http::trace::{DefaultOnResponse, TraceLayer};
use tracing::Level;

use crate::api::ApiError;
use crate::checker::{self, CheckerHealth};
use crate::config::Config;
use crate::dispatcher::{self, Dispatcher};
use crate::health::{self, Health};
use crate::http_server::{self, Limits};
use crate::keys::KeyCache;
use crate::metrics::Metrics;
use crate::provider_status::ProviderStatus;
use crate::ratelimit::RateLimiter;
use crate::receivers::ReceiverPolicy;
use crate::request_id::{self, RequestId};
use crate::tasks::AbortOnDrop;
use crate::{api, db, metrics, retention, watchdog, web};

/// The state that each request handler can use.
#[derive(Clone)]
pub struct AppState {
    /// The database pool.
    pub pool: PgPool,
    /// A pool of one connection for the install stats of the metrics, to the
    /// same database: when the main pool is busy, a scrape still reads the
    /// stats, and does not report the database as down.
    pub stats_pool: PgPool,
    /// The configuration.
    pub config: Arc<Config>,
    /// The metrics of the instance and their registry (`GET /metrics` on
    /// the metrics listener).
    pub metrics: Arc<Metrics>,
    /// The rate limit of the ping API, for each key.
    pub limiter: Arc<RateLimiter>,
    /// The rate limit of the ping API, for each organization: all its keys
    /// together (security F03).
    pub org_ping_limiter: Arc<RateLimiter>,
    /// The API keys that the database confirmed a short time ago.
    pub key_cache: Arc<KeyCache>,
    /// The limit of key lookups in the database (keys not in the cache), for
    /// each client IP address.
    pub lookup_limiter: Arc<RateLimiter<IpAddr>>,
    /// The health of the checker. The watchdog reads it.
    pub checker_health: Arc<CheckerHealth>,
    /// The configured notification providers.
    pub catalog: Arc<Catalog>,
    /// The limit of log-in attempts for each client IP address.
    pub login_limiter: Arc<RateLimiter<IpAddr>>,
    /// The limit of sign-up attempts for each client IP address.
    pub signup_limiter: Arc<RateLimiter<IpAddr>>,
    /// The limit of password change attempts for each user.
    pub password_limiter: Arc<RateLimiter<i64>>,
    /// The limit of log-in attempts for each account (email address).
    pub login_account_limiter: Arc<RateLimiter<String>>,
    /// The limit of organization creates for each user.
    pub org_create_limiter: Arc<RateLimiter<i64>>,
    /// Repeated security events (such as refused keys from one address) go
    /// to the log at most once each minute for each key of this limiter.
    pub security_log_limiter: Arc<RateLimiter<String>>,
    /// The state of the health endpoints: the stop state (`serve` sets it
    /// at the stop signal) and the last database check of `/readyz`.
    pub health: Arc<Health>,
    /// The result of the last settings check of each provider.
    pub provider_status: Arc<ProviderStatus>,
    /// The terms of use and the privacy policy of the install, for the
    /// webapp pages (`Lang` gives them to each page).
    pub legal_links: Arc<crate::i18n::LegalLinks>,
    /// The limit of test sends (channel tests and provider tests) for each
    /// user. A test send reaches an outside service.
    pub test_send_limiter: Arc<RateLimiter<i64>>,
    /// The limit of test sends for each organization (security F02).
    pub org_test_send_limiter: Arc<RateLimiter<i64>>,
    /// The rules of the install for providers and receivers (security F02).
    pub receiver_policy: Arc<ReceiverPolicy>,
    /// The limit of confirmation messages for each organization.
    pub confirmation_limiter: Arc<RateLimiter<i64>>,
    /// The limit of confirmation messages for each receiver (provider and
    /// routing key), from all organizations together.
    pub receiver_confirmation_limiter: Arc<RateLimiter<String>>,
}

/// Log-in attempts and sign-up attempts each minute, for each client IP
/// address.
const AUTH_ATTEMPTS_PER_MINUTE: u32 = 10;

/// Organization creates each minute, for each user.
const ORG_CREATES_PER_MINUTE: u32 = 5;

/// Test sends each minute, for each user.
pub const TEST_SENDS_PER_MINUTE: u32 = 5;

/// Test sends each hour, for each organization (security F02).
pub const TEST_SENDS_PER_HOUR: u32 = 10;

/// The time that a confirmed key stays in the cache.
const KEY_CACHE_TTL: Duration = Duration::from_secs(30);

/// Database lookups each second for keys that are not in the cache, for each
/// client IP address.
const KEY_LOOKUPS_PER_SECOND: u32 = 20;

/// After the stop signal, the background tasks (checker, dispatcher,
/// retention, watchdog) have this time (counted from the signal) to complete their
/// work. Then they are stopped: an open transaction rolls back, and a send
/// in progress is tried again when its lease ends. The full stop takes at
/// most `STOP_GRACE` plus `POOL_CLOSE_TIMEOUT`.
const BACKGROUND_STOP_GRACE: Duration = Duration::from_secs(25);

/// The dispatcher waits for its sends in progress until this time after the
/// stop signal. Then it stops them and gives back their leases. It is more
/// than 10 seconds shorter than `BACKGROUND_STOP_GRACE`, so the dispatcher
/// has time to get a database connection (at most 10 seconds) for this. It
/// is also shorter than the 10 seconds that `docker stop` gives by default.
const DISPATCHER_STOP_GRACE: Duration = Duration::from_secs(8);

/// The redirects that the watchdog follows (such as http to https).
const WATCHDOG_REDIRECTS: usize = 5;

/// The longest wait for the database pool to close at the stop.
const POOL_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest time for one request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// After a stop signal, open requests have this time to complete.
const STOP_GRACE: Duration = Duration::from_secs(30);

impl AppState {
    /// Make the state from a pool, a configuration and the provider catalog.
    pub fn new(pool: PgPool, config: Config, catalog: Catalog) -> Self {
        let stats_pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(crate::stats::READ_TIMEOUT)
            .connect_lazy_with((*pool.connect_options()).clone());
        AppState {
            stats_pool,
            metrics: Arc::new(Metrics::new(config.watchdog_url.is_some())),
            catalog: Arc::new(catalog),
            login_limiter: Arc::new(RateLimiter::per_minute(AUTH_ATTEMPTS_PER_MINUTE)),
            signup_limiter: Arc::new(RateLimiter::per_minute(AUTH_ATTEMPTS_PER_MINUTE)),
            password_limiter: Arc::new(RateLimiter::per_minute(AUTH_ATTEMPTS_PER_MINUTE)),
            login_account_limiter: Arc::new(RateLimiter::per_minute(AUTH_ATTEMPTS_PER_MINUTE)),
            org_create_limiter: Arc::new(RateLimiter::per_minute(ORG_CREATES_PER_MINUTE)),
            security_log_limiter: Arc::new(RateLimiter::log_lines_per_minute(1)),
            limiter: Arc::new(RateLimiter::new(config.rate_limit_per_second)),
            org_ping_limiter: Arc::new(RateLimiter::new(config.rate_limit_per_second)),
            key_cache: Arc::new(KeyCache::new(KEY_CACHE_TTL)),
            lookup_limiter: Arc::new(RateLimiter::new(KEY_LOOKUPS_PER_SECOND)),
            checker_health: Arc::new(CheckerHealth::default()),
            health: Arc::new(Health::default()),
            provider_status: Arc::new(ProviderStatus::default()),
            legal_links: Arc::new(crate::i18n::LegalLinks {
                terms_url: config.terms_url.clone(),
                privacy_url: config.privacy_url.clone(),
            }),
            test_send_limiter: Arc::new(RateLimiter::per_minute(TEST_SENDS_PER_MINUTE)),
            org_test_send_limiter: Arc::new(RateLimiter::per_hour(TEST_SENDS_PER_HOUR)),
            receiver_policy: Arc::new(ReceiverPolicy::from_config(&config)),
            confirmation_limiter: Arc::new(RateLimiter::per_hour(
                crate::confirmations::CONFIRMATIONS_PER_HOUR,
            )),
            receiver_confirmation_limiter: Arc::new(RateLimiter::per_day(
                crate::confirmations::CONFIRMATIONS_PER_RECEIVER_PER_DAY,
            )),
            pool,
            config: Arc::new(config),
        }
    }
}

/// All the routes of the engine.
pub fn router(state: AppState) -> Router {
    let middleware_state = state.clone();
    Router::new()
        .merge(api::routes())
        .merge(web::routes())
        .merge(health::routes())
        // A wrong method gets plain text on each route above that has no
        // fallback of its own. The health endpoints need this: their other
        // answers are plain text too.
        .method_not_allowed_fallback(|| async {
            (StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
        })
        // Other paths get the HTML 404 page (`/api/` paths get JSON).
        .fallback(web::not_found)
        // Refuse cross-origin form posts. The session runs first, so that the
        // refusal page has the language of the user.
        .layer(axum::middleware::from_fn_with_state(
            middleware_state.clone(),
            web::session::same_origin_posts,
        ))
        .layer(axum::middleware::from_fn_with_state(
            middleware_state,
            web::session::load_session,
        ))
        // A request that takes too long gets 503: the JSON error body for the
        // API, the HTML error page for the webapp.
        .layer(
            ServiceBuilder::new()
                .layer(HandleErrorLayer::new(
                    |uri: axum::http::Uri, web::Lang(t): web::Lang, _: tower::BoxError| async move {
                        if api::is_api_path(uri.path()) {
                            ApiError::Busy.into_response()
                        } else if health::is_health_path(uri.path()) {
                            // A probe reads plain text, as from the health check.
                            (
                                StatusCode::SERVICE_UNAVAILABLE,
                                [(axum::http::header::RETRY_AFTER, "1")],
                                "busy",
                            )
                                .into_response()
                        } else {
                            web::error_page(&t, StatusCode::SERVICE_UNAVAILABLE)
                        }
                    },
                ))
                .timeout(REQUEST_TIMEOUT),
        )
        // Outside the timeout, so that a request that times out counts too.
        .layer(axum::middleware::from_fn_with_state(
            state.metrics.clone(),
            metrics::track_http,
        ))
        // Outside the timeout, so that the 503 answer has the headers too.
        .layer(axum::middleware::from_fn_with_state(
            web::HeaderPolicy::from_public_url(&state.config.public_url),
            web::security_headers,
        ))
        .layer(
            TraceLayer::new_for_http()
                // Log the route pattern, not the path: a path can hold an API key.
                .make_span_with(|request: &Request| {
                    let route = request
                        .extensions()
                        .get::<MatchedPath>()
                        .map_or("(no route)", MatchedPath::as_str);
                    let request_id = request
                        .extensions()
                        .get::<RequestId>()
                        .map_or("-", RequestId::as_str);
                    tracing::info_span!(
                        "request",
                        request_id = %request_id,
                        method = %request.method(),
                        route
                    )
                })
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        // Outside the trace layer, so that the `request` span has the id.
        .layer(axum::middleware::from_fn_with_state(
            Arc::<[IpNet]>::from(state.config.trusted_proxies.as_slice()),
            request_id::assign,
        ))
        .with_state(state)
}

/// Install the `ring` crypto provider of rustls. Call it before any TLS
/// connection. A second call does nothing.
///
/// rustls 0.23.48 marks this provider deprecated, because `ring` has no
/// post-quantum key exchange. The project keeps `ring` (PLAN.md, "Main
/// libraries"): static musl builds need no C toolchain, and the engine uses
/// TLS only as a client. PLAN.md, "Open problems", tracks this choice.
#[allow(deprecated)]
pub fn install_crypto_provider() {
    // An error means that a provider is already installed.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// Connect to the database, apply the migrations and serve HTTP until a
/// SIGTERM or a SIGINT. After the signal, open requests have `STOP_GRACE` to
/// complete. Then the server stops.
pub async fn serve(config: Config, catalog: Catalog) -> anyhow::Result<()> {
    install_crypto_provider();
    let pool = db::connect(&config.database_url).await?;
    db::migrate(&pool.connect_options()).await?;
    warn_about_an_http_public_url(&config.public_url);
    // With `invite_only`, the web sign-up needs an invitation, also for the
    // first user. With no user, nobody can log in: tell the operator how to
    // make the first user. With open sign-up, nothing changes.
    if config.signup == crate::config::Signup::InviteOnly {
        match crate::users::has_users(&pool).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!("the install has no user: run cronchk create-user"),
            Err(error) => {
                tracing::warn!(error = %error, "cannot check whether the install has users");
            }
        }
    }
    // Make the dummy password hash now, so that the first log-in with an
    // unknown email is not slower than other log-ins.
    crate::users::dummy_hash().await;
    let listener = tokio::net::TcpListener::bind(config.listen).await?;
    tracing::info!(address = %listener.local_addr()?, "listening");
    let metrics_listener = match config.metrics_listen {
        Some(address) => {
            let metrics_listener = tokio::net::TcpListener::bind(address).await?;
            tracing::info!(address = %metrics_listener.local_addr()?, "metrics listening");
            Some(metrics_listener)
        }
        None => None,
    };
    let check_interval = config.check_interval;
    let limits = config.limits;
    let retention_days = config.retention_days;
    let watchdog_url = config.watchdog_url.clone();
    let public_url = config.public_url.clone();
    let watchdog_target = watchdog_url
        .as_deref()
        .map(|url| watchdog::Target::new(url, &public_url));
    // Build the watchdog client before the start, so that an error stops the
    // start.
    let watchdog_client = match &watchdog_url {
        Some(_) => Some(
            cronchk_providers::http_client_with_redirects(WATCHDOG_REDIRECTS)
                .map_err(anyhow::Error::msg)?,
        ),
        None => None,
    };
    let state = AppState::new(pool.clone(), config, catalog);

    let (stopping, mut stop_seen) = tokio::sync::watch::channel(false);
    // The time of the stop signal. The background tasks count their grace
    // from it.
    let stop_time = Arc::new(std::sync::OnceLock::new());
    let mut background = vec![
        (
            "checker",
            tokio::spawn(checker::run(
                pool.clone(),
                check_interval,
                limits,
                state.checker_health.clone(),
                state.metrics.clone(),
                stopping.subscribe(),
            )),
        ),
        (
            "retention",
            tokio::spawn(retention::run(
                pool.clone(),
                retention_days,
                stopping.subscribe(),
            )),
        ),
        (
            "dispatcher",
            tokio::spawn(dispatcher::run(
                Arc::new(
                    Dispatcher::new(pool.clone(), state.catalog.clone(), public_url)
                        .with_policy(state.receiver_policy.as_ref().clone())
                        .with_metrics(state.metrics.clone()),
                ),
                stopping.subscribe(),
                stop_time.clone(),
                DISPATCHER_STOP_GRACE,
            )),
        ),
    ];
    // The provider check does not wait at the stop: the guard stops it when
    // `serve` returns.
    let _provider_check = AbortOnDrop(tokio::spawn(dispatcher::run_provider_checks(
        state.catalog.clone(),
        state.provider_status.clone(),
        state.config.provider_check_interval,
    )));
    if let (Some(target), Some(client)) = (watchdog_target, watchdog_client) {
        background.push((
            "watchdog",
            tokio::spawn(watchdog::run(
                client,
                target,
                state.checker_health.clone(),
                state.metrics.clone(),
                stopping.subscribe(),
            )),
        ));
    }
    // The metrics listener stops at the stop signal, as the main server.
    if let Some(metrics_listener) = metrics_listener {
        let mut metrics_stop = stopping.subscribe();
        background.push((
            "metrics listener",
            tokio::spawn(http_server::serve(
                metrics_listener,
                metrics::router(state.clone()),
                Limits {
                    header_read_timeout: metrics::REQUEST_TIMEOUT,
                    max_connections: metrics::MAX_CONNECTIONS,
                },
                async move {
                    let _ = metrics_stop.wait_for(|stopping| *stopping).await;
                },
            )),
        ));
    }
    let stopper = stopping.clone();
    let health = state.health.clone();
    let signal_time = stop_time.clone();
    let stats_pool = state.stats_pool.clone();
    let server = http_server::serve(listener, router(state), Limits::default(), async move {
        stop_signal().await;
        // From now on, `/readyz` answers 503 `not ready: stopping`.
        health.set_stopping();
        let _ = signal_time.set(std::time::Instant::now());
        let _ = stopping.send(true);
    });
    let grace_ended = async move {
        let _ = stop_seen.wait_for(|stopping| *stopping).await;
        tokio::time::sleep(STOP_GRACE).await;
    };
    tokio::select! {
        () = server => {}
        () = grace_ended => {
            tracing::warn!("open requests did not complete in time; the server stops now");
        }
    }
    // Stop the background tasks too (also when the server stopped with an
    // error). A cycle that started completes first.
    let _ = stopper.send(true);
    let stop_started = stop_time
        .get()
        .copied()
        .unwrap_or_else(std::time::Instant::now);
    for (name, mut task) in background {
        let wait = BACKGROUND_STOP_GRACE.saturating_sub(stop_started.elapsed());
        match tokio::time::timeout(wait, &mut task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::error!(task = name, error = %error, "a background task failed")
            }
            Err(_) => {
                tracing::warn!(
                    task = name,
                    "a background task did not stop in time; it is stopped now"
                );
                task.abort();
            }
        }
    }
    // After a forced stop, open requests can still hold connections.
    let closed = async { tokio::join!(pool.close(), stats_pool.close()) };
    if tokio::time::timeout(POOL_CLOSE_TIMEOUT, closed)
        .await
        .is_err()
    {
        tracing::warn!("database connections were still in use at the stop");
    }
    tracing::info!("stopped");
    Ok(())
}

/// Log a warning when the public URL uses `http` on a host that is not a
/// loopback address: then passwords, session cookies and API keys go over
/// the network in clear text. Put a TLS reverse proxy in front of the engine.
fn warn_about_an_http_public_url(public_url: &str) {
    if is_clear_text_on_the_network(public_url) {
        tracing::warn!(
            target: "security",
            event = "http_public_url",
            "public_url uses http on a host that is not local: passwords, cookies and API \
             keys go in clear text. Put a TLS reverse proxy in front of the engine"
        );
    }
}

/// True when the public URL uses `http` on a host that is not a loopback
/// address (`localhost`, a `*.localhost` name, `127.0.0.0/8` or `::1`).
pub fn is_clear_text_on_the_network(public_url: &str) -> bool {
    let Ok(url) = url::Url::parse(public_url) else {
        return false;
    };
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => {
            address.is_loopback() || address.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        None => true,
    };
    url.scheme() == "http" && !loopback
}

/// Wait for SIGTERM or SIGINT.
async fn stop_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(error = %error, "cannot wait for SIGINT");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(error = %error, "cannot wait for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    tracing::info!("stop signal received; open requests complete first");
}
