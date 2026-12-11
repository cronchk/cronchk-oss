//! Tests for the webapp base: the render test, the translations, the
//! security headers and the static files.
//!
//! Each later task adds its pages to `PAGES`.

mod common;

use std::collections::BTreeSet;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, header};
use cronchk::config::Config;
use cronchk::i18n::{LANGUAGES, file_keys};
use cronchk::server::{AppState, router};
use cronchk::web::CONTENT_SECURITY_POLICY_VALUE;
use sqlx::PgPool;
use tower::ServiceExt;

/// The pages of the render test: the path and the status of the answer.
const PAGES: &[(&str, u16)] = &[
    ("/", 200),
    ("/no-such-page", 404),
    ("/login", 200),
    ("/signup", 200),
    // The link page of a receiver confirmation, with a token that does not
    // exist. `tests/receivers.rs` renders the page of a real link in each
    // language.
    ("/confirm/abcdefghijklmnopqrstuvwxyz234567abcdefgh", 404),
];

/// The pages for a user with a session.
const USER_PAGES: &[(&str, u16)] = &[
    ("/", 200),
    ("/profile", 200),
    ("/organizations/new", 200),
    // `{org}`: the slug `org-<language>` of the organization that
    // `common::sign_up_in` creates for the user of each language.
    ("/o/{org}", 200),
    ("/o/{org}/members", 200),
    ("/o/{org}/keys", 200),
    ("/o/{org}/alerts", 200),
    // `{job}`: a job with a failed run, an open run and a Failed alert.
    ("/o/{org}/jobs/{job}", 200),
    ("/o/{org}/channels", 200),
    ("/o/{org}/settings", 200),
];

/// The Fluent files of the engine.
const FLUENT_FILES: &[&str] = &["webapp.ftl", "alerts.ftl"];

