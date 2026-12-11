//! Tests for the channels page and the settings page: each form, each role
//! in the roles table and each validation error. The HTTP providers send to
//! a local server (wiremock) through their `api_url` setting.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::http::StatusCode;
use common::{TestUser, sign_up, state_with_providers};
use cronchk::channels::{self, ChannelError, ChannelInput};
use cronchk::dispatcher::Dispatcher;
use cronchk::i18n::{LANGUAGES, file_keys};
use cronchk::provider_status::{CheckResult, ProviderStatus};
use cronchk::server::{AppState, TEST_SENDS_PER_MINUTE, router};
use cronchk_providers::{Catalog, Message, Provider, ReceiverError, SendError};
use serde_json::{Value, json};
use sqlx::PgPool;
use tracing_subscriber::fmt::MakeWriter;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The Telegram bot token of the tests.
const TELEGRAM_TOKEN: &str = "123456:test-token";
const TELEGRAM_SEND: &str = "/bot123456:test-token/sendMessage";

/// The provider tables of each provider of the catalog (Slack and WhatsApp
/// are optional: `cfg(provider_slack)`, `cfg(provider_whatsapp)`): the HTTP
/// providers use `api_url`; email uses the Mailpit of `make db-up` (no test
/// here sends email).
fn providers(api_url: &str) -> String {
    let mut tables = format!(
        "[providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\napi_url = \"{api_url}\"\n\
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

/// An organization "acme" with an owner, an admin and a member, on an
/// install with each provider of the catalog.
struct Team {
    state: AppState,
    app: Router,
    server: MockServer,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
}

async fn team(pool: &PgPool) -> Team {
    let server = MockServer::start().await;
    team_with(pool, server, None).await
}

/// A team on an install with the providers in `config` (each provider of
/// the catalog when it is `None`).
async fn team_with(pool: &PgPool, server: MockServer, config: Option<&str>) -> Team {
    let config = config.map_or_else(|| providers(&server.uri()), str::to_string);
    let state = state_with_providers(pool, &config);
    let app = router(state.clone());
    let owner = sign_up(&app, "owner@example.com", "Acme").await;
    let admin = sign_up(&app, "admin@example.com", "Admin Org").await;
    let member = sign_up(&app, "member@example.com", "Member Org").await;
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, u.id, CASE u.email WHEN 'admin@example.com' THEN 'admin' ELSE 'member' END
         FROM organizations o, users u
         WHERE o.slug = 'acme' AND u.email IN ('admin@example.com', 'member@example.com')",
    )
    .execute(pool)
    .await
    .expect("memberships");
    Team {
        state,
        app,
        server,
        owner,
        admin,
        member,
    }
}

async fn organization_id(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(pool)
        .await
        .expect("organization")
}

async fn user_id(pool: &PgPool, email: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(pool)
        .await
        .expect("user")
}

/// The channels of "acme": name, provider, receivers, default, enabled.
async fn channel_rows(pool: &PgPool) -> Vec<(String, String, Vec<String>, bool, bool)> {
    sqlx::query_as(
        "SELECT c.name, c.provider, c.receivers, c.is_default, c.enabled
         FROM channels c JOIN organizations o ON o.id = c.organization_id
         WHERE o.slug = 'acme' ORDER BY c.id",
    )
    .fetch_all(pool)
    .await
    .expect("channels")
}

async fn channel_id(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM channels WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("channel")
}

/// A channel form: name, provider, receivers, and the two checkboxes on.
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

/// Create a channel as the owner. Give its id.
async fn create(team: &Team, pool: &PgPool, name: &str, provider: &str, receivers: &str) -> i64 {
    let answer = team
        .owner
        .post(
            &team.app,
            "/o/acme/channels",
            &channel_form(name, provider, receivers),
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
    channel_id(pool, name).await
}

/// Answer Telegram sends with success.
async fn telegram_accepts(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(TELEGRAM_SEND))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": {}})))
        .mount(server)
        .await;
}

/// The `chat_id` of each Telegram send that the server got.
async fn telegram_chats(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.url.path() == TELEGRAM_SEND)
        .map(|request| {
            let body: Value = serde_json::from_slice(&request.body).expect("json body");
            body["chat_id"].as_str().expect("chat_id").to_string()
        })
        .collect()
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(pool)
        .await
        .expect("count")
}

