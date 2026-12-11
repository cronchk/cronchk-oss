//! Tests for sign-up, log-in, log-out, sessions, cross-origin refusal, the
//! rate limit and the profile page.

use std::net::SocketAddr;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use cronchk::config::Config;
use cronchk::server::{AppState, router};
use cronchk::users;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery";

/// The config line for open sign-up. Tests that need a user with a session
/// sign up on the web with it. With `invite_only` (the default), only an
/// invitation gives a web sign-up.
const OPEN: &str = "signup = \"open\"\n";

fn app(pool: &PgPool, extra_config: &str) -> Router {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n{extra_config}"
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

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: String,
}

impl Answer {
    /// The session token in the `Set-Cookie` header, if any.
    fn session_token(&self) -> Option<String> {
        let cookie = self.headers.get(header::SET_COOKIE)?.to_str().ok()?;
        let value = cookie.strip_prefix("cronchk_session=")?.split(';').next()?;
        (!value.is_empty()).then(|| value.to_string())
    }

    fn location(&self) -> &str {
        self.headers
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
    }
}

/// A request to the router. `peer` is the TCP peer address.
async fn send(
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

fn signup_form<'a>(
    name: &'a str,
    email: &'a str,
    organization: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("name", name),
        ("email", email),
        ("password", PASSWORD),
        ("language", "en-US"),
        ("organization", organization),
    ]
}

async fn sign_up(app: &Router, email: &str, organization: &str) -> Answer {
    send(
        app,
        "POST",
        "/signup",
        &[],
        Some(&signup_form("Ana", email, organization)),
        None,
    )
    .await
}

/// Make a user, its organization and the owner membership as
/// `cronchk create-user` does: with no web sign-up and no session.
async fn create_user(pool: &PgPool, email: &str, organization: &str) {
    users::create_user(
        pool,
        &users::SignupInput {
            name: "Ana".to_string(),
            email: email.to_string(),
            password: PASSWORD.to_string(),
            language: "en-US".to_string(),
            organization: organization.to_string(),
        },
    )
    .await
    .expect("create the user");
}

async fn log_in(app: &Router, email: &str, password: &str, peer: Option<&str>) -> Answer {
    send(
        app,
        "POST",
        "/login",
        &[],
        Some(&[("email", email), ("password", password)]),
        peer,
    )
    .await
}

