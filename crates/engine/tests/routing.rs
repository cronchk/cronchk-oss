//! Tests for alert routing: which receivers get a delivery for an alert.

use cronchk::alerts::{AlertError, AlertKind, NewAlert, write_alert};
use cronchk::ping::parse_ping;
use cronchk::runs;
use serde_json::json;
use sqlx::PgPool;

async fn organization(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $1) RETURNING id")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("insert organization")
}

/// Make an email channel. Return its id.
async fn channel(
    pool: &PgPool,
    organization: i64,
    name: &str,
    receivers: &[&str],
    is_default: bool,
    enabled: bool,
) -> i64 {
    channel_of(
        pool,
        organization,
        name,
        "email",
        receivers,
        is_default,
        enabled,
    )
    .await
}

/// Make a channel of a provider. Return its id.
async fn channel_of(
    pool: &PgPool,
    organization: i64,
    name: &str,
    provider: &str,
    receivers: &[&str],
    is_default: bool,
    enabled: bool,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers, is_default, enabled)
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
    )
    .bind(organization)
    .bind(name)
    .bind(provider)
    .bind(receivers)
    .bind(is_default)
    .bind(enabled)
    .fetch_one(pool)
    .await
    .expect("insert channel")
}

/// Send a fail for the job `backup`, so that the store writes a Failed alert.
async fn fail(pool: &PgPool, organization: i64) -> i64 {
    let ping = parse_ping(
        json!({"job": "backup", "event": "fail"})
            .to_string()
            .as_bytes(),
    )
    .expect("valid ping");
    runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping")
    .job_id
}

async fn route(pool: &PgPool, organization: i64, job: i64, channel: i64) {
    sqlx::query(
        "INSERT INTO job_channels (organization_id, job_id, channel_id) VALUES ($1, $2, $3)",
    )
    .bind(organization)
    .bind(job)
    .bind(channel)
    .execute(pool)
    .await
    .expect("route the job");
}

