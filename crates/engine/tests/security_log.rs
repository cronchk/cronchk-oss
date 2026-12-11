//! Tests for the security events in the log (security finding F05): the
//! events are there, and they hold no secret and no email address.

mod common;

use axum::http::StatusCode;
use common::{LogBuffer, PASSWORD, app, send, sign_up};
use sqlx::PgPool;

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn security_events_are_logged_with_no_secrets(pool: PgPool) {
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = app(&pool, "");
    let user = sign_up(&app, "ana@example.com", "Acme").await;
    let wrong = "a wrong password 42";
    let failed = send(
        &app,
        "POST",
        "/login",
        &[],
        Some(&[("email", "ana@example.com"), ("password", wrong)]),
        Some("198.51.100.20:1000"),
    )
    .await;
    assert_eq!(failed.status, StatusCode::UNAUTHORIZED);
    let ok = send(
        &app,
        "POST",
        "/login",
        &[],
        Some(&[("email", "ana@example.com"), ("password", PASSWORD)]),
        Some("198.51.100.20:1000"),
    )
    .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    let fake_key = format!("ck_{}", "a".repeat(40));
    let rejected = send(
        &app,
        "POST",
        &format!("/api/v1/ping/{fake_key}"),
        &[],
        None,
        Some("198.51.100.21:1000"),
    )
    .await;
    assert_eq!(rejected.status, StatusCode::UNAUTHORIZED);
    let key_page = user.post(&app, "/o/acme/keys", &[("name", "k")]).await;
    let start = key_page.body.find("ck_").expect("new key");
    let real_key: String = key_page.body[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();

    let log = buffer.text();
    for event in [
        "signup",
        "login_failed",
        "login_succeeded",
        "api_key_rejected",
        "api_key_created",
    ] {
        assert!(
            log.contains(&format!("event=\"{event}\"")),
            "no {event} in:\n{log}"
        );
    }
    assert!(log.contains(&cronchk::security::account_tag("ana@example.com")));
    assert!(
        log.contains("198.51.100.20"),
        "the client address of the log-in"
    );
    for secret in [
        "ana@example.com",
        wrong,
        PASSWORD,
        fake_key.as_str(),
        real_key.as_str(),
    ] {
        assert!(!log.contains(secret), "the log contains {secret:?}:\n{log}");
    }
    let session_token = user.cookie.trim_start_matches("cronchk_session=");
    assert!(!log.contains(session_token));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_flood_of_refused_log_ins_writes_one_line(pool: PgPool) {
    let buffer = LogBuffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let app = app(&pool, "");
    // 10 attempts pass the limit of the client address; 20 more are refused.
    for number in 0..30 {
        let email = format!("user{number}@example.com");
        let answer = send(
            &app,
            "POST",
            "/login",
            &[],
            Some(&[("email", email.as_str()), ("password", "wrong password 1")]),
            Some("198.51.100.30:1000"),
        )
        .await;
        let expected = if number < 10 {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(answer.status, expected, "attempt {number}");
    }
    let log = buffer.text();
    assert_eq!(log.matches("event=\"login_limited\"").count(), 1, "{log}");
    assert_eq!(log.matches("event=\"login_failed\"").count(), 10, "{log}");
}
