//! Tests for the provider and receiver controls (S2, security F02):
//! `allowed_providers`, `allowed_email_domains`, the receiver confirmations
//! with open sign-up, and the test send limit for each organization.
//!
//! Email goes to the Mailpit of `make db-up` (SMTP 1025, API 8025). The HTTP
//! providers send to a local server (wiremock) through their `api_url`
//! setting.

// Most tests here confirm WhatsApp receivers, and compile only when the
// catalog has WhatsApp (`cfg(provider_whatsapp)`). Without it (the public
// copy), their helpers are not used.
#![cfg_attr(not(provider_whatsapp), allow(unused_imports, dead_code))]

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::http::StatusCode;
use common::{TestUser, sign_up};
use cronchk::config::Config;
use cronchk::confirmations::{self, CONFIRMATIONS_PER_RECEIVER_PER_DAY, MAX_CODE_ATTEMPTS};
use cronchk::dispatcher::{DispatchReport, Dispatcher};
use cronchk::i18n::{LANGUAGES, file_keys};
use cronchk::server::{AppState, TEST_SENDS_PER_HOUR, TEST_SENDS_PER_MINUTE, router};
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing_subscriber::fmt::MakeWriter;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TELEGRAM_SEND: &str = "/bot123456:test-token/sendMessage";
#[cfg(provider_whatsapp)]
const WHATSAPP_SEND: &str = "/123456/messages";
const MAILPIT_API: &str = "http://127.0.0.1:8025/api/v1";
#[cfg(provider_whatsapp)]
const PHONE: &str = "+5511912345678";

/// The provider tables of each provider of the catalog (Slack and WhatsApp
/// are optional: `cfg(provider_slack)`, `cfg(provider_whatsapp)`): the HTTP
/// providers use `api_url`; email uses the Mailpit of `make db-up`. The
/// tests of WhatsApp codes compile only with WhatsApp.
fn providers(api_url: &str) -> String {
    let mut tables = format!(
        "[providers.telegram]\nbot_token = \"123456:test-token\"\napi_url = \"{api_url}\"\n\
         [providers.email]\nsmtp_host = \"127.0.0.1\"\nsmtp_port = 1025\ntls = \"none\"\n\
         from = \"cronchk <cronchk@example.com>\"\n"
    );
    if cfg!(provider_slack) {
        tables.push_str(&format!(
            "[providers.slack]\nbot_token = \"xoxb-test\"\napi_url = \"{api_url}\"\n"
        ));
    }
    if cfg!(provider_whatsapp) {
        tables.push_str(&format!(
            "[providers.whatsapp]\naccess_token = \"test-token\"\nphone_number_id = \"123456\"\n\
             template = \"cronchk_alert\"\napi_url = \"{api_url}\"\n"
        ));
    }
    tables
}

/// The state of an install with each provider of the catalog, the sign-up mode and
/// the top-level settings in `settings`.
fn state(pool: &PgPool, server: &MockServer, signup: &str, settings: &str) -> AppState {
    let config = Config::from_toml(
        &format!(
            "database_url = \"postgres://x/y\"\npublic_url = \"https://c.example.com\"\n\
             signup = \"{signup}\"\n{settings}\n{}",
            providers(&server.uri())
        ),
        |_| None,
    )
    .expect("valid config");
    let catalog = config.catalog().expect("valid provider settings");
    AppState::new(pool.clone(), config, catalog)
}

/// An organization "acme" with an owner, an admin and a member. The users
/// sign up on an open install; `app` is the install of the test (the same
/// database), with the sign-up mode and the settings of the test.
struct Team {
    state: AppState,
    app: Router,
    server: MockServer,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
}

async fn team(pool: &PgPool, signup: &str, settings: &str) -> Team {
    let server = MockServer::start().await;
    let open = router(state(pool, &server, "open", ""));
    let owner = sign_up(&open, "owner@example.com", "Acme").await;
    let admin = sign_up(&open, "admin@example.com", "Admin Org").await;
    let member = sign_up(&open, "member@example.com", "Member Org").await;
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, u.id, CASE u.email WHEN 'admin@example.com' THEN 'admin' ELSE 'member' END
         FROM organizations o, users u
         WHERE o.slug = 'acme' AND u.email IN ('admin@example.com', 'member@example.com')",
    )
    .execute(pool)
    .await
    .expect("memberships");
    let state = state(pool, &server, signup, settings);
    Team {
        app: router(state.clone()),
        state,
        server,
        owner,
        admin,
        member,
    }
}

async fn organization_id(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("organization")
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

fn channel_form<'a>(
    name: &'a str,
    provider: &'a str,
    receivers: &'a str,
) -> Vec<(&'a str, &'a str)> {
    vec![
        ("name", name),
        ("provider", provider),
        ("receivers", receivers),
        ("is_default", "on"),
        ("enabled", "on"),
    ]
}

/// Create a channel as `user` in `slug`. Give its id and the redirect
/// location.
async fn create(
    app: &Router,
    pool: &PgPool,
    user: &TestUser,
    slug: &str,
    name: &str,
    provider: &str,
    receivers: &str,
) -> (i64, String) {
    let answer = user
        .post(
            app,
            &format!("/o/{slug}/channels"),
            &channel_form(name, provider, receivers),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    let id = sqlx::query_scalar(
        "SELECT c.id FROM channels c JOIN organizations o ON o.id = c.organization_id
         WHERE o.slug = $1 AND c.name = $2",
    )
    .bind(slug)
    .bind(name)
    .fetch_one(pool)
    .await
    .expect("channel");
    (id, answer.location().to_string())
}

/// Insert a channel with SQL (as made before a setting changed).
async fn insert_channel(
    pool: &PgPool,
    slug: &str,
    name: &str,
    provider: &str,
    receiver: &str,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         SELECT id, $2, $3, ARRAY[$4] FROM organizations WHERE slug = $1 RETURNING id",
    )
    .bind(slug)
    .bind(name)
    .bind(provider)
    .bind(receiver)
    .fetch_one(pool)
    .await
    .expect("channel")
}