/// The deliveries of the last alert: (channel name, receiver), in order.
async fn deliveries(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT channel_name, receiver FROM deliveries
         WHERE alert_id = (SELECT max(id) FROM alerts)
         ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .expect("read deliveries")
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_with_no_channels_uses_the_default_channels(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(
        &pool,
        org,
        "ops",
        &["a@example.com", "b@example.com"],
        true,
        true,
    )
    .await;
    channel(&pool, org, "dev", &["c@example.com"], false, true).await;
    channel(&pool, org, "on-call", &["d@example.com"], true, true).await;
    fail(&pool, org).await;
    assert_eq!(
        deliveries(&pool).await,
        pairs(&[
            ("ops", "a@example.com"),
            ("ops", "b@example.com"),
            ("on-call", "d@example.com")
        ])
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_with_channels_uses_only_its_own_channels(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    let dev = channel(
        &pool,
        org,
        "dev",
        &["c@example.com", "e@example.com"],
        false,
        true,
    )
    .await;
    let job = fail(&pool, org).await;
    route(&pool, org, job, dev).await;
    fail(&pool, org).await;
    assert_eq!(
        deliveries(&pool).await,
        pairs(&[("dev", "c@example.com"), ("dev", "e@example.com")])
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn disabled_channels_get_no_deliveries(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, false).await;
    channel(&pool, org, "on-call", &["d@example.com"], true, true).await;
    fail(&pool, org).await;
    assert_eq!(
        deliveries(&pool).await,
        pairs(&[("on-call", "d@example.com")])
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_whose_own_channels_are_all_disabled_gets_no_deliveries(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    let dev = channel(&pool, org, "dev", &["c@example.com"], false, false).await;
    let job = fail(&pool, org).await;
    route(&pool, org, job, dev).await;
    fail(&pool, org).await;
    assert!(deliveries(&pool).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_alert_with_no_routed_channel_stays_in_the_log(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    fail(&pool, org).await;
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM alerts")
        .fetch_one(&pool)
        .await
        .expect("count alerts");
    assert_eq!(alerts, 1);
    assert!(deliveries(&pool).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn channels_of_another_organization_are_not_used(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let other = organization(&pool, "other").await;
    channel(&pool, other, "ops", &["x@example.com"], true, true).await;
    fail(&pool, org).await;
    assert!(deliveries(&pool).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deliveries_start_pending_at_the_alert_time(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    fail(&pool, org).await;
    let (status, attempts, same_time): (String, i32, bool) = sqlx::query_as(
        "SELECT d.status, d.attempts, d.next_attempt_at = a.created_at
         FROM deliveries d JOIN alerts a ON a.id = d.alert_id",
    )
    .fetch_one(&pool)
    .await
    .expect("read delivery");
    assert_eq!((status.as_str(), attempts, same_time), ("pending", 0, true));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_test_alert_goes_to_its_channel_only_also_when_disabled(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    let dev = channel(&pool, org, "dev", &["c@example.com"], false, false).await;
    let mut connection = pool.acquire().await.expect("connection");
    write_alert(
        &mut connection,
        &NewAlert {
            organization_id: org,
            job_id: None,
            run_number: None,
            kind: AlertKind::Test,
            alarm_number: None,
            details: json!({}),
            created_at: chrono::Utc::now(),
            channel_id: Some(dev),
        },
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("write alert");
    assert_eq!(deliveries(&pool).await, pairs(&[("dev", "c@example.com")]));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_test_alert_cannot_use_a_channel_of_another_organization(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let other = organization(&pool, "other").await;
    let foreign = channel(&pool, other, "ops", &["x@example.com"], true, true).await;
    let mut connection = pool.acquire().await.expect("connection");
    let result = write_alert(
        &mut connection,
        &NewAlert {
            organization_id: org,
            job_id: None,
            run_number: None,
            kind: AlertKind::Test,
            alarm_number: None,
            details: json!({}),
            created_at: chrono::Utc::now(),
            channel_id: Some(foreign),
        },
        &cronchk::limits::Limits::default(),
    )
    .await;
    assert!(matches!(result, Err(AlertError::ChannelNotFound)));
    // The failed call leaves no alert behind.
    let alerts: i64 = sqlx::query_scalar("SELECT count(*) FROM alerts")
        .fetch_one(&pool)
        .await
        .expect("count alerts");
    assert_eq!(alerts, 0);
}

fn test_alert(organization: i64, kind: AlertKind, channel_id: Option<i64>) -> NewAlert {
    NewAlert {
        organization_id: organization,
        job_id: None,
        run_number: None,
        kind,
        alarm_number: None,
        details: json!({}),
        created_at: chrono::Utc::now(),
        channel_id,
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn only_a_test_alert_names_a_channel(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let ops = channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    let mut connection = pool.acquire().await.expect("connection");
    let no_channel = write_alert(
        &mut connection,
        &test_alert(org, AlertKind::Test, None),
        &cronchk::limits::Limits::default(),
    )
    .await;
    assert!(matches!(no_channel, Err(AlertError::BadRoute)));
    let failed_with_channel = write_alert(
        &mut connection,
        &test_alert(org, AlertKind::Failed, Some(ops)),
        &cronchk::limits::Limits::default(),
    )
    .await;
    assert!(matches!(failed_with_channel, Err(AlertError::BadRoute)));
    let mut with_alarm = test_alert(org, AlertKind::Test, Some(ops));
    with_alarm.alarm_number = Some(1);
    let test_with_alarm = write_alert(
        &mut connection,
        &with_alarm,
        &cronchk::limits::Limits::default(),
    )
    .await;
    assert!(matches!(test_with_alarm, Err(AlertError::BadRoute)));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_receiver_in_two_channels_gets_one_delivery(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(
        &pool,
        org,
        "ops",
        &["a@example.com", "b@example.com", "a@example.com"],
        true,
        true,
    )
    .await;
    channel(
        &pool,
        org,
        "on-call",
        &["a@example.com", "c@example.com"],
        true,
        true,
    )
    .await;
    fail(&pool, org).await;
    assert_eq!(
        deliveries(&pool).await,
        pairs(&[
            ("ops", "a@example.com"),
            ("ops", "b@example.com"),
            ("on-call", "c@example.com")
        ])
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_same_receiver_of_two_providers_gets_two_deliveries(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel_of(&pool, org, "tg", "telegram", &["123"], true, true).await;
    channel_of(&pool, org, "wa", "whatsapp", &["123"], true, true).await;
    fail(&pool, org).await;
    assert_eq!(
        deliveries(&pool).await,
        pairs(&[("tg", "123"), ("wa", "123")])
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_alert_needs_a_job(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    let mut connection = pool.acquire().await.expect("connection");
    let result = write_alert(
        &mut connection,
        &test_alert(org, AlertKind::Failed, None),
        &cronchk::limits::Limits::default(),
    )
    .await;
    assert!(matches!(result, Err(AlertError::BadRoute)));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn email_receivers_are_compared_in_lowercase(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["A@Example.com"], true, true).await;
    channel(&pool, org, "on-call", &[" a@example.com"], true, true).await;
    fail(&pool, org).await;
    assert_eq!(deliveries(&pool).await, pairs(&[("ops", "A@Example.com")]));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_deleted_own_channel_falls_back_to_the_default_channels(pool: PgPool) {
    let org = organization(&pool, "acme").await;
    channel(&pool, org, "ops", &["a@example.com"], true, true).await;
    let dev = channel(&pool, org, "dev", &["c@example.com"], false, true).await;
    let job = fail(&pool, org).await;
    route(&pool, org, job, dev).await;
    sqlx::query("DELETE FROM channels WHERE id = $1")
        .bind(dev)
        .execute(&pool)
        .await
        .expect("delete channel");
    fail(&pool, org).await;
    assert_eq!(deliveries(&pool).await, pairs(&[("ops", "a@example.com")]));
}