// ---------------------------------------------------------------- Channels

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_channels_and_only_admins_get_the_forms(pool: PgPool) {
    let team = team(&pool).await;
    create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    for user in [&team.owner, &team.admin, &team.member] {
        let page = user.get(&team.app, "/o/acme/channels").await;
        assert_eq!(page.status, StatusCode::OK, "{}", user.email);
        assert!(page.body.contains("@ops_alerts"), "{}", user.email);
    }
    let member = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(!member.contains("action=\"/o/acme/channels\""));
    assert!(!member.contains("/test\""));
    let admin = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(admin.contains("action=\"/o/acme/channels\""));
    assert!(admin.contains("/test\""));
    // The form offers the configured providers only.
    for kind in cronchk_providers::KINDS {
        assert!(
            admin.contains(&format!("<option value=\"{kind}\"")),
            "{kind}"
        );
    }
    // The dashboard links to the channels and the settings.
    let dashboard = team.member.get(&team.app, "/o/acme").await.body;
    assert!(dashboard.contains("href=\"/o/acme/channels\""));
    assert!(dashboard.contains("href=\"/o/acme/settings\""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_create_change_and_delete_channels(pool: PgPool) {
    let team = team(&pool).await;
    // A member cannot create a channel.
    let refused = team
        .member
        .post(
            &team.app,
            "/o/acme/channels",
            &channel_form("Ops", "telegram", "@ops_alerts"),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(channel_rows(&pool).await.is_empty());
    // An admin can.
    let created = team
        .admin
        .post(
            &team.app,
            "/o/acme/channels",
            &channel_form("Ops", "telegram", "@ops_alerts"),
        )
        .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER);
    assert_eq!(created.location(), "/o/acme/channels?done=created");
    let id = channel_id(&pool, "Ops").await;
    let page = team.admin.get(&team.app, created.location()).await;
    assert!(page.body.contains("The channel is added."));
    // The edit page is for admins and owners.
    let edit = format!("/o/acme/channels/{id}");
    assert_eq!(
        team.member.get(&team.app, &edit).await.status,
        StatusCode::FORBIDDEN
    );
    let form = team.owner.get(&team.app, &edit).await;
    assert_eq!(form.status, StatusCode::OK);
    assert!(form.body.contains("@ops_alerts"));
    assert!(form.body.contains("value=\"Ops\""));
    // A member cannot change it; an owner can. The unchecked boxes turn off.
    let change = [
        ("name", "Ops team"),
        ("provider", "telegram"),
        ("receivers", "-1001234567890"),
    ];
    assert_eq!(
        team.member.post(&team.app, &edit, &change).await.status,
        StatusCode::FORBIDDEN
    );
    let changed = team.owner.post(&team.app, &edit, &change).await;
    assert_eq!(changed.status, StatusCode::SEE_OTHER);
    assert_eq!(changed.location(), "/o/acme/channels?done=changed");
    assert_eq!(
        channel_rows(&pool).await,
        vec![(
            "Ops team".to_string(),
            "telegram".to_string(),
            vec!["-1001234567890".to_string()],
            false,
            false
        )]
    );
    // A member cannot delete it; an admin can.
    let delete = format!("/o/acme/channels/{id}/delete");
    assert_eq!(
        team.member.post(&team.app, &delete, &[]).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(channel_rows(&pool).await.len(), 1);
    let deleted = team.admin.post(&team.app, &delete, &[]).await;
    assert_eq!(deleted.status, StatusCode::SEE_OTHER);
    assert_eq!(deleted.location(), "/o/acme/channels?done=deleted");
    assert!(channel_rows(&pool).await.is_empty());
    // A second delete changes nothing and comes back to the list, with no
    // notice.
    let again = team.admin.post(&team.app, &delete, &[]).await;
    assert_eq!(again.status, StatusCode::SEE_OTHER);
    assert_eq!(again.location(), "/o/acme/channels");
    // The page of a deleted channel is gone.
    assert_eq!(
        team.admin.get(&team.app, &edit).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        team.admin.post(&team.app, &edit, &change).await.status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_delete_removes_the_channel_from_the_jobs(pool: PgPool) {
    let team = team(&pool).await;
    let id = create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let kept = create(&team, &pool, "Kept", "telegram", "@kept_alerts").await;
    let organization = organization_id(&pool).await;
    let job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (organization_id, name) VALUES ($1, 'backup') RETURNING id",
    )
    .bind(organization)
    .fetch_one(&pool)
    .await
    .expect("job");
    sqlx::query(
        "INSERT INTO job_channels (organization_id, job_id, channel_id)
         VALUES ($1, $2, $3), ($1, $2, $4)",
    )
    .bind(organization)
    .bind(job)
    .bind(id)
    .bind(kept)
    .execute(&pool)
    .await
    .expect("job channels");
    let deleted = team
        .admin
        .post(&team.app, &format!("/o/acme/channels/{id}/delete"), &[])
        .await;
    assert_eq!(deleted.status, StatusCode::SEE_OTHER);
    let links: Vec<i64> = sqlx::query_scalar("SELECT channel_id FROM job_channels")
        .fetch_all(&pool)
        .await
        .expect("links");
    assert_eq!(links, [kept]);
    assert_eq!(count(&pool, "SELECT count(*) FROM jobs").await, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn receivers_are_stored_in_their_normal_form(pool: PgPool) {
    let team = team(&pool).await;
    create(
        &team,
        &pool,
        "Telegram",
        "telegram",
        " @ops_alerts \r\n\n-1001234567890\n@ops_alerts\n",
    )
    .await;
    #[cfg(provider_slack)]
    create(&team, &pool, "Slack", "slack", "  C0123456789  ").await;
    create(
        &team,
        &pool,
        "Email",
        "email",
        "Ops@Example.COM\nana@example.com\nops@example.com\nOps@example.com",
    )
    .await;
    #[cfg(provider_whatsapp)]
    create(&team, &pool, "WhatsApp", "whatsapp", "+55 (11) 91234-5678").await;
    // Twenty receivers and a repeat: the repeat does not count.
    let twenty = (1..=20)
        .map(|n| format!("@ops_alerts_{n:02}"))
        .chain(std::iter::once("@ops_alerts_01".to_string()))
        .collect::<Vec<_>>()
        .join("\n");
    create(&team, &pool, "Twenty", "telegram", &twenty).await;
    let receivers: Vec<Vec<String>> = channel_rows(&pool)
        .await
        .into_iter()
        .map(|(_, _, receivers, _, _)| receivers)
        .collect();
    let mut expected = vec![vec![
        "@ops_alerts".to_string(),
        "-1001234567890".to_string(),
    ]];
    #[cfg(provider_slack)]
    expected.push(vec!["C0123456789".to_string()]);
    // The part before @ keeps its case; the domain is in lowercase. The
    // routing compares email addresses in lowercase, so the channel keeps the
    // first of the addresses that differ only in case.
    expected.push(vec![
        "Ops@example.com".to_string(),
        "ana@example.com".to_string(),
    ]);
    #[cfg(provider_whatsapp)]
    expected.push(vec!["+5511912345678".to_string()]);
    expected.push((1..=20).map(|n| format!("@ops_alerts_{n:02}")).collect());
    assert_eq!(receivers, expected);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_validation_error_is_shown_and_nothing_is_written(pool: PgPool) {
    let team = team(&pool).await;
    create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let long_name = "n".repeat(61);
    let many = (1..=21)
        .map(|n| format!("@ops_alerts_{n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    // Slack and WhatsApp add cases when the catalog has them.
    #[cfg_attr(not(all(provider_slack, provider_whatsapp)), allow(unused_mut))]
    let mut cases: Vec<(Vec<(&str, &str)>, &str)> = vec![
        (
            channel_form("", "telegram", "@ops_alerts"),
            "Write a channel name of 1 to 60 characters.",
        ),
        (
            channel_form(&long_name, "telegram", "@ops_alerts"),
            "Write a channel name of 1 to 60 characters.",
        ),
        (
            channel_form("Ops", "telegram", "@other_alerts"),
            "A channel with this name exists.",
        ),
        (
            channel_form("New", "pagerduty", "x"),
            "Select a provider from the list.",
        ),
        (
            channel_form("New", "", "x"),
            "Select a provider from the list.",
        ),
        (
            channel_form("New", "telegram", " \n \n"),
            "Write at least one receiver.",
        ),
        (
            channel_form("New", "telegram", &many),
            "A channel can have at most 20 receivers.",
        ),
        (
            channel_form("New", "telegram", "@ops_alerts\nhello world"),
            "Line 2: “hello world” is not a valid receiver. Write a chat ID",
        ),
        (
            channel_form("New", "email", "\nnot-an-email"),
            "Line 2: “not-an-email” is not a valid receiver. Write an email address",
        ),
    ];
    #[cfg(provider_slack)]
    cases.push((
        channel_form("New", "slack", "#general"),
        "Line 1: “#general” is not a valid receiver. Write a channel ID",
    ));
    #[cfg(provider_whatsapp)]
    cases.push((
        channel_form("New", "whatsapp", "11 91234-5678"),
        "Line 1: “11 91234-5678” is not a valid receiver. Write a phone number",
    ));
    for (form, message) in &cases {
        let answer = team.admin.post(&team.app, "/o/acme/channels", form).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        assert!(answer.body.contains(message), "{message}:\n{}", answer.body);
    }
    // The form keeps the input.
    let answer = team
        .admin
        .post(
            &team.app,
            "/o/acme/channels",
            &channel_form("Kept name", "email", "not-an-email"),
        )
        .await;
    assert!(answer.body.contains("value=\"Kept name\""));
    assert!(answer.body.contains("<option value=\"email\" selected>"));
    assert!(answer.body.contains(">not-an-email</textarea>"));
    assert_eq!(channel_rows(&pool).await.len(), 1);
    // The same errors on the edit form, which keeps the channel as it was.
    let edit = format!("/o/acme/channels/{}", channel_id(&pool, "Ops").await);
    create(&team, &pool, "Other", "telegram", "@other_alerts").await;
    for (form, message) in [
        (
            channel_form("Other", "telegram", "@ops_alerts"),
            "A channel with this name exists.",
        ),
        (
            channel_form("Ops", "telegram", "bad receiver"),
            "Line 1: “bad receiver” is not a valid receiver.",
        ),
    ] {
        let answer = team.owner.post(&team.app, &edit, &form).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        assert!(answer.body.contains(message), "{message}");
    }
    assert_eq!(
        channel_rows(&pool).await[0].2,
        vec!["@ops_alerts".to_string()]
    );
    // A form that cannot be read gets 400.
    let repeated = team
        .admin
        .post(
            &team.app,
            "/o/acme/channels",
            &[("name", "a"), ("name", "b")],
        )
        .await;
    assert_eq!(repeated.status, StatusCode::BAD_REQUEST);
    // A bad id in a path gets 400.
    let bad = team.admin.get(&team.app, "/o/acme/channels/abc").await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_provider_that_the_install_does_not_configure_is_refused(pool: PgPool) {
    let server = MockServer::start().await;
    let config = format!(
        "[providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\napi_url = \"{}\"\n",
        server.uri()
    );
    let team = team_with(&pool, server, Some(&config)).await;
    let page = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("<option value=\"telegram\""));
    assert!(!page.contains("<option value=\"slack\""));
    let refused = team
        .admin
        .post(
            &team.app,
            "/o/acme/channels",
            &channel_form("Slack", "slack", "C0123456789"),
        )
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(refused.body.contains("Select a provider from the list."));
    // A channel of a provider that the operator removed: the list marks it,
    // has no test button for it, and its test is refused.
    let organization = organization_id(&pool).await;
    let old: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Old', 'slack', '{C0123456789}') RETURNING id",
    )
    .bind(organization)
    .fetch_one(&pool)
    .await
    .expect("channel");
    let page = team.admin.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains("Not configured"));
    assert!(!page.contains(&format!("/channels/{old}/test")));
    let test = team
        .admin
        .post(&team.app, &format!("/o/acme/channels/{old}/test"), &[])
        .await;
    assert_eq!(test.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        test.body
            .contains("does not configure the provider of this channel")
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM alerts").await, 0);
    let edit = team
        .admin
        .get(&team.app, &format!("/o/acme/channels/{old}"))
        .await;
    assert!(edit.body.contains("does not configure the provider Slack"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_install_with_no_providers_offers_no_form(pool: PgPool) {
    let team = team_with(&pool, MockServer::start().await, Some("")).await;
    let page = team.owner.get(&team.app, "/o/acme/channels").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("This install has no notification providers.")
    );
    assert!(!page.body.contains("action=\"/o/acme/channels\""));
    let settings = team.owner.get(&team.app, "/o/acme/settings").await;
    assert!(
        settings
            .body
            .contains("This install has no notification providers.")
    );
    assert!(!settings.body.contains("/settings/test"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_channel_test_goes_through_the_dispatcher(pool: PgPool) {
    let team = team(&pool).await;
    telegram_accepts(&team.server).await;
    let id = create(
        &team,
        &pool,
        "Ops",
        "telegram",
        "@ops_alerts\n-1001234567890",
    )
    .await;
    let test = format!("/o/acme/channels/{id}/test");
    assert_eq!(
        team.member.post(&team.app, &test, &[]).await.status,
        StatusCode::FORBIDDEN
    );
    // A disabled channel still gets a test.
    sqlx::query("UPDATE channels SET enabled = false WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .expect("disable");
    let answer = team.admin.post(&team.app, &test, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), "/o/acme/channels?done=tested");
    let page = team.admin.get(&team.app, answer.location()).await;
    assert!(page.body.contains("The test alert is in the queue."));
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM alerts WHERE kind = 'test' AND job_id IS NULL"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM deliveries WHERE channel_name = 'Ops' AND status = 'pending'"
        )
        .await,
        2
    );
    // The page does not send: the dispatcher does.
    assert!(telegram_chats(&team.server).await.is_empty());
    let dispatcher = Arc::new(Dispatcher::new(
        pool.clone(),
        team.state.catalog.clone(),
        team.state.config.public_url.clone(),
    ));
    let (_keep, stop) = tokio::sync::watch::channel(false);
    let report = dispatcher.run_cycle(&stop).await.expect("cycle");
    assert_eq!(report.sent, 2);
    let mut chats = telegram_chats(&team.server).await;
    chats.sort();
    assert_eq!(chats, ["-1001234567890", "@ops_alerts"]);
    // A test of a channel of another organization, or of no channel, gets
    // 404.
    let missing = team
        .admin
        .post(&team.app, "/o/acme/channels/999999/test", &[])
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn test_sends_have_a_limit_for_each_user(pool: PgPool) {
    let team = team(&pool).await;
    telegram_accepts(&team.server).await;
    let id = create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let test = format!("/o/acme/channels/{id}/test");
    // A test that cannot go does not count: an unknown channel, or a channel
    // of a provider that the install does not configure.
    let organization = organization_id(&pool).await;
    let old: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Old', 'pagerduty', '{x}') RETURNING id",
    )
    .bind(organization)
    .fetch_one(&pool)
    .await
    .expect("channel");
    for _ in 0..TEST_SENDS_PER_MINUTE {
        let missing = team
            .admin
            .post(&team.app, "/o/acme/channels/999999/test", &[])
            .await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        let refused = team
            .admin
            .post(&team.app, &format!("/o/acme/channels/{old}/test"), &[])
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    // The channel tests and the provider tests share the limit.
    for _ in 0..TEST_SENDS_PER_MINUTE - 1 {
        let answer = team.admin.post(&team.app, &test, &[]).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER);
    }
    let provider_test = [("provider", "telegram"), ("receiver", "@ops_alerts")];
    let answer = team
        .admin
        .post(&team.app, "/o/acme/settings/test", &provider_test)
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    // A provider test with a bad receiver does not count.
    let typo = team
        .admin
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "telegram"), ("receiver", "x")],
        )
        .await;
    assert_eq!(typo.status, StatusCode::UNPROCESSABLE_ENTITY);
    let limited = team.admin.post(&team.app, &test, &[]).await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers["retry-after"], "60");
    let limited = team
        .admin
        .post(&team.app, "/o/acme/settings/test", &provider_test)
        .await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    // The limit is for each user: the owner can still test.
    let owner = team.owner.post(&team.app, &test, &[]).await;
    assert_eq!(owner.status, StatusCode::SEE_OTHER);
    let alerts = count(&pool, "SELECT count(*) FROM alerts").await;
    assert_eq!(alerts, i64::from(TEST_SENDS_PER_MINUTE));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_page_asks_for_a_second_channel_type(pool: PgPool) {
    const HINT: &str = "Add a second channel type.";
    let team = team(&pool).await;
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(!page.contains(HINT), "no channel");
    create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    create(&team, &pool, "Ops 2", "telegram", "-1001234567890").await;
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains(HINT), "one provider");
    // An email channel (written here, so that no confirmation goes out).
    let email: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Email', 'email', '{ops@example.com}') RETURNING id",
    )
    .bind(organization_id(&pool).await)
    .fetch_one(&pool)
    .await
    .expect("email channel");
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(!page.contains(HINT), "two providers");
    // A disabled channel does not count.
    sqlx::query("UPDATE channels SET enabled = false WHERE id = $1")
        .bind(email)
        .execute(&pool)
        .await
        .expect("disable");
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains(HINT), "one enabled provider");
    // A channel of a provider that the install does not configure does not
    // count either: it sends nothing.
    let organization = organization_id(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Old', 'pagerduty', '{x}')",
    )
    .bind(organization)
    .execute(&pool)
    .await
    .expect("channel");
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(page.contains(HINT), "one configured provider");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_install_with_one_provider_does_not_ask_for_a_second_type(pool: PgPool) {
    let server = MockServer::start().await;
    let config = format!(
        "[providers.telegram]\nbot_token = \"{TELEGRAM_TOKEN}\"\napi_url = \"{}\"\n",
        server.uri()
    );
    let team = team_with(&pool, server, Some(&config)).await;
    create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let page = team.member.get(&team.app, "/o/acme/channels").await.body;
    assert!(!page.contains("Add a second channel type."));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn another_organization_cannot_touch_these_channels(pool: PgPool) {
    let team = team(&pool).await;
    let id = create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    // Through the other organization: the channel is not there.
    let edit = format!("/o/other/channels/{id}");
    assert_eq!(
        other.get(&team.app, &edit).await.status,
        StatusCode::NOT_FOUND
    );
    let change = channel_form("Mine", "telegram", "@mine_alerts");
    assert_eq!(
        other.post(&team.app, &edit, &change).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        other
            .post(&team.app, &format!("{edit}/test"), &[])
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    other.post(&team.app, &format!("{edit}/delete"), &[]).await;
    // Through the organization of the channel: not a member.
    for path in [
        format!("/o/acme/channels/{id}"),
        "/o/acme/channels".to_string(),
        "/o/acme/settings".to_string(),
    ] {
        assert_eq!(
            other.get(&team.app, &path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        other
            .post(&team.app, &format!("/o/acme/channels/{id}/delete"), &[])
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        channel_rows(&pool).await[0].2,
        vec!["@ops_alerts".to_string()]
    );
    assert_eq!(count(&pool, "SELECT count(*) FROM alerts").await, 0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_role_that_changed_during_the_request_counts(pool: PgPool) {
    let team = team(&pool).await;
    let id = create(&team, &pool, "Ops", "telegram", "@ops_alerts").await;
    let organization = organization_id(&pool).await;
    let admin_id = user_id(&pool, "admin@example.com").await;
    let owner_id = user_id(&pool, "owner@example.com").await;
    // The handler saw "admin"; then the owner demoted the admin.
    sqlx::query("UPDATE memberships SET role = 'member' WHERE user_id = $1")
        .bind(admin_id)
        .execute(&pool)
        .await
        .expect("demote");
    let catalog = &team.state.catalog;
    let policy = &team.state.receiver_policy;
    let input = ChannelInput {
        name: "New".into(),
        provider: "telegram".into(),
        receivers: "@new_alerts".into(),
        is_default: true,
        enabled: true,
    };
    let limits = &cronchk::limits::Limits::default();
    let created = channels::create(
        &pool,
        catalog,
        policy,
        organization,
        admin_id,
        &input,
        limits,
    )
    .await;
    assert!(
        matches!(created, Err(ChannelError::Forbidden)),
        "{created:?}"
    );
    let updated =
        channels::update(&pool, catalog, policy, organization, admin_id, id, &input).await;
    assert!(
        matches!(updated, Err(ChannelError::Forbidden)),
        "{updated:?}"
    );
    let deleted = channels::delete(&pool, organization, admin_id, id).await;
    assert!(
        matches!(deleted, Err(ChannelError::Forbidden)),
        "{deleted:?}"
    );
    let tested =
        channels::send_test(&pool, catalog, policy, organization, admin_id, id, limits).await;
    assert!(matches!(tested, Err(ChannelError::Forbidden)), "{tested:?}");
    // An admin cannot change the settings; the owner can.
    let settings =
        cronchk::orgs::change_settings(&pool, organization, admin_id, "Acme", "en-US").await;
    assert!(
        matches!(settings, Err(cronchk::orgs::SettingsError::Forbidden)),
        "{settings:?}"
    );
    let settings =
        cronchk::orgs::change_settings(&pool, organization, owner_id, " Acme 2 ", "pt-BR").await;
    assert_eq!(
        settings.expect("settings"),
        ("Acme 2".to_string(), "pt-BR".to_string())
    );
    assert_eq!(channel_rows(&pool).await.len(), 1);
}

// ---------------------------------------------------------------- Settings

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_settings_and_only_the_owner_changes_them(pool: PgPool) {
    let team = team(&pool).await;
    for user in [&team.owner, &team.admin, &team.member] {
        let page = user.get(&team.app, "/o/acme/settings").await;
        assert_eq!(page.status, StatusCode::OK, "{}", user.email);
        assert!(page.body.contains("Acme"), "{}", user.email);
    }
    let owner = team.owner.get(&team.app, "/o/acme/settings").await.body;
    assert!(owner.contains("action=\"/o/acme/settings\""));
    assert!(owner.contains("action=\"/o/acme/settings/test\""));
    let admin = team.admin.get(&team.app, "/o/acme/settings").await.body;
    assert!(!admin.contains("action=\"/o/acme/settings\""));
    assert!(admin.contains("Only an owner can change these settings."));
    assert!(admin.contains("action=\"/o/acme/settings/test\""));
    let member = team.member.get(&team.app, "/o/acme/settings").await.body;
    assert!(!member.contains("action=\"/o/acme/settings\""));
    assert!(!member.contains("action=\"/o/acme/settings/test\""));

    let change = [("name", "Acme Corp"), ("language", "pt-BR")];
    for user in [&team.admin, &team.member] {
        let answer = user.post(&team.app, "/o/acme/settings", &change).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", user.email);
    }
    let settings = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT name, language FROM organizations WHERE slug = 'acme'",
        )
        .fetch_one(&pool)
        .await
        .expect("organization")
    };
    assert_eq!(settings().await, ("Acme".into(), "en-US".into()));
    let saved = team
        .owner
        .post(&team.app, "/o/acme/settings", &change)
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER);
    assert_eq!(saved.location(), "/o/acme/settings?saved=1");
    assert_eq!(settings().await, ("Acme Corp".into(), "pt-BR".into()));
    let page = team.owner.get(&team.app, saved.location()).await.body;
    assert!(page.contains("The settings are saved."));
    assert!(page.contains("value=\"Acme Corp\""));
    assert!(page.contains("<option value=\"pt-BR\" selected>"));
    // The slug does not change.
    assert_eq!(
        team.member.get(&team.app, "/o/acme").await.status,
        StatusCode::OK
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_settings_error_is_shown(pool: PgPool) {
    let team = team(&pool).await;
    let long_name = "n".repeat(81);
    for (form, message) in [
        (
            [("name", "  "), ("language", "en-US")],
            "Write an organization name of 1 to 80 characters.",
        ),
        (
            [("name", long_name.as_str()), ("language", "en-US")],
            "Write an organization name of 1 to 80 characters.",
        ),
        (
            [("name", "Acme"), ("language", "fr-FR")],
            "Select a language from the list.",
        ),
    ] {
        let answer = team.owner.post(&team.app, "/o/acme/settings", &form).await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        assert!(answer.body.contains(message), "{message}");
    }
    let name: String = sqlx::query_scalar("SELECT name FROM organizations WHERE slug = 'acme'")
        .fetch_one(&pool)
        .await
        .expect("name");
    assert_eq!(name, "Acme");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_settings_page_shows_the_status_of_each_provider(pool: PgPool) {
    let team = team(&pool).await;
    let kinds = cronchk_providers::KINDS.len();
    let page = team.member.get(&team.app, "/o/acme/settings").await.body;
    assert_eq!(page.matches("Not tested yet").count(), kinds);
    team.state
        .provider_status
        .record("telegram", CheckResult::Ok);
    team.state
        .provider_status
        .record("email", CheckResult::Failed);
    let page = team.member.get(&team.app, "/o/acme/settings").await.body;
    assert!(page.contains("Works"));
    assert!(page.contains("Does not work"));
    assert_eq!(page.matches("Not tested yet").count(), kinds - 2);
    assert_eq!(page.matches("Tested 20").count(), 2);
    team.state
        .provider_status
        .record("email", CheckResult::TimedOut);
    let page = team.member.get(&team.app, "/o/acme/settings").await.body;
    assert!(page.contains("No answer in time"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_provider_test_sends_at_once_and_shows_the_result(pool: PgPool) {
    let team = team(&pool).await;
    Mock::given(method("POST"))
        .and(path(TELEGRAM_SEND))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": {}})))
        .up_to_n_times(1)
        .mount(&team.server)
        .await;
    Mock::given(method("POST"))
        .and(path(TELEGRAM_SEND))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({"ok": false, "error_code": 400, "description": "Bad Request: chat not found"}),
        ))
        .mount(&team.server)
        .await;
    let form = [("provider", "telegram"), ("receiver", "  -1001234567890 ")];
    assert_eq!(
        team.member
            .post(&team.app, "/o/acme/settings/test", &form)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let sent = team
        .admin
        .post(&team.app, "/o/acme/settings/test", &form)
        .await;
    assert_eq!(sent.status, StatusCode::OK);
    assert!(
        sent.body
            .contains("The provider accepted the test message.")
    );
    // The receiver goes out in its normal form, with the test text.
    assert_eq!(telegram_chats(&team.server).await, ["-1001234567890"]);
    let requests = team.server.received_requests().await.expect("requests");
    let body: Value = serde_json::from_slice(&requests[0].body).expect("json");
    let text = body["text"].as_str().expect("text");
    assert!(text.contains("Acme"), "{text}");
    assert!(text.contains("https://c.example.com/o/acme"), "{text}");
    // A refused send shows the error of the provider.
    let failed = team
        .owner
        .post(&team.app, "/o/acme/settings/test", &form)
        .await;
    assert_eq!(failed.status, StatusCode::OK);
    assert!(
        failed
            .body
            .contains("The provider did not accept the test message: permanent error: HTTP 400"),
        "{}",
        failed.body
    );
    assert!(failed.body.contains("chat not found"));
    // The form keeps the provider and the receiver.
    assert!(failed.body.contains("<option value=\"telegram\" selected>"));
    assert!(failed.body.contains("value=\"  -1001234567890 \""));
    // Bad input gets 422 and sends nothing.
    for (form, message) in [
        (
            [("provider", "telegram"), ("receiver", "not a chat")],
            "The receiver is not valid. Write a chat ID",
        ),
        (
            [("provider", "email"), ("receiver", "ops@")],
            "The receiver is not valid. Write an email address",
        ),
        (
            [("provider", "pagerduty"), ("receiver", "x")],
            "Select a provider from the list.",
        ),
    ] {
        let answer = team
            .admin
            .post(&team.app, "/o/acme/settings/test", &form)
            .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{message}");
        assert!(answer.body.contains(message), "{message}");
    }
    assert_eq!(telegram_chats(&team.server).await.len(), 2);
    // A provider test writes no alert.
    assert_eq!(count(&pool, "SELECT count(*) FROM alerts").await, 0);
}

// ----------------------------------------------------------- Translations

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

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_channel_and_settings_views_render_in_each_language(pool: PgPool) {
    let server = MockServer::start().await;
    telegram_accepts(&server).await;
    let state = state_with_providers(&pool, &providers(&server.uri()));
    state.provider_status.record("telegram", CheckResult::Ok);
    state.provider_status.record("email", CheckResult::Failed);
    let app = router(state);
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
        let many = (1..=21)
            .map(|n| format!("@ops_alerts_{n:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut views = Vec::new();
        // The list with a channel of one provider (the second-type hint), a
        // disabled channel and a channel of a provider that is not
        // configured; each notice; each form error.
        let created = user
            .post(
                &app,
                &channels,
                &channel_form("Ops", "telegram", "@ops_alerts"),
            )
            .await;
        assert_eq!(created.status, StatusCode::SEE_OTHER, "{language}");
        sqlx::query(
            "INSERT INTO channels (organization_id, name, provider, receivers, enabled)
             SELECT id, 'Old', 'pagerduty', '{x}', false FROM organizations WHERE slug = $1",
        )
        .bind(&slug)
        .execute(&pool)
        .await
        .expect("channel");
        let id: i64 = sqlx::query_scalar(
            "SELECT c.id FROM channels c JOIN organizations o ON o.id = c.organization_id
             WHERE o.slug = $1 AND c.name = 'Ops'",
        )
        .bind(&slug)
        .fetch_one(&pool)
        .await
        .expect("channel id");
        for done in ["created", "changed", "deleted", "tested"] {
            views.push((
                format!("{channels}?done={done}"),
                user.get(&app, &format!("{channels}?done={done}")).await,
            ));
        }
        for form in [
            channel_form("", "telegram", "x"),
            channel_form("Ops", "telegram", "@ops_alerts"),
            channel_form("New", "nothing", "x"),
            channel_form("New", "telegram", ""),
            channel_form("New", "telegram", &many),
            channel_form("New", "whatsapp", "123"),
        ] {
            views.push((
                format!("POST {channels}"),
                user.post(&app, &channels, &form).await,
            ));
        }
        let edit = format!("{channels}/{id}");
        views.push((edit.clone(), user.get(&app, &edit).await));
        views.push((
            format!("POST {edit}"),
            user.post(&app, &edit, &channel_form("Ops", "slack", "x"))
                .await,
        ));
        let old: i64 = sqlx::query_scalar(
            "SELECT c.id FROM channels c JOIN organizations o ON o.id = c.organization_id
             WHERE o.slug = $1 AND c.name = 'Old'",
        )
        .bind(&slug)
        .fetch_one(&pool)
        .await
        .expect("old channel id");
        views.push((
            format!("{channels}/{old}"),
            user.get(&app, &format!("{channels}/{old}")).await,
        ));
        views.push((
            format!("POST {channels}/{old}/test"),
            user.post(&app, &format!("{channels}/{old}/test"), &[])
                .await,
        ));
        // The settings: the saved notice, a form error, and each provider
        // test result.
        let settings = format!("/o/{slug}/settings");
        views.push((
            format!("{settings}?saved=1"),
            user.get(&app, &format!("{settings}?saved=1")).await,
        ));
        views.push((
            format!("POST {settings}"),
            user.post(&app, &settings, &[("name", ""), ("language", language)])
                .await,
        ));
        for form in [
            [("provider", "telegram"), ("receiver", "@ops_alerts")],
            [("provider", "slack"), ("receiver", "C0123456789")],
            [("provider", "telegram"), ("receiver", "x")],
            [("provider", "nothing"), ("receiver", "x")],
        ] {
            views.push((
                format!("POST {settings}/test"),
                user.post(&app, &format!("{settings}/test"), &form).await,
            ));
        }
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

// --------------------------------------------------------- Provider check

/// The result that makes the settings check of `Checked` panic.
const PANIC: &str = "panic";

/// A provider whose settings check gives a fixed result.
struct Checked {
    kind: &'static str,
    result: Result<(), SendError>,
}

#[async_trait]
impl Provider for Checked {
    fn kind(&self) -> &'static str {
        self.kind
    }
    async fn check_settings(&self) -> Result<(), SendError> {
        if self.result == Err(SendError::Permanent(PANIC.into())) {
            panic!("a provider check panics");
        }
        self.result.clone()
    }
    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError> {
        Ok(receiver.to_string())
    }
    async fn send(&self, _receiver: &str, _message: &Message) -> Result<(), SendError> {
        Ok(())
    }
}

#[tokio::test]
async fn the_provider_check_records_the_status() {
    let mut catalog = Catalog::default();
    catalog.insert(Arc::new(Checked {
        kind: "telegram",
        result: Ok(()),
    }));
    catalog.insert(Arc::new(Checked {
        kind: "slack",
        result: Err(SendError::Permanent("the token is not valid".into())),
    }));
    // A check that stops with a panic counts as failed.
    catalog.insert(Arc::new(Checked {
        kind: "whatsapp",
        result: Err(SendError::Permanent(PANIC.into())),
    }));
    let status = Arc::new(ProviderStatus::default());
    assert_eq!(status.get("telegram"), None);
    cronchk::dispatcher::check_providers(Arc::new(catalog), status.clone()).await;
    assert_eq!(
        status.get("telegram").map(|check| check.result),
        Some(CheckResult::Ok)
    );
    assert_eq!(
        status.get("slack").map(|check| check.result),
        Some(CheckResult::Failed)
    );
    assert_eq!(
        status.get("whatsapp").map(|check| check.result),
        Some(CheckResult::Failed)
    );
    assert_eq!(status.get("email"), None);
}

// ---------------------------------------------------------------- Log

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

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_change_writes_a_security_event_with_ids_only(pool: PgPool) {
    let buffer = Buffer::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(buffer.clone())
        .with_ansi(false)
        .with_env_filter("cronchk=trace,security=trace")
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let team = team(&pool).await;
    Mock::given(method("POST"))
        .and(path(TELEGRAM_SEND))
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({"ok": false, "description": "Bad Request: chat @secret_chat not found"}),
        ))
        .mount(&team.server)
        .await;
    let id = create(&team, &pool, "Ops", "email", "ana.receiver@example.com").await;
    let edit = format!("/o/acme/channels/{id}");
    let changed = team
        .owner
        .post(
            &team.app,
            &edit,
            &channel_form("Ops", "telegram", "@secret_chat"),
        )
        .await;
    assert_eq!(changed.status, StatusCode::SEE_OTHER);
    let tested = team
        .owner
        .post(&team.app, &format!("{edit}/test"), &[])
        .await;
    assert_eq!(tested.status, StatusCode::SEE_OTHER);
    let deleted = team
        .owner
        .post(&team.app, &format!("{edit}/delete"), &[])
        .await;
    assert_eq!(deleted.status, StatusCode::SEE_OTHER);
    let saved = team
        .owner
        .post(
            &team.app,
            "/o/acme/settings",
            &[("name", "Acme"), ("language", "en-US")],
        )
        .await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER);
    let provider_test = team
        .owner
        .post(
            &team.app,
            "/o/acme/settings/test",
            &[("provider", "telegram"), ("receiver", "@secret_chat")],
        )
        .await;
    assert!(provider_test.body.contains("secret_chat not found"));

    let log = String::from_utf8_lossy(&buffer.0.lock().unwrap()).into_owned();
    for event in [
        "channel_created",
        "channel_changed",
        "channel_tested",
        "channel_deleted",
        "settings_changed",
        "provider_tested",
    ] {
        assert!(
            log.contains(&format!("event=\"{event}\"")),
            "no {event} in:\n{log}"
        );
    }
    assert!(log.contains("result=\"failed\""), "{log}");
    for secret in ["ana.receiver@example.com", "secret_chat", TELEGRAM_TOKEN] {
        assert!(!log.contains(secret), "the log contains {secret:?}:\n{log}");
    }
}