/// Run the dispatcher of the install until nothing is due.
async fn dispatch(team: &Team, pool: &PgPool) -> DispatchReport {
    let dispatcher = Arc::new(
        Dispatcher::new(
            pool.clone(),
            team.state.catalog.clone(),
            team.state.config.public_url.clone(),
        )
        .with_policy(team.state.receiver_policy.as_ref().clone())
        .with_metrics(team.state.metrics.clone()),
    );
    let (_keep, stop) = tokio::sync::watch::channel(false);
    dispatcher.run_cycle(&stop).await.expect("cycle")
}

/// Send a test alert to a channel as the owner (the test goes through the
/// dispatcher).
async fn test_channel(team: &Team, channel_id: i64) {
    let answer = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/channels/{channel_id}/test"),
            &[],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
}

/// Record a fail ping for the job "backup" of "acme": a Failed alert to the
/// default channels.
async fn fail_ping(pool: &PgPool) {
    let organization = organization_id(pool, "acme").await;
    let ping = cronchk::ping::parse_ping(br#"{"job": "backup", "event": "fail"}"#).expect("ping");
    cronchk::runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("ping");
}

/// The status and the last error of each delivery of a channel, in id order.
async fn deliveries(pool: &PgPool, channel_id: i64) -> Vec<(String, String)> {
    sqlx::query_as("SELECT status, last_error FROM deliveries WHERE channel_id = $1 ORDER BY id")
        .bind(channel_id)
        .fetch_all(pool)
        .await
        .expect("deliveries")
}

/// The request bodies that the local server got on `path`.
async fn bodies(server: &MockServer, on: &str) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path() == on)
        .map(|request| serde_json::from_slice(&request.body).expect("json body"))
        .collect()
}

/// Accept the sends of a provider on the local server.
async fn accept(server: &MockServer, on: &str, body: Value) {
    Mock::given(method("POST"))
        .and(path(on))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[cfg(provider_whatsapp)]
async fn accept_whatsapp(server: &MockServer) {
    accept(
        server,
        WHATSAPP_SEND,
        json!({"messages": [{"id": "wamid.1"}]}),
    )
    .await;
}

#[cfg(provider_whatsapp)]
/// The title parameter of a WhatsApp template message.
fn whatsapp_title(body: &Value) -> String {
    body["template"]["components"][0]["parameters"][0]["text"]
        .as_str()
        .expect("title parameter")
        .to_string()
}

#[cfg(provider_whatsapp)]
/// The code in the last WhatsApp confirmation message.
async fn last_code(server: &MockServer) -> String {
    let bodies = bodies(server, WHATSAPP_SEND).await;
    let title = whatsapp_title(bodies.last().expect("a WhatsApp message"));
    let code: String = title.chars().filter(char::is_ascii_digit).collect();
    assert_eq!(code.len(), 6, "{title}");
    code
}

#[cfg(provider_whatsapp)]
/// Write a WhatsApp code on the channels page of "acme".
async fn post_code(app: &Router, user: &TestUser, receiver: &str, code: &str) -> common::Answer {
    user.post(
        app,
        "/o/acme/confirmations/code",
        &[("receiver", receiver), ("code", code)],
    )
    .await
}

#[cfg(provider_whatsapp)]
/// A code that is not `code`.
fn wrong_code(code: &str) -> &'static str {
    if code == "000000" { "111111" } else { "000000" }
}

/// An email address that no other test uses.
fn unique_address(name: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("time")
        .as_nanos();
    format!("{name}-{nanos}@example.com")
}

/// The messages to `address` in Mailpit, newest first.
async fn mailpit_messages(address: &str) -> Vec<Value> {
    cronchk::server::install_crypto_provider();
    let client = cronchk_providers::reqwest::Client::new();
    let search = url::Url::parse_with_params(
        &format!("{MAILPIT_API}/search"),
        &[("query", format!("to:\"{address}\""))],
    )
    .expect("search URL");
    let found: Value = client
        .get(search)
        .send()
        .await
        .expect("Mailpit search (run make db-up)")
        .json()
        .await
        .expect("search JSON");
    let mut messages = Vec::new();
    for item in found["messages"].as_array().cloned().unwrap_or_default() {
        let id = item["ID"].as_str().expect("message id");
        let message: Value = client
            .get(format!("{MAILPIT_API}/message/{id}"))
            .send()
            .await
            .expect("Mailpit message")
            .json()
            .await
            .expect("message JSON");
        messages.push(message);
    }
    messages
}

