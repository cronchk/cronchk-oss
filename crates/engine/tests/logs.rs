//! Tests for the log output (task O1): the JSON format, the request id, the
//! spans, the `starting` line, and the rules of what a log line must never
//! contain (docs/proposals/observability.md, section 3.4).

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{
    LogBuffer, PASSWORD, app, app_with, capture_logs, send, sign_up, state_with_providers,
};
use cronchk::checker::{self, CheckerHealth};
use cronchk::config::Config;
use cronchk::dispatcher::Dispatcher;
use cronchk::logs::{self, Filter, LogFormat};
use cronchk::server::router;
use cronchk::watchdog::{Target, Turn, Watchdog};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// The secret values and the user text of the flow. The log must contain
// none of them.
const EMAIL: &str = "ana.secret@example.com";
const INVITED: &str = "bia.secret@example.com";
const WRONG_PASSWORD: &str = "wrong-password-4242";
/// A password that a person typed in the email field.
const PASSWORD_AS_EMAIL: &str = "typed-password-in-email-5151";
const ORGANIZATION: &str = "Zebra Unicorn Secret";
const SLUG: &str = "zebra-unicorn-secret";
const USER_NAME: &str = "Test User";
const KEY_NAME: &str = "secret-key-name-33";
const CHANNEL_NAME: &str = "secret-channel-name-44";
const TELEGRAM_TOKEN: &str = "987654:telegram-secret-token";
const RECEIVER: &str = "@secret_receiver_chat";
const JOB: &str = "secret-job-name-77";
const MESSAGE: &str = "secret ping message 88";
const RUN_ID: &str = "secret-run-id-99";
const RUN_ID_2: &str = "secret-run-id-2-66";
const HOST: &str = "secret-host-name-12";
const TAG: &str = "secret-tag-11";
const METADATA: &str = "secret-metadata-value-22";
const WATCHDOG_KEY: &str = "ck_watchdogsecretkey0000000000000000000000";
/// A watchdog URL of another cronchk install holds an API key in this format.
const WATCHDOG_CRONCHK_KEY: &str = "ck_watchdogcronchkkeysecretabcdefghijklmnop";
const DATABASE_PASSWORD: &str = "db-secret-password-55";
const PUBLIC_URL_PASSWORD: &str = "public-url-secret-66";
const METRICS_TOKEN: &str = "metrics-secret-token-0123456789-77";