fn app(pool: &PgPool) -> Router {
    let config = Config::from_toml(
        "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n",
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

async fn get(app: &Router, path: &str, headers: &[(&str, &str)]) -> Answer {
    let mut request = Request::get(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    Answer {
        status,
        headers,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// Check that a page has no raw Fluent key and no value that Fluent could
/// not fill.
fn assert_translated(path: &str, language: &str, html: &str) {
    for file in FLUENT_FILES {
        for key in file_keys(language, file) {
            assert!(
                !html.contains(&key),
                "{path} ({language}) shows the raw key {key}"
            );
        }
    }
    assert!(
        !html.contains("{$"),
        "{path} ({language}) has an unfilled value"
    );
    assert!(
        !html.contains(['\u{2068}', '\u{2069}']),
        "{path} ({language}) has isolation marks"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_page_renders_in_each_language(pool: PgPool) {
    let app = app(&pool);
    for (path, status) in PAGES {
        for language in LANGUAGES {
            let answer = get(&app, path, &[("accept-language", language)]).await;
            assert_eq!(answer.status.as_u16(), *status, "{path} ({language})");
            assert!(
                answer.body.contains(&format!("<html lang=\"{language}\">")),
                "{path} ({language})"
            );
            assert_translated(path, language, &answer.body);
        }
    }
    // With `invite_only` and no user, `/signup` shows the create-user hint.
    // The form shows only with open sign-up.
    let open = common::app(&pool, "");
    for language in LANGUAGES {
        let hint = get(&app, "/signup", &[("accept-language", language)]).await;
        assert!(hint.body.contains("cronchk create-user"), "{language}");
        let form = get(&open, "/signup", &[("accept-language", language)]).await;
        assert_eq!(form.status, StatusCode::OK, "{language}");
        assert!(form.body.contains("name=\"organization\""), "{language}");
        assert_translated("/signup (open)", language, &form.body);
    }
}

#[test]
fn each_key_is_in_each_language() {
    for file in FLUENT_FILES {
        let english: BTreeSet<String> = file_keys("en-US", file).into_iter().collect();
        assert!(!english.is_empty(), "{file} has no keys");
        for language in LANGUAGES {
            let keys: BTreeSet<String> = file_keys(language, file).into_iter().collect();
            let missing: Vec<_> = english.difference(&keys).collect();
            let extra: Vec<_> = keys.difference(&english).collect();
            assert!(missing.is_empty(), "{language}/{file} has no {missing:?}");
            assert!(extra.is_empty(), "en-US/{file} has no {extra:?}");
        }
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_language_comes_from_accept_language(pool: PgPool) {
    let app = app(&pool);
    let answer = get(&app, "/", &[("accept-language", "pt-BR,pt;q=0.9")]).await;
    assert!(answer.body.contains("<html lang=\"pt-BR\">"));
    assert!(answer.body.contains("Criar conta"));
    let answer = get(&app, "/", &[]).await;
    assert!(answer.body.contains("<html lang=\"en-US\">"));
    assert!(answer.body.contains("Sign up"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_answer_has_the_security_headers(pool: PgPool) {
    let app = app(&pool);
    for path in [
        "/",
        "/no-such-page",
        "/static/app.css",
        "/healthz",
        "/api/v1/nothing",
    ] {
        let answer = get(&app, path, &[]).await;
        assert_eq!(
            answer.headers[header::CONTENT_SECURITY_POLICY],
            CONTENT_SECURITY_POLICY_VALUE,
            "{path}"
        );
        assert_eq!(answer.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(answer.headers[header::X_FRAME_OPTIONS], "DENY");
    }
    assert!(CONTENT_SECURITY_POLICY_VALUE.starts_with("default-src 'self'"));
    // The public URL of these tests uses https: the answers have HSTS.
    let answer = get(&app, "/", &[]).await;
    assert_eq!(
        answer.headers[header::STRICT_TRANSPORT_SECURITY],
        "max-age=31536000"
    );
    assert_eq!(answer.headers["cross-origin-opener-policy"], "same-origin");
    assert!(answer.headers.contains_key("permissions-policy"));
    assert!(!CONTENT_SECURITY_POLICY_VALUE.contains("unsafe-inline"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn pages_have_no_inline_scripts_or_styles(pool: PgPool) {
    let app = app(&pool);
    for (path, _) in PAGES {
        let html = get(&app, path, &[]).await.body;
        assert!(!html.contains("<style"), "{path}");
        assert!(!html.contains(" style="), "{path}");
        assert!(!html.contains(" onclick="), "{path}");
        for script in html.split("<script").skip(1) {
            assert!(
                script.trim_start().starts_with("src="),
                "{path}: inline script"
            );
        }
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn static_files_have_a_type_and_an_etag(pool: PgPool) {
    let app = app(&pool);
    let answer = get(&app, "/static/app.css", &[]).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.headers[header::CONTENT_TYPE], "text/css");
    assert!(answer.body.contains("--brand: #4f46e5"));
    let etag = answer.headers[header::ETAG]
        .to_str()
        .expect("etag")
        .to_string();
    let again = get(&app, "/static/app.css", &[("if-none-match", &etag)]).await;
    assert_eq!(again.status, StatusCode::NOT_MODIFIED);
    assert!(again.body.is_empty());
    let script = get(&app, "/static/app.js", &[]).await;
    assert_eq!(script.headers[header::CONTENT_TYPE], "text/javascript");
    let missing = get(&app, "/static/nothing.css", &[]).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_unknown_api_path_still_gets_json(pool: PgPool) {
    let app = app(&pool);
    let answer = get(&app, "/api/v1/nothing", &[]).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(answer.body.contains("\"ok\":false"), "{}", answer.body);
    assert_eq!(answer.headers[header::CONTENT_TYPE], "application/json");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_api_root_gets_json(pool: PgPool) {
    let app = app(&pool);
    for path in ["/api", "/api/"] {
        let answer = get(&app, path, &[]).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(
            answer.headers[header::CONTENT_TYPE],
            "application/json",
            "{path}"
        );
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn pages_vary_by_language_and_are_not_cached(pool: PgPool) {
    let app = app(&pool);
    for path in ["/", "/no-such-page"] {
        let answer = get(&app, path, &[]).await;
        assert_eq!(
            answer.headers[header::VARY],
            "Accept-Language, Cookie",
            "{path}"
        );
        assert_eq!(answer.headers[header::CACHE_CONTROL], "no-store", "{path}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_weak_etag_also_gives_304(pool: PgPool) {
    let app = app(&pool);
    let etag = get(&app, "/static/app.css", &[]).await.headers[header::ETAG]
        .to_str()
        .expect("etag")
        .to_string();
    let weak = format!("W/{etag}");
    let answer = get(&app, "/static/app.css", &[("if-none-match", &weak)]).await;
    assert_eq!(answer.status, StatusCode::NOT_MODIFIED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_wrong_method_gets_the_html_405_page(pool: PgPool) {
    let app = app(&pool);
    let response = app
        .clone()
        .oneshot(
            Request::post("/")
                .header("accept-language", "pt-BR")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    let html = String::from_utf8_lossy(&bytes);
    assert!(
        html.contains("Esta página não aceita este pedido"),
        "{html}"
    );
}

#[test]
fn the_busy_page_has_a_retry_hint() {
    let t = cronchk::i18n::Translator::new(cronchk::i18n::language("en-US"));
    let response = cronchk::web::error_page(&t, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");
}

#[tokio::test]
async fn each_error_page_renders_in_each_language() {
    for status in [
        StatusCode::NOT_FOUND,
        StatusCode::METHOD_NOT_ALLOWED,
        StatusCode::INTERNAL_SERVER_ERROR,
        StatusCode::SERVICE_UNAVAILABLE,
    ] {
        for language in LANGUAGES {
            let t = cronchk::i18n::Translator::new(cronchk::i18n::language(language));
            let response = cronchk::web::error_page(&t, status);
            assert_eq!(response.status(), status);
            let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
            let html = String::from_utf8_lossy(&bytes);
            assert!(html.contains(&format!("<p class=\"error-code\">{}</p>", status.as_u16())));
            assert_translated(status.as_str(), language, &html);
        }
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_wrong_method_on_healthz_gets_plain_text(pool: PgPool) {
    let app = app(&pool);
    let response = app
        .clone()
        .oneshot(
            Request::post("/healthz")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    assert_eq!(&bytes[..], b"method not allowed");
}

/// The provider tables of the render tests: the pages with provider forms
/// show them. No test here sends a message.
const PROVIDERS: &str = "[providers.telegram]\nbot_token = \"123:abc\"\n\
     [providers.email]\nsmtp_host = \"127.0.0.1\"\ntls = \"none\"\n\
     from = \"cronchk <cronchk@example.com>\"\n";

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_user_page_renders_in_each_language(pool: PgPool) {
    let app = router(common::state_with_providers(&pool, PROVIDERS));
    for language in LANGUAGES {
        let user = common::sign_up_in(
            &app,
            &format!("ana-{language}@example.com"),
            &format!("Org {language}"),
            language,
        )
        .await;
        let cookie = user.cookie;
        let org = format!("org-{}", language.to_lowercase());
        let job = job_with_runs(&pool, &org).await;
        for (path, status) in USER_PAGES {
            let path = &path
                .replace("{org}", &org)
                .replace("{job}", &job.to_string());
            let answer = get(&app, path, &[("cookie", &cookie)]).await;
            assert_eq!(answer.status.as_u16(), *status, "{path} ({language})");
            assert!(
                answer.body.contains(&format!("<html lang=\"{language}\">")),
                "{path} ({language})"
            );
            assert_translated(path, language, &answer.body);
        }
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_invitation_page_renders_in_each_language(pool: PgPool) {
    let app = common::app(&pool, "");
    let owner = common::sign_up(&app, "owner@example.com", "Acme").await;
    for language in LANGUAGES {
        let email = format!("guest-{}@example.com", language.to_lowercase());
        let page = owner
            .post(
                &app,
                "/o/acme/invitations",
                &[("email", &email), ("role", "member")],
            )
            .await;
        let start = page.body.find("/invite/").expect("invitation link") + "/invite/".len();
        let token: String = page.body[start..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let path = format!("/invite/{token}");
        // The sign-up view (no session, no account).
        let answer = get(&app, &path, &[("accept-language", language)]).await;
        assert_eq!(answer.status, StatusCode::OK, "{path} ({language})");
        assert!(answer.body.contains(&format!("<html lang=\"{language}\">")));
        assert_translated("/invite/{token}", language, &answer.body);
        // The other-email view (a user with another email), in the language
        // of that user.
        let other = common::sign_up_in(
            &app,
            &format!("other-{}@example.com", language.to_lowercase()),
            "Other",
            language,
        )
        .await;
        let answer = get(&app, &path, &[("cookie", &other.cookie)]).await;
        assert_translated("/invite/{token} (other email)", language, &answer.body);
        // The join view (the invited user), then the log-in view (no
        // session, the account exists).
        let invited = common::sign_up_in(&app, &email, "Guest", language).await;
        let answer = get(&app, &path, &[("cookie", &invited.cookie)]).await;
        assert!(answer.body.contains(&format!("action=\"/invite/{token}\"")));
        assert_translated("/invite/{token} (join)", language, &answer.body);
        let answer = get(&app, &path, &[("accept-language", language)]).await;
        assert!(answer.body.contains("/login?next="));
        assert_translated("/invite/{token} (log in)", language, &answer.body);
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_http_public_url_gets_no_hsts(pool: PgPool) {
    let config = Config::from_toml(
        "database_url = \"postgres://x/y\"\npublic_url = \"http://localhost:8080\"\n",
        |_| None,
    )
    .expect("valid config");
    let app = router(AppState::new(
        pool.clone(),
        config,
        cronchk_providers::Catalog::default(),
    ));
    let answer = get(&app, "/", &[]).await;
    assert!(
        !answer
            .headers
            .contains_key(header::STRICT_TRANSPORT_SECURITY)
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_large_form_body_is_refused(pool: PgPool) {
    let app = app(&pool);
    let body = format!("email=x%40example.com&password={}", "a".repeat(20 * 1024));
    let response = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_form_that_does_not_deserialize_gets_400(pool: PgPool) {
    let app = app(&pool);
    // A repeated field: axum gives 422; the webapp shows 400.
    let response = app
        .clone()
        .oneshot(
            Request::post("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from("email=a%40example.com&email=b%40example.com"))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn an_http_public_url_is_clear_text_only_on_a_host_that_is_not_local() {
    use cronchk::server::is_clear_text_on_the_network as clear;
    for url in [
        "http://localhost:8080",
        "http://cronchk.localhost:8080",
        "http://LOCALHOST.:8080",
        "http://127.0.0.1:8080",
        "http://[::1]:8080",
        "http://[::ffff:127.0.0.1]:8080",
        "https://cronchk.example.com",
    ] {
        assert!(!clear(url), "{url}");
    }
    for url in [
        "http://cronchk.example.com",
        "http://192.168.1.10:8080",
        "http://localhost.example.com",
    ] {
        assert!(clear(url), "{url}");
    }
}

/// Make a job "backup" in the organization `slug`: a failed run with a
/// message, an open run, a Failed alert and its delivery. Give the job id.
async fn job_with_runs(pool: &PgPool, slug: &str) -> i64 {
    let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("organization");
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Ops', 'telegram', ARRAY['123456'])",
    )
    .bind(organization)
    .execute(pool)
    .await
    .expect("channel");
    for body in [
        r#"{"job": "backup", "expected_duration": 600, "run_id": "r1"}"#,
        r#"{"job": "backup", "event": "fail", "run_id": "r1", "message": "disk full"}"#,
        r#"{"job": "backup", "expected_duration": 600, "run_id": "r2"}"#,
    ] {
        let ping = cronchk::ping::parse_ping(body.as_bytes()).expect("valid ping");
        cronchk::runs::record_ping(
            pool,
            organization,
            &ping,
            &cronchk::limits::Limits::default(),
        )
        .await
        .expect("record ping");
    }
    sqlx::query(
        "UPDATE deliveries SET attempts = 1, last_error = 'timeout' WHERE organization_id = $1",
    )
    .bind(organization)
    .execute(pool)
    .await
    .expect("delivery");
    sqlx::query_scalar("SELECT id FROM jobs WHERE organization_id = $1 AND name = 'backup'")
        .bind(organization)
        .fetch_one(pool)
        .await
        .expect("job")
}

/// The router of an open install with `extra` settings.
fn open_app(pool: &PgPool, extra: &str) -> Router {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
             signup = \"open\"\n{extra}"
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

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_legal_links_show_when_the_install_has_them(pool: PgPool) {
    let terms = "https://cronchk.example.com/terms/";
    let privacy = "https://cronchk.example.com/privacy/";
    let both = open_app(
        &pool,
        &format!("terms_url = \"{terms}\"\nprivacy_url = \"{privacy}\"\n"),
    );
    let page = get(&both, "/signup", &[]).await;
    assert_eq!(page.status, StatusCode::OK);
    for text in [
        format!("<a href=\"{terms}\">Terms of use</a>"),
        format!("<a href=\"{privacy}\">Privacy policy</a>"),
        format!(
            "When you continue, you accept <a href=\"{terms}\">the terms of use</a> and \
             <a href=\"{privacy}\">the privacy policy</a>."
        ),
    ] {
        assert!(page.body.contains(&text), "{text}\n{}", page.body);
    }
    let page = get(&both, "/signup", &[("accept-language", "pt-BR")]).await;
    assert!(
        page.body.contains(&format!(
            "Ao continuar, você aceita <a href=\"{terms}\">os termos de uso</a> e \
             <a href=\"{privacy}\">a política de privacidade</a>."
        )),
        "{}",
        page.body
    );
    // A sign-up that fails comes back in the language of the form, with the
    // sentence and the links.
    let answer = common::send(
        &both,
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
    assert!(answer.status.is_client_error(), "{}", answer.status);
    assert!(
        answer.body.contains(&format!(
            "Ao continuar, você aceita <a href=\"{terms}\">os termos de uso</a> e \
             <a href=\"{privacy}\">a política de privacidade</a>."
        )),
        "{}",
        answer.body
    );
    assert!(answer.body.contains(&format!(
        "<a href=\"{privacy}\">Política de privacidade</a>"
    )));
    // The footer of each page: also the log-in page and an error page.
    for path in ["/login", "/no-such-page"] {
        let page = get(&both, path, &[]).await;
        assert!(
            page.body.contains(&format!("<a href=\"{terms}\">")),
            "{path}"
        );
    }

    // Only the terms: no "and".
    let terms_only = open_app(&pool, &format!("terms_url = \"{terms}\"\n"));
    let page = get(&terms_only, "/signup", &[]).await;
    assert!(page.body.contains(&format!(
        "When you continue, you accept <a href=\"{terms}\">the terms of use</a>."
    )));
    assert!(!page.body.contains("Privacy policy"));

    // No links: no sentence and no footer links.
    let none = open_app(&pool, "");
    let page = get(&none, "/signup", &[]).await;
    assert!(!page.body.contains("legal-accept"));
    assert!(!page.body.contains("Terms of use"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_invitation_page_asks_to_accept_the_terms(pool: PgPool) {
    let terms = "https://cronchk.example.com/terms/";
    let app = open_app(&pool, &format!("terms_url = \"{terms}\"\n"));
    let created = cronchk::users::create_user(
        &pool,
        &cronchk::users::SignupInput {
            name: "Ana".into(),
            email: "ana@example.com".into(),
            password: "correct horse battery".into(),
            language: "en-US".into(),
            organization: "Acme".into(),
        },
    )
    .await
    .expect("create user");
    let organization_id: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
        .bind(&created.slug)
        .fetch_one(&pool)
        .await
        .expect("organization");
    let token = cronchk::members::invite(
        &pool,
        organization_id,
        created.user.id,
        "bia@example.com",
        "member",
    )
    .await
    .expect("invite");
    let page = get(&app, &format!("/invite/{token}"), &[]).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(&format!(
            "When you continue, you accept <a href=\"{terms}\">the terms of use</a>."
        )),
        "{}",
        page.body
    );
}