/// Wait until Mailpit has `count` messages to `address`. Give them, newest
/// first.
async fn wait_for_mail(address: &str, count: usize) -> Vec<Value> {
    for _ in 0..50 {
        let messages = mailpit_messages(address).await;
        if messages.len() >= count {
            assert_eq!(messages.len(), count, "{address}");
            return messages;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("Mailpit has fewer than {count} messages to {address}");
}

/// The confirmation token in the link of a confirmation email.
fn link_token(message: &Value) -> String {
    let text = message["Text"].as_str().expect("text body");
    let start = text.find("https://c.example.com/confirm/").expect("link") + 30;
    text[start..]
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect()
}

// ------------------------------------------------------- Allowed providers

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn only_the_allowed_providers_can_be_used(pool: PgPool) {
    let team = team(&pool, "invite_only", "allowed_providers = [\"email\"]").await;
    accept(
        &team.server,
        TELEGRAM_SEND,
        json!({"ok": true, "result": {}}),
    )
    .await;
    // The forms offer the allowed providers only.
    let page = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("<option value=\"email\""));
    assert!(!page.contains("<option value=\"telegram\""));
    assert!(!page.contains("<option value=\"whatsapp\""));
    // A channel of a provider that is configured but not allowed is refused.
    for form in [
        channel_form("Telegram", "telegram", "@ops_alerts"),
        #[cfg(provider_whatsapp)]
        channel_form("WhatsApp", "whatsapp", PHONE),
    ] {
        let refused = team.admin.post(&team.app, "/o/acme/channels", &form).await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(refused.body.contains("Select a provider from the list."));
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM channels").await, 0);
    // A channel that an organization made before the setting: the list
    // marks it and has no test button; its test and its change are refused.
    let old = insert_channel(&pool, "acme", "Old", "telegram", "@ops_alerts").await;
    let page = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("Not allowed"), "{page}");
    assert!(!page.contains(&format!("/channels/{old}/test")));
    let test = team
        .admin
        .post(&team.app, &format!("/o/acme/channels/{old}/test"), &[])
        .await;
    assert_eq!(test.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        test.body
            .contains("This install does not allow the provider of this channel.")
    );
    let edit = team
        .admin
        .get(&team.app, &format!("/o/acme/channels/{old}"))
        .await;
    assert!(edit.body.contains("does not allow the provider Telegram"));
    let change = team
        .admin
        .post(
            &team.app,
            &format!("/o/acme/channels/{old}"),
            &channel_form("Old", "telegram", "@other_alerts"),
        )
        .await;
    assert_eq!(change.status, StatusCode::UNPROCESSABLE_ENTITY);
    // The provider test offers and accepts the allowed providers only.
    let settings = team.admin.get(&team.app, "/o/acme/settings").await.body;
    assert!(!settings.contains("<option value=\"telegram\""));
    assert!(!settings.contains("<th scope=\"row\">Telegram</th>"));
    let refused = team
        .admin
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "telegram"), ("receiver", "@ops_alerts")],
        )
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused.body.contains("Select a provider from the list."));
    // The dispatcher sends nothing to the old channel.
    fail_ping(&pool).await;
    let report = dispatch(&team, &pool).await;
    // A refused delivery is not a provider failure.
    assert_eq!((report.failed, report.refused), (0, 1));
    // The metrics count it as refused, and it is not in flight any more.
    let metrics = team.state.metrics.encode();
    assert!(
        metrics.contains(
            "cronchk_delivery_attempts_total{provider=\"telegram\",outcome=\"refused\"} 1\n"
        ),
        "{metrics}"
    );
    assert!(metrics.contains("cronchk_deliveries_in_flight{provider=\"telegram\"} 0\n"));
    assert_eq!(
        deliveries(&pool, old).await,
        [(
            "failed".to_string(),
            "the provider is not allowed on this install".to_string()
        )]
    );
    assert!(bodies(&team.server, TELEGRAM_SEND).await.is_empty());
}

// --------------------------------------------------- Allowed email domains

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn email_receivers_need_an_allowed_domain(pool: PgPool) {
    let team = team(
        &pool,
        "invite_only",
        "allowed_email_domains = [\"example.com\"]",
    )
    .await;
    for (receivers, message) in [
        (
            "ops@example.com\nana@other.example",
            "Line 2: the domain of “ana@other.example” is not allowed on this install. \
             Write an address at example.com.",
        ),
        // Only the domain itself matches, not a subdomain.
        (
            "ops@mail.example.com",
            "Line 1: the domain of “ops@mail.example.com” is not allowed",
        ),
    ] {
        let refused = team
            .admin
            .post(
                &team.app,
                "/o/acme/channels",
                &channel_form("Email", "email", receivers),
            )
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(refused.body.contains(message), "{}", refused.body);
    }
    assert_eq!(count(&pool, "SELECT count(*) FROM channels").await, 0);
    // The comparison is in lowercase. Other providers have no domain rule.
    let address = unique_address("Ops");
    let upper = address.replace("@example.com", "@EXAMPLE.com");
    let (email, _) = create(
        &team.app,
        &pool,
        &team.admin,
        "acme",
        "Email",
        "email",
        &upper,
    )
    .await;
    create(
        &team.app,
        &pool,
        &team.admin,
        "acme",
        "Chat",
        "telegram",
        "@ops_alerts",
    )
    .await;
    // The provider test applies the rule too.
    let refused = team
        .admin
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "email"), ("receiver", "ana@other.example")],
        )
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused
            .body
            .contains("The domain of this email address is not allowed on this install.")
    );
    // A receiver of a channel from before the setting: the list marks it,
    // and the dispatcher sends nothing to it.
    let old = insert_channel(&pool, "acme", "Old", "email", "ana@other.example").await;
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert_eq!(page.matches("Domain not allowed").count(), 1, "{page}");
    let test = team
        .owner
        .post(&team.app, &format!("/o/acme/channels/{old}/test"), &[])
        .await;
    assert_eq!(test.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        test.body
            .contains("No receiver of this channel can get alerts yet")
    );
    accept(
        &team.server,
        TELEGRAM_SEND,
        json!({"ok": true, "result": {}}),
    )
    .await;
    fail_ping(&pool).await;
    let report = dispatch(&team, &pool).await;
    assert_eq!((report.sent, report.failed, report.refused), (2, 0, 1));
    assert_eq!(deliveries(&pool, email).await[0].0, "sent");
    assert_eq!(
        deliveries(&pool, old).await,
        [(
            "failed".to_string(),
            "the email domain is not allowed on this install".to_string()
        )]
    );
    let mail = wait_for_mail(&address, 1).await;
    assert_eq!(mail[0]["Subject"], "Failed: backup");
}

