//! Helpers for the webapp tests: the router, requests with forms and
//! cookies, and users with sessions.

#![allow(dead_code)]

use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use cronchk::config::Config;
use cronchk::logs::LogFormat;
use cronchk::server::{AppState, router};
use sqlx::PgPool;
use tower::ServiceExt;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

/// A log writer that keeps the text in memory.
#[derive(Clone, Default)]
pub struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for LogBuffer {
    type Writer = LogBuffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl LogBuffer {
    /// The log text so far.
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// Send the logs of this thread to a buffer, with the subscriber of the
/// engine (`cronchk::logs::subscriber`), `format` and `filter`. The records
/// of the `log` crate (reqwest, rustls) go there too. The logs go to the
/// buffer until the guard is dropped.
///
/// The subscriber is for this thread only. The runtime of `sqlx::test` has
/// one thread, so the tasks of `tokio::spawn` log to the buffer. Lines from
/// other threads (`spawn_blocking`, the server threads of wiremock) do not
/// go to the buffer: do not log from a blocking closure.
pub fn capture_logs(
    format: LogFormat,
    filter: &str,
) -> (LogBuffer, tracing::subscriber::DefaultGuard) {
    let buffer = LogBuffer::default();
    let subscriber =
        cronchk::logs::subscriber(format, EnvFilter::new(filter), buffer.clone(), false);
    // An error means that the `log` crate has its logger already.
    let _ = tracing_log::LogTracer::init();
    (buffer, tracing::subscriber::set_default(subscriber))
}

/// The password of the test users.
pub const PASSWORD: &str = "correct horse battery";

/// The router with open sign-up and `extra_config`.
pub fn app(pool: &PgPool, extra_config: &str) -> Router {
    app_with(pool, &format!("signup = \"open\"\n{extra_config}"))
}

/// The router with the settings in `config` only (no open sign-up).
pub fn app_with(pool: &PgPool, config: &str) -> Router {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n{config}"
        ),
        |_| None,
    )
    .expect("valid config");
    router(AppState::new(
        pool.clone(),
        config,
        cronchk_providers::Catalog::default(),
    ))
}

/// The state with open sign-up and `extra_config`. The provider catalog
/// comes from the `[providers.*]` tables in `extra_config`.
pub fn state_with_providers(pool: &PgPool, extra_config: &str) -> AppState {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
             signup = \"open\"\n{extra_config}"
        ),
        |_| None,
    )
    .expect("valid config");
    let catalog = config.catalog().expect("valid provider settings");
    AppState::new(pool.clone(), config, catalog)
}

pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    /// The session token in the `Set-Cookie` header, if any.
    pub fn session_token(&self) -> Option<String> {
        let cookie = self.headers.get(header::SET_COOKIE)?.to_str().ok()?;
        let value = cookie.strip_prefix("cronchk_session=")?.split(';').next()?;
        (!value.is_empty()).then(|| value.to_string())
    }

    pub fn location(&self) -> &str {
        self.headers
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
    }
}

/// A request. `form` gives a form body; `peer` gives the TCP peer address.
pub async fn send(
    app: &Router,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    form: Option<&[(&str, &str)]>,
    peer: Option<&str>,
) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = match form {
        Some(fields) => {
            request = request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            let mut serializer = url::form_urlencoded::Serializer::new(String::new());
            for (name, value) in fields {
                serializer.append_pair(name, value);
            }
            Body::from(serializer.finish())
        }
        None => Body::empty(),
    };
    let mut request = request.body(body).expect("request");
    if let Some(peer) = peer {
        let address: SocketAddr = peer.parse().expect("peer address");
        request.extensions_mut().insert(ConnectInfo(address));
    }
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A user with a session.
pub struct TestUser {
    pub email: String,
    /// The `Cookie` header value.
    pub cookie: String,
}

impl TestUser {
    /// A GET with the session.
    pub async fn get(&self, app: &Router, path: &str) -> Answer {
        send(app, "GET", path, &[("cookie", &self.cookie)], None, None).await
    }

    /// A form post with the session.
    pub async fn post(&self, app: &Router, path: &str, form: &[(&str, &str)]) -> Answer {
        send(
            app,
            "POST",
            path,
            &[("cookie", &self.cookie)],
            Some(form),
            None,
        )
        .await
    }
}

/// Sign up a user with a first organization; the slug comes from
/// `organization`. The user language is en-US.
pub async fn sign_up(app: &Router, email: &str, organization: &str) -> TestUser {
    sign_up_in(app, email, organization, "en-US").await
}

/// Sign up a user with a language.
pub async fn sign_up_in(app: &Router, email: &str, organization: &str, language: &str) -> TestUser {
    let answer = send(
        app,
        "POST",
        "/signup",
        &[],
        Some(&[
            ("name", "Test User"),
            ("email", email),
            ("password", PASSWORD),
            ("language", language),
            ("organization", organization),
        ]),
        None,
    )
    .await;
    let token = answer.session_token().expect("session after sign-up");
    TestUser {
        email: email.to_string(),
        cookie: format!("cronchk_session={token}"),
    }
}