/// A POST with a JSON body. Give the status.
async fn post_json(app: &Router, uri: &str, headers: &[(&str, &str)], body: &Value) -> StatusCode {
    let mut request = Request::post(uri).header(header::CONTENT_TYPE, "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    to_bytes(response.into_body(), 1 << 20).await.expect("body");
    status
}

/// The text after `marker` in `body`, up to the first character that is not
/// a letter, a digit or `_`.
fn token_after(body: &str, marker: &str) -> String {
    let start = body.find(marker).expect("marker in the page") + marker.len();
    body[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

/// A full flow with each kind of secret and user text: sign-up, log-ins
/// that fail, an invitation, an API key in the header and in the path,
/// pings with client text, a channel and its test, Late alarms from the
/// checker, a provider error that quotes the receiver, a watchdog URL with a
/// key, and the `starting` line of a config with a database password and a
/// provider token. Give the values that the log must not contain.
async fn full_flow(pool: &PgPool) -> Vec<String> {
    let server = MockServer::start().await;
    // Telegram refuses each send with a text that quotes the receiver.
    Mock::given(method("POST"))
        .and(path(format!("/bot{TELEGRAM_TOKEN}/sendMessage")))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({
            "ok": false,
            "error_code": 400,
            "description": format!("Bad Request: chat {RECEIVER} not found"),
        })))
        .mount(&server)
        .await;
    // The watchdog URL redirects to a second URL with the key, which fails.
    Mock::given(method("GET"))
        .and(path(format!("/watchdog/{WATCHDOG_KEY}")))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("/next/{WATCHDOG_KEY}")),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/next/{WATCHDOG_KEY}")))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    // The ping API of another cronchk install refuses the key.
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/ping/{WATCHDOG_CRONCHK_KEY}")))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let state = state_with_providers(
        pool,
        &format!(
            "metrics_listen = \"127.0.0.1:9464\"\nmetrics_token = \"{METRICS_TOKEN}\"\n\
             [providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\napi_url = \"{}\"\n",
            server.uri()
        ),
    );
    let app = router(state.clone());

    // Sign-up, and log-ins that fail.
    let user = sign_up(&app, EMAIL, ORGANIZATION).await;
    let slug: String = sqlx::query_scalar("SELECT slug FROM organizations")
        .fetch_one(pool)
        .await
        .expect("slug");
    assert_eq!(slug, SLUG);
    for (email, password) in [(EMAIL, WRONG_PASSWORD), (PASSWORD_AS_EMAIL, PASSWORD)] {
        let failed = send(
            &app,
            "POST",
            "/login",
            &[],
            Some(&[("email", email), ("password", password)]),
            Some("198.51.100.20:1000"),
        )
        .await;
        assert_eq!(failed.status, StatusCode::UNAUTHORIZED);
    }

    // An invitation, and its page.
    let invited = user
        .post(
            &app,
            &format!("/o/{SLUG}/invitations"),
            &[("email", INVITED), ("role", "member")],
        )
        .await;
    assert_eq!(invited.status, StatusCode::OK, "{}", invited.body);
    let invitation = token_after(&invited.body, "/invite/");
    let page = send(
        &app,
        "GET",
        &format!("/invite/{invitation}"),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(page.status, StatusCode::OK);

    // An API key, in the header and in the path.
    let keys = user
        .post(&app, &format!("/o/{SLUG}/keys"), &[("name", KEY_NAME)])
        .await;
    let key = format!("ck_{}", token_after(&keys.body, "ck_"));
    let bearer = format!("Bearer {key}");
    let start = json!({
        "job": JOB, "expected_duration": 60, "run_id": RUN_ID, "host": HOST,
        "tags": [TAG], "message": MESSAGE, "metadata": {"note": METADATA},
    });
    let status = post_json(&app, "/api/v1/ping", &[("authorization", &bearer)], &start).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let second = json!({"job": JOB, "expected_duration": 60, "run_id": RUN_ID_2});
    let status = post_json(&app, &format!("/api/v1/ping/{key}"), &[], &second).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let bad = json!({"job": JOB, "expected_duration": "soon", "run_id": RUN_ID});
    let status = post_json(&app, &format!("/api/v1/ping/{key}"), &[], &bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let fake_key = format!("ck_{}", "b".repeat(40));
    let status = post_json(&app, &format!("/api/v1/ping/{fake_key}"), &[], &second).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let fake_bearer = format!("Bearer {fake_key}");
    let status = post_json(
        &app,
        "/api/v1/ping",
        &[("authorization", &fake_bearer)],
        &second,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A default channel with the receiver, and its test alert.
    let created = user
        .post(
            &app,
            &format!("/o/{SLUG}/channels"),
            &[
                ("name", CHANNEL_NAME),
                ("provider", "telegram"),
                ("receivers", RECEIVER),
                ("is_default", "on"),
                ("enabled", "on"),
            ],
        )
        .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER, "{}", created.body);
    let channel: i64 = sqlx::query_scalar("SELECT id FROM channels")
        .fetch_one(pool)
        .await
        .expect("channel");
    let tested = user
        .post(&app, &format!("/o/{SLUG}/channels/{channel}/test"), &[])
        .await;
    assert_eq!(tested.status, StatusCode::SEE_OTHER);

    // The deadlines pass: the checker writes the Late alarms.
    sqlx::query("UPDATE runs SET deadline = clock_timestamp() - interval '1 second'")
        .execute(pool)
        .await
        .expect("deadline");
    let health = Arc::new(CheckerHealth::default());
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let checker = tokio::spawn(checker::run(
        pool.clone(),
        Duration::from_secs(1),
        cronchk::limits::Limits::default(),
        health.clone(),
        state.metrics.clone(),
        stopped,
    ));
    for _ in 0..500 {
        if health.since_last_cycle().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    stop.send(true).expect("stop");
    checker.await.expect("checker");
    let alarms: i64 = sqlx::query_scalar("SELECT count(*) FROM alerts WHERE kind = 'late'")
        .fetch_one(pool)
        .await
        .expect("alarms");
    assert_eq!(alarms, 2);

    // The dispatcher sends the test alert and the alarms; Telegram refuses
    // them with the receiver in the error text.
    let dispatcher = Arc::new(
        Dispatcher::new(
            pool.clone(),
            state.catalog.clone(),
            state.config.public_url.clone(),
        )
        .with_metrics(state.metrics.clone()),
    );
    let (_keep, running) = tokio::sync::watch::channel(false);
    let report = dispatcher.run_cycle(&running).await.expect("dispatch");
    assert_eq!(report.failed, 3);

    // A scrape with a wrong token, then with the token.
    for (token, status) in [
        (format!("{METRICS_TOKEN}x"), StatusCode::UNAUTHORIZED),
        (METRICS_TOKEN.to_string(), StatusCode::OK),
    ] {
        let request = Request::get("/metrics")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .expect("request");
        let answer = cronchk::metrics::router(state.clone())
            .oneshot(request)
            .await
            .expect("response");
        assert_eq!(answer.status(), status);
    }
    let errors: Vec<String> = sqlx::query_scalar("SELECT last_error FROM deliveries")
        .fetch_all(pool)
        .await
        .expect("errors");
    assert!(
        errors.iter().all(|error| error.contains(RECEIVER)),
        "{errors:?}"
    );

    // The watchdog URL holds a key: a redirect, then an error status, and a
    // network error.
    let client = cronchk_providers::http_client_with_redirects(5).expect("client");
    let url = format!("{}/watchdog/{WATCHDOG_KEY}", server.uri());
    let mut watchdog = Watchdog::new(client.clone(), Target::Heartbeat { url });
    assert_eq!(
        watchdog.turn(&health).await,
        Turn::Failed("HTTP 500".to_string())
    );
    let url = format!("http://127.0.0.1:1/watchdog/{WATCHDOG_KEY}");
    let mut watchdog = Watchdog::new(client.clone(), Target::Heartbeat { url });
    assert!(matches!(watchdog.turn(&health).await, Turn::Failed(_)));
    let url = format!("{}/api/v1/ping/{WATCHDOG_CRONCHK_KEY}", server.uri());
    let target = Target::new(&url, "https://c.example.com");
    assert_eq!(target.kind(), "cronchk");
    let mut watchdog = Watchdog::new(client, target);
    assert_eq!(
        watchdog.turn(&health).await,
        Turn::Failed("the start ping: HTTP 401".to_string())
    );

    // The `starting` line of a config with secrets.
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://cronchk:{DATABASE_PASSWORD}@db.example.com:5432/cronchk\"\n\
             public_url = \"https://ops:{PUBLIC_URL_PASSWORD}@c.example.com\"\n\
             watchdog_url = \"https://hc.example.com/ping/{WATCHDOG_KEY}\"\n\
             metrics_listen = \"127.0.0.1:9464\"\n\
             metrics_token = \"{METRICS_TOKEN}\"\n\
             [providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\n"
        ),
        |_| None,
    )
    .expect("valid config");
    logs::log_starting(&config, &Filter::choose(&config.log_level, None));

    let session = user
        .cookie
        .trim_start_matches("cronchk_session=")
        .to_string();
    let telegram_secret = TELEGRAM_TOKEN.split(':').nth(1).expect("token part");
    let mut secrets: Vec<String> = [
        EMAIL,
        INVITED,
        WRONG_PASSWORD,
        PASSWORD,
        PASSWORD_AS_EMAIL,
        ORGANIZATION,
        SLUG,
        USER_NAME,
        KEY_NAME,
        CHANNEL_NAME,
        TELEGRAM_TOKEN,
        telegram_secret,
        RECEIVER,
        &RECEIVER[1..],
        JOB,
        MESSAGE,
        RUN_ID,
        RUN_ID_2,
        HOST,
        TAG,
        METADATA,
        WATCHDOG_KEY,
        WATCHDOG_CRONCHK_KEY,
        DATABASE_PASSWORD,
        PUBLIC_URL_PASSWORD,
        METRICS_TOKEN,
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    secrets.extend([session, invitation, key, fake_key]);
    secrets
}

/// Check that the log has none of the secrets, and that it has the lines
/// that show that each part of the flow wrote its log.
fn assert_no_secrets(log: &str, secrets: &[String]) {
    for secret in secrets {
        assert!(!secret.is_empty());
        assert!(
            !log.contains(secret.as_str()),
            "the log contains {secret:?}:\n{log}"
        );
    }
    for expected in [
        "starting",
        "db.example.com:5432/cronchk",
        "hc.example.com",
        "login_failed",
        "api_key_rejected",
        "invitation_created",
        "channel_tested",
        "checker cycle",
        "a delivery failed",
        "metrics_token_rejected",
        // The provider error is in the log, with the receiver replaced.
        "<receiver>",
        "the watchdog ping failed",
        "HTTP 500",
        "finished processing request",
        "sqlx::query",
    ] {
        assert!(log.contains(expected), "no {expected:?} in the log:\n{log}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_text_log_has_no_secrets(pool: PgPool) {
    let (buffer, _guard) = capture_logs(LogFormat::Text, "debug,cronchk=trace");
    let secrets = full_flow(&pool).await;
    let log = buffer.text();
    assert_no_secrets(&log, &secrets);
    // The spans of the background work and of the requests.
    for span in [
        "checker_cycle",
        "dispatch{delivery_id=",
        "watchdog_turn",
        "request{request_id=",
    ] {
        assert!(log.contains(span), "no {span} in the log:\n{log}");
    }
    assert!(!log.contains('\u{1b}'), "no colors");
}

/// The lines of a JSON log. Each line is one JSON object.
fn json_lines(buffer: &LogBuffer) -> Vec<Value> {
    let text = buffer.text();
    assert!(!text.is_empty(), "no log");
    text.lines()
        .map(|line| match serde_json::from_str::<Value>(line) {
            Ok(object) if object.is_object() => object,
            _ => panic!("not a JSON object: {line}"),
        })
        .collect()
}

/// Check the fields that each JSON line has.
fn assert_line_fields(line: &Value) {
    let timestamp = line["timestamp"].as_str().expect("timestamp");
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp).expect("RFC 3339 timestamp");
    assert_eq!(parsed.offset().local_minus_utc(), 0, "UTC: {timestamp}");
    assert!(timestamp.ends_with('Z'), "{timestamp}");
    let level = line["level"].as_str().expect("level");
    assert!(
        ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"].contains(&level),
        "{line:?}"
    );
    assert!(line["target"].is_string(), "{line:?}");
    // The event fields are at the top level, and there is no span list.
    assert!(line.get("fields").is_none(), "{line:?}");
    assert!(line.get("spans").is_none(), "{line:?}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_json_log_has_one_object_on_each_line_and_no_secrets(pool: PgPool) {
    let (buffer, _guard) = capture_logs(LogFormat::Json, "debug,cronchk=trace");
    let secrets = full_flow(&pool).await;
    assert_no_secrets(&buffer.text(), &secrets);
    let lines = json_lines(&buffer);
    for line in &lines {
        assert_line_fields(line);
        // sqlx writes its statement lines with `summary` and no `message`.
        if line["target"] == "sqlx::query" {
            assert!(line["summary"].is_string(), "{line:?}");
        } else {
            assert!(line["message"].is_string(), "{line:?}");
        }
    }
    // Each span of the background work, with its fields.
    let in_span = |name: &str| {
        lines
            .iter()
            .filter_map(|line| line.get("span"))
            .filter(|span| span["name"] == name)
            .cloned()
            .collect::<Vec<Value>>()
    };
    assert!(!in_span("checker_cycle").is_empty());
    assert!(!in_span("watchdog_turn").is_empty());
    let dispatch = in_span("dispatch");
    assert!(!dispatch.is_empty());
    for span in &dispatch {
        assert!(span["delivery_id"].is_i64(), "{span}");
        assert_eq!(span["provider"], "telegram", "{span}");
        assert!(span["attempt"].is_i64(), "{span}");
    }
    let requests = in_span("request");
    assert!(!requests.is_empty());
    for span in &requests {
        assert!(span["request_id"].is_string(), "{span}");
        assert!(span["method"].is_string(), "{span}");
        assert!(span["route"].is_string(), "{span}");
    }
    // The field `delivery` has the name `delivery_id` now.
    let failed = lines
        .iter()
        .find(|line| line["message"] == "a delivery failed")
        .expect("a failed delivery");
    assert!(failed["delivery_id"].is_i64(), "{failed:?}");
    assert!(failed.get("delivery").is_none(), "{failed:?}");
    assert_eq!(failed["provider"], "telegram");
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|e| e.contains("<receiver>")),
        "{failed:?}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_json_line_has_a_timestamp_a_level_and_a_message(pool: PgPool) {
    let (buffer, _guard) = capture_logs(LogFormat::Json, "info,cronchk=trace");
    let app = app(&pool, "");
    sign_up(&app, EMAIL, ORGANIZATION).await;
    let failed = send(
        &app,
        "POST",
        "/login",
        &[],
        Some(&[("email", EMAIL), ("password", WRONG_PASSWORD)]),
        Some("198.51.100.20:1000"),
    )
    .await;
    assert_eq!(failed.status, StatusCode::UNAUTHORIZED);
    let request_id = failed.headers["x-request-id"].to_str().expect("header");
    let lines = json_lines(&buffer);
    assert!(lines.len() >= 3, "{lines:?}");
    for line in &lines {
        assert_line_fields(line);
        assert!(line["message"].is_string(), "{line:?}");
    }
    // The security event has the request id as a field, and in its span.
    let event = lines
        .iter()
        .find(|line| line["event"] == "login_failed")
        .expect("login_failed");
    assert_eq!(event["target"], "security");
    assert_eq!(event["level"], "WARN");
    assert_eq!(event["message"], "a log-in failed");
    assert_eq!(event["request_id"], request_id);
    assert_eq!(event["span"]["name"], "request");
    assert_eq!(event["span"]["request_id"], request_id);
    assert_eq!(event["span"]["route"], "/login");
    // The response line is in the request span too.
    assert!(lines.iter().any(|line| {
        line["message"] == "finished processing request"
            && line["span"]["request_id"] == request_id
            && line["status"] == 401
    }));
}

/// The `X-Request-Id` of an answer.
fn request_id_of(answer: &common::Answer) -> String {
    answer
        .headers
        .get("x-request-id")
        .expect("X-Request-Id in the answer")
        .to_str()
        .expect("text")
        .to_string()
}

fn is_new_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_request_with_no_header_gets_a_new_id(pool: PgPool) {
    let app = app_with(&pool, "trusted_proxies = [\"10.0.0.0/8\"]\n");
    let mut ids = Vec::new();
    // Each kind of answer has the header: a health check, a page, the 404
    // page, an API error and a refused form post.
    for (method, path) in [
        ("GET", "/livez"),
        ("GET", "/login"),
        ("GET", "/no-such-page"),
        ("POST", "/api/v1/ping"),
        ("GET", "/api/nothing"),
    ] {
        let answer = send(&app, method, path, &[], None, Some("10.0.0.2:1000")).await;
        let id = request_id_of(&answer);
        assert!(is_new_id(&id), "{path}: {id}");
        ids.push(id);
    }
    let refused = send(
        &app,
        "POST",
        "/logout",
        &[("sec-fetch-site", "cross-site")],
        None,
        None,
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    ids.push(request_id_of(&refused));
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 6, "each request gets its own id");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_trusted_proxy_keeps_its_id_and_another_client_does_not(pool: PgPool) {
    let (buffer, _guard) = capture_logs(LogFormat::Text, "info");
    let app = app(&pool, "trusted_proxies = [\"10.0.0.0/8\"]\n");
    let proxy_id = "proxy-id_1.2-3";
    let login = |peer: &'static str| {
        let app = app.clone();
        async move {
            send(
                &app,
                "POST",
                "/login",
                &[("x-request-id", proxy_id)],
                Some(&[("email", EMAIL), ("password", WRONG_PASSWORD)]),
                Some(peer),
            )
            .await
        }
    };
    // The trusted proxy: the answer, the request span and the security
    // event have its id.
    let proxied = login("10.0.0.2:1000").await;
    assert_eq!(proxied.status, StatusCode::UNAUTHORIZED);
    assert_eq!(request_id_of(&proxied), proxy_id);
    let log = buffer.text();
    assert!(
        log.contains(&format!(
            "request{{request_id={proxy_id} method=POST route=\"/login\"}}"
        )),
        "{log}"
    );
    assert!(
        log.contains(&format!("event=\"login_failed\" request_id={proxy_id}")),
        "{log}"
    );
    // Another client: a new id.
    let direct = login("203.0.113.5:1000").await;
    assert_eq!(direct.status, StatusCode::UNAUTHORIZED);
    let id = request_id_of(&direct);
    assert!(is_new_id(&id), "{id}");
    assert_eq!(
        buffer.text().matches(proxy_id).count(),
        log.matches(proxy_id).count()
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_id_from_a_trusted_proxy_is_not_kept(pool: PgPool) {
    let app = app_with(&pool, "trusted_proxies = [\"10.0.0.0/8\"]\n");
    let long = "a".repeat(65);
    for bad in ["has space", "a/b", "quote\"d", "semi;colon", long.as_str()] {
        let answer = send(
            &app,
            "GET",
            "/livez",
            &[("x-request-id", bad)],
            None,
            Some("10.0.0.2:1000"),
        )
        .await;
        let id = request_id_of(&answer);
        assert!(is_new_id(&id), "{bad}: {id}");
    }
    // Two headers are not clear: a new id.
    let answer = send(
        &app,
        "GET",
        "/livez",
        &[("x-request-id", "one"), ("x-request-id", "two")],
        None,
        Some("10.0.0.2:1000"),
    )
    .await;
    assert!(is_new_id(&request_id_of(&answer)));
    // The longest safe id is kept.
    let longest = "b".repeat(64);
    let answer = send(
        &app,
        "GET",
        "/livez",
        &[("x-request-id", longest.as_str())],
        None,
        Some("10.0.0.2:1000"),
    )
    .await;
    assert_eq!(request_id_of(&answer), longest);
}

#[test]
fn the_starting_line_has_the_settings_and_no_secrets() {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://cronchk:{DATABASE_PASSWORD}@db.example.com:6432/cronchk?sslmode=require&password={DATABASE_PASSWORD}\"\n\
             public_url = \"https://ops:{PUBLIC_URL_PASSWORD}@c.example.com/\"\n\
             api_url = \"https://ops:{PUBLIC_URL_PASSWORD}@api.example.com/\"\n\
             terms_url = \"https://c.example.com/terms/\"\n\
             listen = \"127.0.0.1:9000\"\n\
             watchdog_url = \"https://hc.example.com/ping/{WATCHDOG_KEY}?key={WATCHDOG_KEY}\"\n\
             signup = \"open\"\n\
             trusted_proxies = [\"10.0.0.0/8\", \"192.168.1.7\"]\n\
             log_format = \"json\"\n\
             log_level = \"info,security=warn\"\n\
             metrics_listen = \"127.0.0.1:9464\"\n\
             metrics_token = \"{METRICS_TOKEN}\"\n\
             max_jobs_per_organization = 7\n\
             retention_days = 30\n\
             [providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\n"
        ),
        |_| None,
    )
    .expect("valid config");
    let buffer = LogBuffer::default();
    let subscriber = logs::subscriber(
        LogFormat::Json,
        tracing_subscriber::EnvFilter::new("info"),
        buffer.clone(),
        false,
    );
    tracing::subscriber::with_default(subscriber, || {
        logs::log_starting(&config, &Filter::choose(&config.log_level, None));
        logs::log_starting(&config, &Filter::choose(&config.log_level, Some("debug")));
    });
    let lines = json_lines(&buffer);
    assert_eq!(lines.len(), 2);
    let line = &lines[0];
    assert_eq!(line["message"], "starting");
    assert_eq!(line["level"], "INFO");
    assert_eq!(line["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(line["listen"], "127.0.0.1:9000");
    assert_eq!(line["public_url"], "https://c.example.com");
    assert_eq!(line["api_url"], "https://api.example.com");
    assert_eq!(line["terms"], "set");
    assert_eq!(line["privacy"], "off");
    assert_eq!(line["database"], "db.example.com:6432/cronchk");
    assert_eq!(line["watchdog"], "hc.example.com");
    assert_eq!(line["signup"], "open");
    assert_eq!(line["rate_limit_per_second"], 20);
    assert_eq!(line["check_interval_seconds"], 5);
    assert_eq!(line["trusted_proxies"], "10.0.0.0/8,192.168.1.7/32");
    assert_eq!(line["metrics_listen"], "127.0.0.1:9464");
    assert_eq!(line["metrics_auth"], "token");
    assert_eq!(line["providers"], "telegram");
    assert_eq!(line["max_jobs_per_organization"], 7);
    assert_eq!(line["max_open_runs_per_job"], 100);
    assert_eq!(line["max_channels_per_organization"], 50);
    assert_eq!(line["max_deliveries_per_organization_per_day"], 5000);
    assert_eq!(line["retention_days"], 30);
    assert_eq!(line["log_format"], "json");
    assert_eq!(line["log_level"], "info,security=warn");
    assert_eq!(line["log_level_source"], "log_level");
    assert_eq!(lines[1]["log_level"], "debug");
    assert_eq!(lines[1]["log_level_source"], "RUST_LOG");
    let text = buffer.text();
    for secret in [
        DATABASE_PASSWORD,
        PUBLIC_URL_PASSWORD,
        WATCHDOG_KEY,
        TELEGRAM_TOKEN,
        METRICS_TOKEN,
        "sslmode",
        "ops:",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}