// ----------------------------------------------- Confirmations: email link

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_email_receiver_gets_alerts_only_after_it_confirms(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    let address = unique_address("ana");
    let (channel, location) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Email",
        "email",
        &address,
    )
    .await;
    // The create sends one confirmation message.
    assert_eq!(location, "/o/acme/channels?done=created&sent=1");
    let page = team.owner.get(&team.app, &location).await.body;
    assert!(page.contains("The channel is added."));
    assert!(page.contains("A confirmation message went to 1 receiver."));
    assert!(page.contains("Not confirmed: message sent"), "{page}");
    let mail = wait_for_mail(&address, 1).await;
    assert_eq!(mail[0]["Subject"], "Confirm the alerts of Acme");
    let text = mail[0]["Text"].as_str().expect("text");
    assert!(
        text.contains("The organization Acme on cronchk wants"),
        "{text}"
    );
    let token = link_token(&mail[0]);
    assert_eq!(token.len(), 40);
    // Only the hash of the token is in the database.
    let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM receiver_confirmations")
        .fetch_one(&pool)
        .await
        .expect("hash");
    assert_eq!(stored, cronchk::users::token_hash(&token));
    // A change of the channel sends no second message: one waits.
    let edit = format!("/o/acme/channels/{channel}");
    let changed = team
        .owner
        .post(
            &team.app,
            &edit,
            &channel_form("Email 2", "email", &address),
        )
        .await;
    assert_eq!(changed.location(), "/o/acme/channels?done=changed");
    // A test cannot go yet, and an alert before the confirmation goes
    // nowhere.
    let test = team
        .owner
        .post(&team.app, &format!("/o/acme/channels/{channel}/test"), &[])
        .await;
    assert_eq!(test.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        test.body
            .contains("No receiver of this channel can get alerts yet")
    );
    fail_ping(&pool).await;
    let report = dispatch(&team, &pool).await;
    assert_eq!((report.sent, report.failed, report.refused), (0, 0, 1));
    assert_eq!(
        deliveries(&pool, channel).await,
        [(
            "failed".to_string(),
            "the receiver is not confirmed".to_string()
        )]
    );
    // The link page shows the organization and the address. A GET (such as
    // a mail scanner) confirms nothing.
    let link = format!("/confirm/{token}");
    let shown = common::send(&team.app, "GET", &link, &[], None, None).await;
    assert_eq!(shown.status, StatusCode::OK);
    assert!(shown.body.contains("The organization Acme wants to send"));
    assert!(shown.body.contains(&address.to_lowercase()));
    assert!(shown.body.contains(&format!("action=\"{link}\"")));
    assert!(
        !confirmations::is_confirmed(
            &pool,
            organization_id(&pool, "acme").await,
            "email",
            &address
        )
        .await
        .expect("state")
    );
    // The POST confirms (no session needed), and a second visit shows it.
    let confirmed = common::send(&team.app, "POST", &link, &[], Some(&[]), None).await;
    assert_eq!(confirmed.status, StatusCode::OK);
    assert!(
        confirmed.body.contains("is confirmed."),
        "{}",
        confirmed.body
    );
    let again = common::send(&team.app, "GET", &link, &[], None, None).await;
    assert!(again.body.contains("is confirmed."));
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains(">Confirmed<"), "{page}");
    // The alerts go out now.
    test_channel(&team, channel).await;
    let report = dispatch(&team, &pool).await;
    assert_eq!((report.sent, report.failed), (1, 0));
    let mail = wait_for_mail(&address, 2).await;
    assert_eq!(mail[0]["Subject"], "Test message from cronchk");
    // The confirmation is for this organization only.
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    let (other_channel, location) = create(
        &team.app, &pool, &other, "other", "Email", "email", &address,
    )
    .await;
    assert_eq!(location, "/o/other/channels?done=created&sent=1");
    let link = format!(
        "/confirm/{}",
        link_token(&wait_for_mail(&address, 3).await[0])
    );
    let shown = common::send(&team.app, "GET", &link, &[], None, None).await;
    assert!(shown.body.contains("The organization Other wants to send"));
    let test = other
        .post(
            &team.app,
            &format!("/o/other/channels/{other_channel}/test"),
            &[],
        )
        .await;
    assert_eq!(test.status, StatusCode::UNPROCESSABLE_ENTITY);
    let other_id = organization_id(&pool, "other").await;
    assert!(
        !confirmations::is_confirmed(&pool, other_id, "email", &address)
            .await
            .expect("state")
    );
    // A link that does not exist, or that is not a token, gets 404.
    for bad in [
        "/confirm/abcdefghijklmnopqrstuvwxyz234567abcdefgh",
        "/confirm/not-a-token",
    ] {
        let answer = common::send(&team.app, "GET", bad, &[], None, None).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{bad}");
        assert!(answer.body.contains("This link does not work."), "{bad}");
        let answer = common::send(&team.app, "POST", bad, &[], Some(&[]), None).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{bad}");
        assert!(answer.body.contains("This link does not work."), "{bad}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_expired_link_does_not_work(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    let address = unique_address("late");
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Email",
        "email",
        &address,
    )
    .await;
    let token = link_token(&wait_for_mail(&address, 1).await[0]);
    sqlx::query(
        "UPDATE receiver_confirmations SET sent_at = now() - interval '8 days',
                expires_at = now() - interval '1 day'",
    )
    .execute(&pool)
    .await
    .expect("expire");
    let link = format!("/confirm/{token}");
    let answer = common::send(&team.app, "POST", &link, &[], Some(&[]), None).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(answer.body.contains("use the link in the newest message"));
    // The page offers a new message: the receiver shows "no message".
    let page = team.owner.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("Not confirmed: no message"), "{page}");
    assert!(page.contains("action=\"/o/acme/confirmations\""));
    let resent = team
        .owner
        .post(
            &team.app,
            "/o/acme/confirmations",
            &[("provider", "email"), ("receiver", &address)],
        )
        .await;
    assert_eq!(resent.location(), "/o/acme/channels?done=sent");
    let page = team.owner.get(&team.app, resent.location()).await.body;
    assert!(page.contains("The confirmation message is sent."));
    let token = link_token(&wait_for_mail(&address, 2).await[0]);
    let answer = common::send(
        &team.app,
        "POST",
        &format!("/confirm/{token}"),
        &[],
        Some(&[]),
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::OK);
}