fn cookie(token: &str) -> String {
    format!("cronchk_session={token}")
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_open_sign_up_creates_the_user_the_organization_and_a_session(pool: PgPool) {
    let app = app(&pool, OPEN);
    let answer = sign_up(&app, "Ana@Example.com", "Acme Corp").await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    assert_eq!(answer.location(), "/");
    let token = answer.session_token().expect("session cookie");
    let set_cookie = answer.headers[header::SET_COOKIE].to_str().expect("cookie");
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("Secure"));
    let role: String = sqlx::query_scalar(
        "SELECT m.role FROM memberships m JOIN users u ON u.id = m.user_id
         JOIN organizations o ON o.id = m.organization_id
         WHERE u.email = 'ana@example.com' AND o.slug = 'acme-corp'",
    )
    .fetch_one(&pool)
    .await
    .expect("owner membership");
    assert_eq!(role, "owner");
    // The database keeps the hash of the token only.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM sessions")
        .fetch_one(&pool)
        .await
        .expect("session");
    assert_eq!(stored, Sha256::digest(token.as_bytes()).to_vec());
    // The start page shows the user and the organization.
    let home = send(&app, "GET", "/", &[("cookie", &cookie(&token))], None, None).await;
    assert!(home.body.contains("Hello, Ana"), "{}", home.body);
    assert!(home.body.contains("href=\"/o/acme-corp\""));
    // A second organization with the same name gets another slug.
    sign_up(&app, "bia@example.com", "Acme Corp").await;
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM organizations WHERE slug = 'acme-corp-2'"
        )
        .await,
        1
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn invite_only_needs_an_invitation_also_for_the_first_user(pool: PgPool) {
    let app = app(&pool, "");
    // No user: the page tells the operator to run `cronchk create-user`.
    let page = send(&app, "GET", "/signup", &[], None, None).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("cronchk create-user"), "{}", page.body);
    assert!(!page.body.contains("name=\"organization\""));
    let refused = sign_up(&app, "first@example.com", "Acme").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(refused.body.contains("cronchk create-user"));
    assert!(refused.session_token().is_none());
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 0);
    // The operator makes the first user. It gets no session.
    create_user(&pool, "first@example.com", "Acme").await;
    assert_eq!(count(&pool, "SELECT count(*) FROM sessions").await, 0);
    let page = send(&app, "GET", "/signup", &[], None, None).await;
    assert!(page.body.contains("only with an invitation"));
    assert!(!page.body.contains("cronchk create-user"));
    assert!(!page.body.contains("name=\"organization\""));
    let refused = sign_up(&app, "second@example.com", "Other").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(refused.body.contains("only with an invitation"));
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 1);
    // The first user logs in and owns the organization.
    let logged_in = log_in(&app, "first@example.com", PASSWORD, None).await;
    assert_eq!(logged_in.status, StatusCode::SEE_OTHER);
    let token = logged_in.session_token().expect("session");
    let home = send(&app, "GET", "/", &[("cookie", &cookie(&token))], None, None).await;
    assert!(home.body.contains("href=\"/o/acme\""), "{}", home.body);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn create_user_works_in_both_modes_and_when_users_exist(pool: PgPool) {
    // Open sign-up: a web user first, then a user from the command.
    let app = app(&pool, OPEN);
    sign_up(&app, "web@example.com", "Acme").await;
    create_user(&pool, "ops@example.com", "Acme").await;
    let slug: String = sqlx::query_scalar(
        "SELECT o.slug FROM memberships m JOIN users u ON u.id = m.user_id
         JOIN organizations o ON o.id = m.organization_id
         WHERE u.email = 'ops@example.com' AND m.role = 'owner'",
    )
    .fetch_one(&pool)
    .await
    .expect("owner membership");
    assert_eq!(slug, "acme-2");
    // An email in use fails, also with another case.
    let taken = users::create_user(
        &pool,
        &users::SignupInput {
            name: "Ana".to_string(),
            email: "OPS@example.com".to_string(),
            password: PASSWORD.to_string(),
            language: "en-US".to_string(),
            organization: "Other".to_string(),
        },
    )
    .await;
    assert!(matches!(taken, Err(users::SignupError::EmailTaken)));
    assert_eq!(count(&pool, "SELECT count(*) FROM organizations").await, 2);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn sign_up_errors_show_the_form_again(pool: PgPool) {
    let app = app(&pool, OPEN);
    let short = send(
        &app,
        "POST",
        "/signup",
        &[],
        Some(&[
            ("name", "Ana"),
            ("email", "ana@example.com"),
            ("password", "short"),
            ("language", "pt-BR"),
            ("organization", "Acme"),
        ]),
        None,
    )
    .await;
    assert_eq!(short.status, StatusCode::UNPROCESSABLE_ENTITY);
    // The form comes back in the chosen language, with the values.
    assert!(
        short
            .body
            .contains("A senha deve ter 10 caracteres ou mais.")
    );
    assert!(short.body.contains("value=\"ana@example.com\""));
    assert!(
        !short.body.contains("short"),
        "the password is not shown again"
    );
    sign_up(&app, "ana@example.com", "Acme").await;
    let taken = sign_up(&app, "ANA@example.com", "Acme").await;
    assert_eq!(taken.status, StatusCode::CONFLICT);
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn log_in_and_log_out(pool: PgPool) {
    let app = app(&pool, OPEN);
    sign_up(&app, "ana@example.com", "Acme").await;
    let wrong = log_in(&app, "ana@example.com", "wrong password!", None).await;
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    assert!(
        wrong
            .body
            .contains("The email address or the password is not correct.")
    );
    assert!(wrong.session_token().is_none());
    let unknown = log_in(&app, "nobody@example.com", PASSWORD, None).await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED);
    let ok = log_in(&app, " ANA@example.com ", PASSWORD, None).await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    let token = ok.session_token().expect("session");
    let profile = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(profile.status, StatusCode::OK);
    let out = send(
        &app,
        "POST",
        "/logout",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    assert!(
        out.headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    let after = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(after.status, StatusCode::SEE_OTHER);
    assert_eq!(after.location(), "/login");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_ended_session_goes_to_the_log_in_page(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    sqlx::query("UPDATE sessions SET expires_at = clock_timestamp() - interval '1 second'")
        .execute(&pool)
        .await
        .expect("end session");
    let answer = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), "/login");
    // A session lasts 30 days.
    let days: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::float8 / 86400 FROM sessions",
    )
    .fetch_one(&pool)
    .await
    .expect("session");
    assert!(days < 0.0, "the test moved the end into the past");
    let fresh = users::create_session(&pool, 1).await.expect("session");
    assert!(!fresh.is_empty());
    let days: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::float8 / 86400 FROM sessions
         WHERE expires_at > clock_timestamp()",
    )
    .fetch_one(&pool)
    .await
    .expect("session");
    assert!((29.9..=30.1).contains(&days), "{days}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn cross_origin_form_posts_are_refused(pool: PgPool) {
    let app = app(&pool, OPEN);
    sign_up(&app, "ana@example.com", "Acme").await;
    let form: &[(&str, &str)] = &[("email", "ana@example.com"), ("password", PASSWORD)];
    for headers in [
        vec![("sec-fetch-site", "cross-site")],
        vec![("sec-fetch-site", "same-site")],
        vec![("origin", "https://evil.example")],
    ] {
        let answer = send(&app, "POST", "/login", &headers, Some(form), None).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{headers:?}");
        assert!(answer.session_token().is_none());
    }
    for headers in [
        vec![("sec-fetch-site", "same-origin")],
        vec![("origin", "https://c.example.com")],
        vec![],
    ] {
        let answer = send(&app, "POST", "/login", &headers, Some(form), None).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{headers:?}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn log_in_attempts_have_a_limit_for_each_client_address(pool: PgPool) {
    let app = app(&pool, "");
    // A new email address for each attempt, so that only the address limit
    // counts (each account has its own limit too).
    let attempt = |n: u32, peer: &'static str| {
        let app = app.clone();
        async move {
            log_in(
                &app,
                &format!("x{n}@example.com"),
                "wrong password",
                Some(peer),
            )
            .await
        }
    };
    for n in 1..=10 {
        assert_eq!(
            attempt(n, "198.51.100.1:4000").await.status,
            StatusCode::UNAUTHORIZED,
            "attempt {n}"
        );
    }
    let refused = attempt(11, "198.51.100.1:4001").await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(refused.headers[header::RETRY_AFTER], "60");
    // Another client address has its own limit.
    assert_eq!(
        attempt(12, "198.51.100.2:4000").await.status,
        StatusCode::UNAUTHORIZED
    );
    // With no trusted proxy, X-Forwarded-For does not give another address.
    let forwarded = send(
        &app,
        "POST",
        "/login",
        &[("x-forwarded-for", "203.0.113.9")],
        Some(&[("email", "x13@example.com"), ("password", "wrong password")]),
        Some("198.51.100.1:4002"),
    )
    .await;
    assert_eq!(forwarded.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_trusted_proxy_gives_the_client_address(pool: PgPool) {
    let app = app(&pool, "trusted_proxies = [\"10.0.0.0/8\"]\n");
    let attempt = |client: &'static str, n: u32| {
        let app = app.clone();
        async move {
            let email = format!("x{n}@example.com");
            send(
                &app,
                "POST",
                "/login",
                &[("x-forwarded-for", client)],
                Some(&[("email", email.as_str()), ("password", "wrong password")]),
                Some("10.0.0.5:4000"),
            )
            .await
            .status
        }
    };
    for n in 0..10 {
        assert_eq!(attempt("203.0.113.1", n).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        attempt("203.0.113.1", 10).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    // Another client behind the same proxy has its own limit.
    assert_eq!(attempt("203.0.113.2", 11).await, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn sign_up_attempts_have_a_limit_too(pool: PgPool) {
    let app = app(&pool, OPEN);
    let form = signup_form("Ana", "bad email", "Acme");
    for _ in 0..10 {
        let answer = send(
            &app,
            "POST",
            "/signup",
            &[],
            Some(&form),
            Some("198.51.100.7:1"),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let answer = send(
        &app,
        "POST",
        "/signup",
        &[],
        Some(&form),
        Some("198.51.100.7:1"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_profile_changes_the_name_the_language_and_the_password(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let other = log_in(&app, "ana@example.com", PASSWORD, None)
        .await
        .session_token()
        .expect("second session");
    let me = cookie(&token);
    let saved = send(
        &app,
        "POST",
        "/profile",
        &[("cookie", &me)],
        Some(&[("name", "Ana Souza"), ("language", "pt-BR")]),
        None,
    )
    .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER);
    // The user language wins over Accept-Language.
    let page = send(
        &app,
        "GET",
        "/profile?saved=profile",
        &[("cookie", &me), ("accept-language", "en-US")],
        None,
        None,
    )
    .await;
    assert!(page.body.contains("<html lang=\"pt-BR\">"));
    assert!(page.body.contains("O perfil foi salvo."));
    assert!(page.body.contains("value=\"Ana Souza\""));
    let bad_name = send(
        &app,
        "POST",
        "/profile",
        &[("cookie", &me)],
        Some(&[("name", " "), ("language", "pt-BR")]),
        None,
    )
    .await;
    assert_eq!(bad_name.status, StatusCode::UNPROCESSABLE_ENTITY);
    // A wrong current password changes nothing.
    let wrong = send(
        &app,
        "POST",
        "/profile/password",
        &[("cookie", &me)],
        Some(&[
            ("current", "not the password"),
            ("new", "a new password 123"),
        ]),
        None,
    )
    .await;
    assert_eq!(wrong.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(wrong.body.contains("A senha atual não está correta."));
    let changed = send(
        &app,
        "POST",
        "/profile/password",
        &[("cookie", &me)],
        Some(&[("current", PASSWORD), ("new", "a new password 123")]),
        None,
    )
    .await;
    assert_eq!(changed.status, StatusCode::SEE_OTHER);
    // All the old sessions are closed; the browser gets a new one.
    let closed = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&other))],
        None,
        None,
    )
    .await;
    assert_eq!(closed.status, StatusCode::SEE_OTHER);
    let old = send(&app, "GET", "/profile", &[("cookie", &me)], None, None).await;
    assert_eq!(old.status, StatusCode::SEE_OTHER);
    let fresh = changed.session_token().expect("new session");
    let kept = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&fresh))],
        None,
        None,
    )
    .await;
    assert_eq!(kept.status, StatusCode::OK);
    assert_eq!(
        log_in(&app, "ana@example.com", PASSWORD, None).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        log_in(&app, "ana@example.com", "a new password 123", None)
            .await
            .status,
        StatusCode::SEE_OTHER
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_profile_needs_a_session(pool: PgPool) {
    let app = app(&pool, "");
    let answer = send(&app, "GET", "/profile", &[], None, None).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), "/login");
    let post = send(
        &app,
        "POST",
        "/profile",
        &[],
        Some(&[("name", "X"), ("language", "en-US")]),
        None,
    )
    .await;
    assert_eq!(post.status, StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn password_changes_have_a_limit_for_each_user(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let me = cookie(&token);
    for attempt in 1..=10 {
        let answer = send(
            &app,
            "POST",
            "/profile/password",
            &[("cookie", &me)],
            Some(&[("current", "wrong guess"), ("new", "a new password 123")]),
            None,
        )
        .await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "attempt {attempt}"
        );
    }
    let refused = send(
        &app,
        "POST",
        "/profile/password",
        &[("cookie", &me)],
        Some(&[("current", PASSWORD), ("new", "a new password 123")]),
        None,
    )
    .await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_sign_up_post_with_a_session_makes_no_account(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let answer = send(
        &app,
        "POST",
        "/signup",
        &[("cookie", &cookie(&token))],
        Some(&signup_form("Bia", "bia@example.com", "Other")),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert!(answer.session_token().is_none());
    assert_eq!(count(&pool, "SELECT count(*) FROM users").await, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_log_in_closes_the_old_session_of_the_browser(pool: PgPool) {
    let app = app(&pool, OPEN);
    let old = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let answer = send(
        &app,
        "POST",
        "/login",
        &[("cookie", &cookie(&old))],
        Some(&[("email", "ana@example.com"), ("password", PASSWORD)]),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let after = send(
        &app,
        "GET",
        "/profile",
        &[("cookie", &cookie(&old))],
        None,
        None,
    )
    .await;
    assert_eq!(
        after.status,
        StatusCode::SEE_OTHER,
        "the old session is closed"
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM sessions").await, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn error_pages_show_the_user_navigation(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let answer = send(
        &app,
        "GET",
        "/no-such-page",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(
        answer.body.contains("action=\"/logout\""),
        "{}",
        answer.body
    );
    assert!(!answer.body.contains("href=\"/signup\""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_failed_profile_save_keeps_the_chosen_language(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let answer = send(
        &app,
        "POST",
        "/profile",
        &[("cookie", &cookie(&token))],
        Some(&[("name", ""), ("language", "pt-BR")]),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer.body.contains("<option value=\"pt-BR\" selected>"),
        "{}",
        answer.body
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_log_in_removes_the_ended_sessions_of_all_users(pool: PgPool) {
    let app = app(&pool, OPEN);
    sign_up(&app, "ana@example.com", "Acme").await;
    sign_up(&app, "bia@example.com", "Other").await;
    sqlx::query(
        "UPDATE sessions SET expires_at = clock_timestamp() - interval '1 second'
         WHERE user_id = (SELECT id FROM users WHERE email = 'bia@example.com')",
    )
    .execute(&pool)
    .await
    .expect("end session");
    log_in(&app, "ana@example.com", PASSWORD, None).await;
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM sessions WHERE expires_at <= clock_timestamp()"
        )
        .await,
        0
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn log_in_attempts_have_a_limit_for_each_account(pool: PgPool) {
    let app = app(&pool, OPEN);
    sign_up(&app, "ana@example.com", "Acme").await;
    for attempt in 0..10 {
        let peer = format!("198.51.100.{}:4000", attempt + 1);
        let answer = log_in(&app, "ana@example.com", "wrong password", Some(&peer)).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "attempt {attempt}");
    }
    // A new address does not help: the account has used its attempts.
    let refused = log_in(
        &app,
        "ANA@example.com",
        PASSWORD,
        Some("198.51.100.99:4000"),
    )
    .await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_closed_sign_up_shows_its_text_once(pool: PgPool) {
    let app = app(&pool, "");
    let refused = sign_up(&app, "first@example.com", "Acme").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body.matches("cronchk create-user").count(), 1);
    create_user(&pool, "first@example.com", "Acme").await;
    let refused = sign_up(&app, "second@example.com", "Other").await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body.matches("only with an invitation").count(), 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_very_long_email_fails_with_no_limiter_key(pool: PgPool) {
    let app = app(&pool, "");
    let long = format!("{}@example.com", "a".repeat(300));
    // From many addresses: the account limit never counts this email.
    for n in 0..12 {
        let peer = format!("198.51.100.{}:1", n + 1);
        let answer = log_in(&app, &long, "wrong password", Some(&peer)).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "attempt {n}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_log_in_that_crosses_a_password_change_opens_no_session(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let login = users::authenticate(&pool, "ana@example.com", PASSWORD)
        .await
        .expect("query")
        .expect("valid password");
    // The password changes after the check and before the session.
    let changed = send(
        &app,
        "POST",
        "/profile/password",
        &[("cookie", &cookie(&token))],
        Some(&[("current", PASSWORD), ("new", "a new password 123")]),
        None,
    )
    .await;
    assert_eq!(changed.status, StatusCode::SEE_OTHER);
    let session = users::create_login_session(&pool, &login)
        .await
        .expect("query");
    assert_eq!(session, None);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_closed_sign_up_with_bad_input_shows_the_closed_page(pool: PgPool) {
    let app = app(&pool, "");
    create_user(&pool, "first@example.com", "Acme").await;
    let answer = send(
        &app,
        "POST",
        "/signup",
        &[],
        Some(&signup_form("", "not an email", "")),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(answer.body.contains("only with an invitation"));
    assert!(!answer.body.contains("name=\"organization\""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_too_many_page_shows_the_user_navigation(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let me = cookie(&token);
    let mut last = None;
    for _ in 0..11 {
        last = Some(
            send(
                &app,
                "POST",
                "/profile/password",
                &[("cookie", &me)],
                Some(&[("current", "wrong guess"), ("new", "a new password 123")]),
                None,
            )
            .await,
        );
    }
    let last = last.expect("answer");
    assert_eq!(last.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(last.body.contains("action=\"/logout\""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_form_or_query_gets_an_html_page(pool: PgPool) {
    let app = app(&pool, OPEN);
    let token = sign_up(&app, "ana@example.com", "Acme")
        .await
        .session_token()
        .expect("session");
    let response = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header(header::CONTENT_TYPE, "text/plain")
                .body(Body::from("email=x"))
                .expect("request"),
        )
        .await
        .expect("response");
    // A form with another content type: 415.
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert!(String::from_utf8_lossy(&bytes).contains("The request is not valid"));
    let page = send(
        &app,
        "GET",
        "/profile?saved=a&saved=b",
        &[("cookie", &cookie(&token))],
        None,
        None,
    )
    .await;
    assert_eq!(page.status, StatusCode::OK);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn of_two_password_changes_from_one_password_only_the_first_works(pool: PgPool) {
    let app = app(&pool, OPEN);
    sign_up(&app, "ana@example.com", "Acme").await;
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users")
        .fetch_one(&pool)
        .await
        .expect("user");
    let first = users::change_password(&pool, user_id, PASSWORD, "first new password").await;
    assert!(first.is_ok());
    let second = users::change_password(&pool, user_id, PASSWORD, "second new password").await;
    assert!(matches!(
        second,
        Err(users::PasswordChangeError::WrongPassword)
    ));
    // One session remains: the one that the first change opened.
    assert_eq!(count(&pool, "SELECT count(*) FROM sessions").await, 1);
    assert_eq!(
        log_in(&app, "ana@example.com", "first new password", None)
            .await
            .status,
        StatusCode::SEE_OTHER
    );
}