// ---------------------------------------------- Confirmations: WhatsApp code

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_whatsapp_receiver_confirms_with_a_code(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    let (channel, location) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        "+55 (11) 91234-5678",
    )
    .await;
    assert_eq!(location, "/o/acme/channels?done=created&sent=1");
    let messages = bodies(&team.server, WHATSAPP_SEND).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["to"], "5511912345678");
    let text = messages[0]["template"]["components"][0]["parameters"][1]["text"]
        .as_str()
        .expect("text parameter");
    let code = last_code(&team.server).await;
    assert!(
        text.contains(&format!("give the code {code} to an admin")),
        "{text}"
    );
    // The page has the code form for admins and owners only.
    let page = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("action=\"/o/acme/confirmations/code\""));
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("Not confirmed: message sent"));
    assert!(!page.contains("action=\"/o/acme/confirmations/code\""));
    assert!(!page.contains("action=\"/o/acme/confirmations\""));
    // An alert before the confirmation goes nowhere.
    fail_ping(&pool).await;
    assert_eq!(dispatch(&team, &pool).await.refused, 1);
    assert_eq!(bodies(&team.server, WHATSAPP_SEND).await.len(), 1);
    // A member cannot write the code.
    let refused = post_code(&team.app, &team.member, PHONE, &code).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    // A wrong code counts; a text that is not a code does not.
    let answer = post_code(&team.app, &team.admin, PHONE, wrong_code(&code)).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(answer.body.contains("The code is not correct."));
    let answer = post_code(&team.app, &team.admin, PHONE, "12ab").await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        count(
            &pool,
            "SELECT failed_attempts::bigint FROM receiver_confirmations"
        )
        .await,
        1
    );
    // The right code (with spaces) confirms.
    let spaced = format!("{} {}", &code[..3], &code[3..]);
    let answer = post_code(&team.app, &team.admin, PHONE, &spaced).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), "/o/acme/channels?done=confirmed");
    let page = team.admin.get(&team.app, answer.location()).await.body;
    assert!(page.contains("The receiver is confirmed."));
    assert!(page.contains(">Confirmed<"));
    assert!(!page.contains("action=\"/o/acme/confirmations/code\""));
    // The alerts go out now.
    test_channel(&team, channel).await;
    assert_eq!(dispatch(&team, &pool).await.sent, 1);
    let messages = bodies(&team.server, WHATSAPP_SEND).await;
    assert_eq!(messages.len(), 2);
    assert_eq!(whatsapp_title(&messages[1]), "Test message from cronchk");
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn five_wrong_codes_stop_the_codes_of_a_receiver_for_a_day(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    let code = last_code(&team.server).await;
    for _ in 0..MAX_CODE_ATTEMPTS {
        let answer = post_code(&team.app, &team.owner, PHONE, wrong_code(&code)).await;
        assert!(answer.body.contains("The code is not correct."));
    }
    let answer = post_code(&team.app, &team.owner, PHONE, &code).await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer
            .body
            .contains("This receiver had too many wrong codes. Try again after 24 hours.")
    );
    // A member cannot send a new message; an admin can.
    let form = [("provider", "whatsapp"), ("receiver", PHONE)];
    let refused = team
        .member
        .post(&team.app, "/o/acme/confirmations", &form)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let resent = team
        .admin
        .post(&team.app, "/o/acme/confirmations", &form)
        .await;
    assert_eq!(resent.location(), "/o/acme/channels?done=sent");
    let new_code = last_code(&team.server).await;
    // A new message gives no new tries: the period of 24 hours counts.
    let answer = post_code(&team.app, &team.owner, PHONE, &new_code).await;
    assert!(
        answer
            .body
            .contains("This receiver had too many wrong codes.")
    );
    // Another organization gives no new tries for the same number.
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    create(
        &team.app, &pool, &other, "other", "WhatsApp", "whatsapp", PHONE,
    )
    .await;
    let other_code = last_code(&team.server).await;
    let answer = other
        .post(
            &team.app,
            "/o/other/confirmations/code",
            &[("receiver", PHONE), ("code", &other_code)],
        )
        .await;
    assert!(
        answer
            .body
            .contains("This receiver had too many wrong codes.")
    );
    sqlx::query(
        "UPDATE receiver_confirmations SET failed_since = failed_since - interval '25 hours'",
    )
    .execute(&pool)
    .await
    .expect("end the period");
    let answer = post_code(&team.app, &team.owner, PHONE, &new_code).await;
    assert_eq!(answer.location(), "/o/acme/channels?done=confirmed");
    // A receiver that is confirmed gets no new message.
    let resent = team
        .admin
        .post(&team.app, "/o/acme/confirmations", &form)
        .await;
    assert_eq!(resent.location(), "/o/acme/channels?done=confirmed");
    assert_eq!(bodies(&team.server, WHATSAPP_SEND).await.len(), 3);
    // A receiver that is not in a channel of the organization gets 404.
    for receiver in ["+5511900000000", "@not_whatsapp"] {
        let answer = team
            .admin
            .post(
                &team.app,
                "/o/acme/confirmations",
                &[("provider", "whatsapp"), ("receiver", receiver)],
            )
            .await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{receiver}");
    }
    let answer = team
        .admin
        .post(
            &team.app,
            "/o/acme/confirmations",
            &[("provider", "telegram"), ("receiver", "@ops_alerts")],
        )
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_failed_confirmation_send_can_be_sent_again(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    Mock::given(method("POST"))
        .and(path(WHATSAPP_SEND))
        .respond_with(
            ResponseTemplate::new(400).set_body_json(
                json!({"error": {"code": 131026, "message": "Message undeliverable"}}),
            ),
        )
        .up_to_n_times(1)
        .mount(&team.server)
        .await;
    accept_whatsapp(&team.server).await;
    let (_, location) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    assert_eq!(location, "/o/acme/channels?done=created&unsent=1");
    let page = team.owner.get(&team.app, &location).await.body;
    assert!(page.contains("1 receiver got no confirmation message."));
    assert!(page.contains("Not confirmed: no message"));
    // The refused message keeps no secret.
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM receiver_confirmations WHERE token_hash IS NULL"
        )
        .await,
        1
    );
    let resent = team
        .owner
        .post(
            &team.app,
            "/o/acme/confirmations",
            &[("provider", "whatsapp"), ("receiver", PHONE)],
        )
        .await;
    assert_eq!(resent.location(), "/o/acme/channels?done=sent");
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn confirmation_messages_have_limits(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    // For each receiver: 5 messages each day, from all organizations.
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    let form = [("provider", "whatsapp"), ("receiver", PHONE)];
    for _ in 1..CONFIRMATIONS_PER_RECEIVER_PER_DAY {
        let resent = team
            .owner
            .post(&team.app, "/o/acme/confirmations", &form)
            .await;
        assert_eq!(resent.location(), "/o/acme/channels?done=sent");
    }
    let limited = team
        .owner
        .post(&team.app, "/o/acme/confirmations", &form)
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    // One message for the receiver comes back each 4.8 hours.
    assert_eq!(limited.headers["retry-after"], "17280");
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    let (_, location) = create(
        &team.app, &pool, &other, "other", "WhatsApp", "whatsapp", PHONE,
    )
    .await;
    assert_eq!(location, "/o/other/channels?done=created&unsent=1");
    let page = other.get(&team.app, &location).await.body;
    assert!(page.contains("1 receiver got no confirmation message."));
    // For each organization: 20 messages each hour (5 are used above; the
    // message that the receiver limit stopped uses none).
    let phones: Vec<String> = (10..=27).map(|n| format!("+55119123456{n}")).collect();
    let (_, location) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Team",
        "whatsapp",
        &phones.join("\n"),
    )
    .await;
    assert_eq!(location, "/o/acme/channels?done=created&sent=15&unsent=3");
    assert_eq!(bodies(&team.server, WHATSAPP_SEND).await.len(), 20);
    // One message for the organization comes back each 3 minutes.
    let limited = team
        .owner
        .post(
            &team.app,
            "/o/acme/confirmations",
            &[("provider", "whatsapp"), ("receiver", &phones[0])],
        )
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers["retry-after"], "180");
}

// ------------------------------------------------------------- Invite-only

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn with_invite_only_receivers_need_no_confirmation(pool: PgPool) {
    let team = team(&pool, "invite_only", "").await;
    accept_whatsapp(&team.server).await;
    let address = unique_address("invited");
    let (email, location) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Email",
        "email",
        &address,
    )
    .await;
    assert_eq!(location, "/o/acme/channels?done=created");
    let (whatsapp, _) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    let page = team.owner.get(&team.app, "/o/acme/channels").await.body;
    assert!(!page.contains("Not confirmed"));
    assert!(!page.contains("/confirmations"));
    assert!(bodies(&team.server, WHATSAPP_SEND).await.is_empty());
    // The forms do not exist for any role.
    for path in ["/o/acme/confirmations", "/o/acme/confirmations/code"] {
        for user in [&team.owner, &team.member] {
            let answer = user
                .post(
                    &team.app,
                    path,
                    &[
                        ("provider", "whatsapp"),
                        ("receiver", PHONE),
                        ("code", "123456"),
                    ],
                )
                .await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
        }
    }
    test_channel(&team, email).await;
    test_channel(&team, whatsapp).await;
    let report = dispatch(&team, &pool).await;
    assert_eq!((report.sent, report.failed), (2, 0));
    let mail = wait_for_mail(&address, 1).await;
    assert_eq!(mail[0]["Subject"], "Test message from cronchk");
    // The provider test needs no confirmation either.
    let answer = team
        .owner
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "whatsapp"), ("receiver", PHONE)],
        )
        .await;
    assert!(
        answer
            .body
            .contains("The provider accepted the test message.")
    );
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_provider_test_needs_a_confirmed_receiver_with_open_sign_up(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    accept(
        &team.server,
        TELEGRAM_SEND,
        json!({"ok": true, "result": {}}),
    )
    .await;
    let address = unique_address("tested");
    for (provider, receiver) in [("email", address.as_str()), ("whatsapp", PHONE)] {
        let answer = team
            .admin
            .post(
                &team.app,
                "/o/acme/settings/test",
                &[("provider", provider), ("receiver", receiver)],
            )
            .await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{provider}"
        );
        assert!(
            answer
                .body
                .contains("This receiver did not confirm the alerts of this organization."),
            "{provider}"
        );
    }
    assert!(bodies(&team.server, WHATSAPP_SEND).await.is_empty());
    // Telegram needs no confirmation.
    let answer = team
        .admin
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "telegram"), ("receiver", "@ops_alerts")],
        )
        .await;
    assert!(
        answer
            .body
            .contains("The provider accepted the test message.")
    );
    // After the confirmation (in any form of the address), the test goes.
    sqlx::query(
        "INSERT INTO receiver_confirmations (organization_id, provider, receiver, confirmed_at)
         SELECT id, 'email', $1, now() FROM organizations WHERE slug = 'acme'",
    )
    .bind(address.to_lowercase())
    .execute(&pool)
    .await
    .expect("confirmation");
    let upper = address.replace("@example.com", "@EXAMPLE.COM");
    let answer = team
        .admin
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "email"), ("receiver", &upper)],
        )
        .await;
    assert!(
        answer
            .body
            .contains("The provider accepted the test message."),
        "{}",
        answer.body
    );
    wait_for_mail(&address, 1).await;
}

// ------------------------------------------------------ Test send limit

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn test_sends_have_a_limit_for_each_organization(pool: PgPool) {
    let team = team(&pool, "invite_only", "").await;
    accept(
        &team.server,
        TELEGRAM_SEND,
        json!({"ok": true, "result": {}}),
    )
    .await;
    // A second admin, so that the limit of each user (5 each minute) does
    // not stop the test first.
    sqlx::query(
        "UPDATE memberships SET role = 'admin'
         WHERE user_id = (SELECT id FROM users WHERE email = 'member@example.com')
           AND organization_id = (SELECT id FROM organizations WHERE slug = 'acme')",
    )
    .execute(&pool)
    .await
    .expect("promote");
    let (channel, _) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Ops",
        "telegram",
        "@ops_alerts",
    )
    .await;
    let test = format!("/o/acme/channels/{channel}/test");
    let provider_test = [("provider", "telegram"), ("receiver", "@ops_alerts")];
    // The channel tests and the provider tests of all users count together.
    for n in 0..TEST_SENDS_PER_HOUR {
        let user = if n < TEST_SENDS_PER_MINUTE {
            &team.owner
        } else {
            &team.admin
        };
        let answer = if n % 2 == 0 {
            user.post(&team.app, &test, &[]).await
        } else {
            user.post(&team.app, "/o/acme/settings/test", &provider_test)
                .await
        };
        assert!(
            answer.status == StatusCode::SEE_OTHER || answer.status == StatusCode::OK,
            "test {n}: {}",
            answer.status
        );
    }
    for answer in [
        team.member.post(&team.app, &test, &[]).await,
        team.member
            .post(&team.app, "/o/acme/settings/test", &provider_test)
            .await,
    ] {
        assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
        // One test comes back each 6 minutes.
        assert_eq!(answer.headers["retry-after"], "360");
    }
    // The limit is for each organization: the member owns another one.
    let (own, _) = create(
        &team.app,
        &pool,
        &team.member,
        "member-org",
        "Ops",
        "telegram",
        "@member_ops",
    )
    .await;
    let answer = team
        .member
        .post(
            &team.app,
            &format!("/o/member-org/channels/{own}/test"),
            &[],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
}

// ------------------------------------------------------ Roles and races

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_role_that_changed_during_the_request_counts(pool: PgPool) {
    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    let (channel, _) = create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    let organization = organization_id(&pool, "acme").await;
    let admin_id: i64 =
        sqlx::query_scalar("SELECT id FROM users WHERE email = 'admin@example.com'")
            .fetch_one(&pool)
            .await
            .expect("admin");
    sqlx::query("UPDATE memberships SET role = 'member' WHERE user_id = $1")
        .bind(admin_id)
        .execute(&pool)
        .await
        .expect("demote");
    let prepared = confirmations::prepare(
        &pool,
        &team.state.receiver_policy,
        organization,
        admin_id,
        confirmations::Target::Channel(channel),
        |_, _| true,
    )
    .await;
    assert!(
        matches!(prepared, Err(confirmations::ConfirmError::Forbidden)),
        "{prepared:?}"
    );
    let code = confirmations::confirm_code(&pool, organization, admin_id, PHONE, "123456").await;
    assert!(
        matches!(code, Err(confirmations::ConfirmError::Forbidden)),
        "{code:?}"
    );
}

// ------------------------------------------------------------ Translations

/// Check that a page has no raw Fluent key and no value that Fluent could
/// not fill.
fn assert_translated(what: &str, language: &str, html: &str) {
    for file in ["webapp.ftl", "alerts.ftl"] {
        for key in file_keys(language, file) {
            assert!(
                !html.contains(&key),
                "{what} ({language}) shows the raw key {key}"
            );
        }
    }
    assert!(
        !html.contains("{$"),
        "{what} ({language}) has an unfilled value"
    );
    assert!(
        html.contains(&format!("<html lang=\"{language}\">")),
        "{what} ({language})"
    );
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_receiver_views_render_in_each_language(pool: PgPool) {
    let server = MockServer::start().await;
    accept_whatsapp(&server).await;
    let app = router(state(
        &pool,
        &server,
        "open",
        "allowed_email_domains = [\"example.com\"]",
    ));
    for language in LANGUAGES {
        let slug = format!("org-{}", language.to_lowercase());
        let user = common::sign_up_in(
            &app,
            &format!("ana-{language}@example.com"),
            &format!("Org {language}"),
            language,
        )
        .await;
        let channels = format!("/o/{slug}/channels");
        let mut views = Vec::new();
        // A WhatsApp channel (a code waits), an email channel with a domain
        // that is not allowed, and the notices and errors of the forms.
        let created = user
            .post(&app, &channels, &channel_form("WA", "whatsapp", PHONE))
            .await;
        views.push((
            created.location().to_string(),
            user.get(&app, created.location()).await,
        ));
        let old = insert_channel(&pool, &slug, "Old", "email", "ops@other.example").await;
        views.push((
            format!("POST {channels}/{old}/test"),
            user.post(&app, &format!("{channels}/{old}/test"), &[])
                .await,
        ));
        for query in [
            "done=sent",
            "done=confirmed",
            "done=changed&sent=2&unsent=1",
            "done=created&unsent=2",
        ] {
            views.push((
                format!("{channels}?{query}"),
                user.get(&app, &format!("{channels}?{query}")).await,
            ));
        }
        views.push((
            format!("POST {channels} (domain)"),
            user.post(
                &app,
                &channels,
                &channel_form("New", "email", "ops@other.example"),
            )
            .await,
        ));
        views.push((
            "POST code (wrong)".to_string(),
            user.post(
                &app,
                &format!("/o/{slug}/confirmations/code"),
                &[("receiver", PHONE), ("code", "abc")],
            )
            .await,
        ));
        for (what, change) in [
            (
                "POST code (too many)",
                "UPDATE receiver_confirmations SET failed_attempts = 5, failed_since = now()
                 WHERE provider = 'whatsapp'",
            ),
            (
                "POST code (expired)",
                "UPDATE receiver_confirmations
                 SET failed_attempts = 0, failed_since = NULL,
                     sent_at = now() - interval '8 days', expires_at = now() - interval '1 day'
                 WHERE provider = 'whatsapp'",
            ),
        ] {
            sqlx::query(change).execute(&pool).await.expect("change");
            views.push((
                what.to_string(),
                user.post(
                    &app,
                    &format!("/o/{slug}/confirmations/code"),
                    &[("receiver", PHONE), ("code", "123456")],
                )
                .await,
            ));
        }
        let settings = format!("/o/{slug}/settings/test");
        for form in [
            [("provider", "email"), ("receiver", "ops@other.example")],
            [("provider", "whatsapp"), ("receiver", PHONE)],
        ] {
            views.push((
                format!("POST {settings}"),
                user.post(&app, &settings, &form).await,
            ));
        }
        // The link page, before and after the confirmation, in the language
        // of the browser.
        let token = format!("{:a<40}", language.to_lowercase().replace('-', ""));
        sqlx::query(
            "INSERT INTO receiver_confirmations
                 (organization_id, provider, receiver, token_hash, sent_at, expires_at)
             SELECT id, 'email', $2, $3, now(), now() + interval '7 days'
             FROM organizations WHERE slug = $1",
        )
        .bind(&slug)
        .bind(format!("ops-{language}@example.com"))
        .bind(cronchk::users::token_hash(&token))
        .execute(&pool)
        .await
        .expect("confirmation");
        let link = format!("/confirm/{token}");
        let header = [("accept-language", *language)];
        views.push((
            link.clone(),
            common::send(&app, "GET", &link, &header, None, None).await,
        ));
        views.push((
            format!("POST {link}"),
            common::send(&app, "POST", &link, &header, Some(&[]), None).await,
        ));
        for (what, answer) in &views {
            assert!(
                answer.status.is_success() || answer.status == StatusCode::UNPROCESSABLE_ENTITY,
                "{what} ({language}): {}",
                answer.status
            );
            assert_translated(what, language, &answer.body);
        }
    }
}

// ------------------------------------------------------------------ Log

/// A log writer that keeps the text in memory.
#[derive(Clone, Default)]
struct Buffer(Arc<Mutex<Vec<u8>>>);

impl Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Buffer {
    type Writer = Buffer;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[cfg(provider_whatsapp)]
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_confirmation_event_has_ids_only(pool: PgPool) {
    let buffer = Buffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_env_filter("cronchk=trace,security=trace")
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let team = team(&pool, "open", "").await;
    accept_whatsapp(&team.server).await;
    let address = unique_address("logged");
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Email",
        "email",
        &address,
    )
    .await;
    let token = link_token(&wait_for_mail(&address, 1).await[0]);
    common::send(
        &team.app,
        "POST",
        &format!("/confirm/{token}"),
        &[],
        Some(&[]),
        None,
    )
    .await;
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "WhatsApp",
        "whatsapp",
        PHONE,
    )
    .await;
    let code = last_code(&team.server).await;
    for value in [wrong_code(&code), code.as_str()] {
        post_code(&team.app, &team.owner, PHONE, value).await;
    }
    // Two more messages to one receiver use up its limit.
    let other = "+5511987654321";
    create(
        &team.app,
        &pool,
        &team.owner,
        "acme",
        "Other",
        "whatsapp",
        other,
    )
    .await;
    for _ in 0..CONFIRMATIONS_PER_RECEIVER_PER_DAY {
        team.owner
            .post(
                &team.app,
                "/o/acme/confirmations",
                &[("provider", "whatsapp"), ("receiver", other)],
            )
            .await;
    }
    let log = String::from_utf8_lossy(&buffer.0.lock().unwrap()).into_owned();
    for event in [
        "confirmation_sent",
        "receiver_confirmed",
        "confirmation_code_failed",
        "confirmation_limited",
    ] {
        assert!(
            log.contains(&format!("event=\"{event}\"")),
            "no {event} in:\n{log}"
        );
    }
    assert!(log.contains("method=\"link\""), "{log}");
    assert!(log.contains("method=\"code\""), "{log}");
    for secret in [
        address.as_str(),
        address.to_lowercase().as_str(),
        token.as_str(),
        PHONE,
        "5511912345678",
        other,
    ] {
        assert!(!log.contains(secret), "the log contains {secret:?}:\n{log}");
    }
}
