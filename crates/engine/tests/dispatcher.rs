//! Tests for the dispatcher with a fake provider.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use cronchk::alerts::{AlertKind, NewAlert, write_alert};
use cronchk::dispatcher::{DispatchReport, Dispatcher, Outcome};
use cronchk::ping::parse_ping;
use cronchk::runs;
use cronchk_providers::{Catalog, Message, Provider, ReceiverError, SendError};
use serde_json::json;
use sqlx::{PgPool, Row};
use tokio::sync::watch;

/// A provider that records each send and gives the results in its queue
/// (success when the queue is empty).
#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(String, Message)>>,
    results: Mutex<VecDeque<Result<(), SendError>>>,
    /// The result after the queue is empty.
    always: Mutex<Option<SendError>>,
    /// Receivers that start with this text wait a long time (a provider
    /// that hangs).
    slow_receiver: Mutex<Option<String>>,
    /// The provider name (`fake` when it is not set).
    kind: Option<&'static str>,
}

#[async_trait]
impl Provider for Fake {
    fn kind(&self) -> &'static str {
        self.kind.unwrap_or("fake")
    }
    async fn check_settings(&self) -> Result<(), SendError> {
        Ok(())
    }
    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError> {
        Ok(receiver.to_string())
    }
    async fn send(&self, receiver: &str, message: &Message) -> Result<(), SendError> {
        self.sent
            .lock()
            .unwrap()
            .push((receiver.to_string(), message.clone()));
        let slow = self
            .slow_receiver
            .lock()
            .unwrap()
            .as_deref()
            .is_some_and(|prefix| receiver.starts_with(prefix));
        if slow {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        if let Some(result) = self.results.lock().unwrap().pop_front() {
            return result;
        }
        match self.always.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

struct Setup {
    pool: PgPool,
    fake: Arc<Fake>,
    dispatcher: Arc<Dispatcher>,
    organization: i64,
}

async fn setup(pool: PgPool) -> Setup {
    let organization = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert organization");
    let fake = Arc::new(Fake::default());
    let mut catalog = Catalog::default();
    catalog.insert(fake.clone());
    let dispatcher = Arc::new(Dispatcher::new(
        pool.clone(),
        Arc::new(catalog),
        "https://cronchk.example.com/".to_string(),
    ));
    Setup {
        pool,
        fake,
        dispatcher,
        organization,
    }
}

impl Setup {
    async fn channel(&self, provider: &str, receivers: &[&str]) -> i64 {
        sqlx::query_scalar(
            "INSERT INTO channels (organization_id, name, provider, receivers)
             VALUES ($1, $2, $2, $3) RETURNING id",
        )
        .bind(self.organization)
        .bind(provider)
        .bind(receivers)
        .fetch_one(&self.pool)
        .await
        .expect("insert channel")
    }

    /// A fail ping: one Failed alert, with one delivery for each receiver.
    async fn fail(&self) -> i64 {
        let ping = parse_ping(
            json!({"job": "backup", "event": "fail", "run_id": "r1", "exit_code": 2})
                .to_string()
                .as_bytes(),
        )
        .expect("ping");
        runs::record_ping(
            &self.pool,
            self.organization,
            &ping,
            &cronchk::limits::Limits::default(),
        )
        .await
        .expect("record ping")
        .job_id
    }

    async fn cycle(&self) -> DispatchReport {
        let (_keep, stop) = watch::channel(false);
        self.dispatcher.run_cycle(&stop).await.expect("cycle")
    }

    /// The status, the attempts and the last error of the only delivery.
    async fn delivery(&self) -> (String, i32, String) {
        let row = sqlx::query("SELECT status, attempts, last_error FROM deliveries")
            .fetch_one(&self.pool)
            .await
            .expect("delivery");
        (
            row.get("status"),
            row.get("attempts"),
            row.get("last_error"),
        )
    }

    /// The seconds until the next attempt of the only delivery.
    async fn wait_seconds(&self) -> f64 {
        sqlx::query_scalar(
            "SELECT extract(epoch FROM next_attempt_at - clock_timestamp())::float8 FROM deliveries",
        )
        .fetch_one(&self.pool)
        .await
        .expect("wait")
    }

    async fn make_due(&self) {
        sqlx::query(
            "UPDATE deliveries SET next_attempt_at = clock_timestamp() - interval '1 second'",
        )
        .execute(&self.pool)
        .await
        .expect("make due");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_delivery_is_sent_and_marked_sent(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    let job_id = setup.fail().await;
    let report = setup.cycle().await;
    assert_eq!(
        report,
        DispatchReport {
            sent: 1,
            retried: 0,
            failed: 0,
            refused: 0
        }
    );
    let sent = setup.fake.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    let (receiver, message) = &sent[0];
    assert_eq!(receiver, "chat-1");
    assert_eq!(message.title, "Failed: backup");
    assert_eq!(
        message.link.as_deref(),
        Some(format!("https://cronchk.example.com/o/acme/jobs/{job_id}").as_str())
    );
    assert_eq!(
        setup.delivery().await,
        ("sent".to_string(), 1, String::new())
    );
    let leased: Option<bool> = sqlx::query_scalar(
        "SELECT lease_until IS NOT NULL FROM deliveries WHERE sent_at IS NOT NULL",
    )
    .fetch_optional(&setup.pool)
    .await
    .expect("sent row");
    assert_eq!(leased, Some(false));
    // Nothing is due now.
    assert_eq!(setup.cycle().await, DispatchReport::default());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_retry_follows_the_schedule_then_fails(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    *setup.fake.always.lock().unwrap() = Some(SendError::retry("HTTP 502"));
    setup.fail().await;
    for (attempt, wait) in [(1, 60.0), (2, 300.0), (3, 900.0), (4, 1800.0), (5, 3600.0)] {
        let report = setup.cycle().await;
        assert_eq!(report.retried, 1, "attempt {attempt}");
        assert_eq!(
            setup.delivery().await,
            ("pending".to_string(), attempt, "HTTP 502".to_string())
        );
        let seconds = setup.wait_seconds().await;
        assert!(
            (wait - 10.0..=wait).contains(&seconds),
            "attempt {attempt}: {seconds}"
        );
        // Not due yet: the next cycle sends nothing.
        assert_eq!(setup.cycle().await, DispatchReport::default());
        setup.make_due().await;
    }
    assert_eq!(setup.cycle().await.failed, 1);
    let (status, attempts, error) = setup.delivery().await;
    assert_eq!((status.as_str(), attempts), ("failed", 6));
    assert!(error.contains("no more tries"), "{error}");
    assert_eq!(setup.fake.sent.lock().unwrap().len(), 6);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_longer_wait_from_the_provider_is_kept(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    setup
        .fake
        .results
        .lock()
        .unwrap()
        .push_back(Err(SendError::Retry {
            reason: "HTTP 429".into(),
            after: Some(Duration::from_secs(7200)),
        }));
    setup.fail().await;
    setup.cycle().await;
    let seconds = setup.wait_seconds().await;
    assert!((7190.0..=7200.0).contains(&seconds), "{seconds}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_permanent_error_fails_at_once(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    setup
        .fake
        .results
        .lock()
        .unwrap()
        .push_back(Err(SendError::Permanent("chat not found".into())));
    setup.fail().await;
    assert_eq!(setup.cycle().await.failed, 1);
    assert_eq!(
        setup.delivery().await,
        ("failed".to_string(), 1, "chat not found".to_string())
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_provider_that_is_not_configured_follows_the_retry_schedule(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("slack", &["C0123456789"]).await;
    setup.fail().await;
    assert_eq!(setup.cycle().await.retried, 1);
    assert_eq!(
        setup.delivery().await,
        (
            "pending".to_string(),
            1,
            "provider not configured: slack".to_string()
        )
    );
    // After the last try, the delivery fails with the same error.
    sqlx::query("UPDATE deliveries SET attempts = 5")
        .execute(&setup.pool)
        .await
        .expect("set attempts");
    setup.make_due().await;
    assert_eq!(setup.cycle().await.failed, 1);
    let (status, _, error) = setup.delivery().await;
    assert_eq!(status, "failed");
    assert!(
        error.starts_with("provider not configured: slack"),
        "{error}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_new_claim_comes_after_a_lease_ends(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    setup.fail().await;
    let first = setup.dispatcher.claim(10).await.expect("claim");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].attempts, 1);
    // The lease holds: no second claim.
    assert!(setup.dispatcher.claim(10).await.expect("claim").is_empty());
    // The dispatcher stopped during the send: the lease ends.
    sqlx::query("UPDATE deliveries SET lease_until = clock_timestamp() - interval '1 second'")
        .execute(&setup.pool)
        .await
        .expect("end lease");
    let second = setup.dispatcher.claim(10).await.expect("claim");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].attempts, 2);
    // A late result of the first attempt changes nothing.
    assert!(
        !setup
            .dispatcher
            .record(first[0].id, 1, &Outcome::Sent)
            .await
            .expect("record")
    );
    assert!(
        setup
            .dispatcher
            .record(second[0].id, 2, &Outcome::Sent)
            .await
            .expect("record")
    );
    assert_eq!(setup.delivery().await.0, "sent");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn two_dispatchers_send_each_delivery_one_time(pool: PgPool) {
    let setup = setup(pool).await;
    let receivers: Vec<String> = (0..20).map(|index| format!("chat-{index}")).collect();
    let receivers: Vec<&str> = receivers.iter().map(String::as_str).collect();
    setup.channel("fake", &receivers).await;
    setup.fail().await;
    let (_keep, stop) = watch::channel(false);
    let (first, second) = tokio::join!(
        setup.dispatcher.run_cycle(&stop),
        setup.dispatcher.run_cycle(&stop)
    );
    let sent = first.expect("first").sent + second.expect("second").sent;
    assert_eq!(sent, 20);
    assert_eq!(setup.fake.sent.lock().unwrap().len(), 20);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_test_alert_links_to_the_dashboard(pool: PgPool) {
    let setup = setup(pool).await;
    let channel = setup.channel("fake", &["chat-1"]).await;
    let mut connection = setup.pool.acquire().await.expect("connection");
    // The time of the database, as the engine uses: the dispatcher claims a
    // delivery when its time is not after `now()` of the database, and the
    // clock of the test can be ahead of the database clock (a VM clock).
    let now: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(&mut *connection)
        .await
        .expect("database clock");
    write_alert(
        &mut connection,
        &NewAlert {
            organization_id: setup.organization,
            job_id: None,
            run_number: None,
            kind: AlertKind::Test,
            alarm_number: None,
            details: json!({}),
            created_at: now,
            channel_id: Some(channel),
        },
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("write test alert");
    drop(connection);
    assert_eq!(setup.cycle().await.sent, 1);
    let sent = setup.fake.sent.lock().unwrap().clone();
    assert_eq!(sent[0].1.title, "Test message from cronchk");
    assert_eq!(
        sent[0].1.link.as_deref(),
        Some("https://cronchk.example.com/o/acme")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_stopped_cycle_claims_nothing(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    setup.fail().await;
    let (_keep, stop) = watch::channel(true);
    let report = setup.dispatcher.run_cycle(&stop).await.expect("cycle");
    assert_eq!(report, DispatchReport::default());
    assert_eq!(
        setup.delivery().await,
        ("pending".to_string(), 0, String::new())
    );
}

/// The number of sends to `receiver` that the fake got.
fn sends_to(fake: &Fake, receiver: &str) -> usize {
    fake.sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(to, _)| to == receiver)
        .count()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_slow_provider_does_not_hold_up_other_alerts(pool: PgPool) {
    let setup = setup(pool).await;
    *setup.fake.slow_receiver.lock().unwrap() = Some("slow".into());
    setup.channel("fake", &["slow", "fast"]).await;
    setup.fail().await;
    let (stopper, stop) = watch::channel(false);
    let running = tokio::spawn(cronchk::dispatcher::run(
        setup.dispatcher.clone(),
        stop,
        Arc::new(std::sync::OnceLock::new()),
        Duration::from_millis(100),
    ));
    // A second alert comes while the send to "slow" still waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let ping = parse_ping(
        json!({"job": "backup", "event": "fail", "run_id": "r2"})
            .to_string()
            .as_bytes(),
    )
    .expect("ping");
    runs::record_ping(
        &setup.pool,
        setup.organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping");
    let both_fast = tokio::time::timeout(Duration::from_secs(10), async {
        while sends_to(&setup.fake, "fast") < 2 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(
        both_fast.is_ok(),
        "the second fast alert waited for the slow send"
    );
    let _ = stopper.send(true);
    running.await.expect("dispatcher task");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_stop_gives_back_the_lease_of_a_send_in_progress(pool: PgPool) {
    let setup = setup(pool).await;
    *setup.fake.slow_receiver.lock().unwrap() = Some("slow".into());
    setup.channel("fake", &["slow"]).await;
    setup.fail().await;
    let (stopper, stop) = watch::channel(false);
    let running = tokio::spawn(cronchk::dispatcher::run(
        setup.dispatcher.clone(),
        stop,
        Arc::new(std::sync::OnceLock::new()),
        Duration::from_millis(100),
    ));
    let claimed = tokio::time::timeout(Duration::from_secs(10), async {
        while sends_to(&setup.fake, "slow") < 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(claimed.is_ok(), "the send did not start");
    let _ = stopper.send(true);
    running.await.expect("dispatcher task");
    let row = sqlx::query("SELECT status, attempts, lease_until IS NULL AS free FROM deliveries")
        .fetch_one(&setup.pool)
        .await
        .expect("delivery");
    assert_eq!(row.get::<String, _>("status"), "pending");
    assert_eq!(row.get::<i32, _>("attempts"), 0);
    assert!(row.get::<bool, _>("free"));
    // Another dispatcher can claim it at once.
    assert_eq!(setup.dispatcher.claim(10).await.expect("claim").len(), 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_hung_provider_cannot_take_all_the_places(pool: PgPool) {
    let mut setup = setup(pool).await;
    // A second provider, "other", next to the "fake" provider that hangs.
    let other = Arc::new(Fake {
        kind: Some("other"),
        ..Fake::default()
    });
    let mut catalog = Catalog::default();
    catalog.insert(setup.fake.clone());
    catalog.insert(other.clone());
    setup.dispatcher = Arc::new(Dispatcher::new(
        setup.pool.clone(),
        Arc::new(catalog),
        "https://cronchk.example.com".to_string(),
    ));
    *setup.fake.slow_receiver.lock().unwrap() = Some("slow".into());
    let slow: Vec<String> = (0..10).map(|index| format!("slow-{index}")).collect();
    let slow: Vec<&str> = slow.iter().map(String::as_str).collect();
    // The hung channel is first, so its deliveries come first in the order.
    setup.channel("fake", &slow).await;
    setup.channel("other", &["chat-1"]).await;
    setup.fail().await;
    let (stopper, stop) = watch::channel(false);
    let running = tokio::spawn(cronchk::dispatcher::run(
        setup.dispatcher.clone(),
        stop,
        Arc::new(std::sync::OnceLock::new()),
        Duration::from_millis(100),
    ));
    let sent = tokio::time::timeout(Duration::from_secs(10), async {
        while sends_to(&other, "chat-1") < 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(sent.is_ok(), "the hung provider took all the places");
    // The hung provider has at most its share of the places.
    let started = setup.fake.sent.lock().unwrap().len();
    assert_eq!(started, cronchk::dispatcher::MAX_IN_FLIGHT_PER_PROVIDER);
    let _ = stopper.send(true);
    running.await.expect("dispatcher task");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn release_does_not_change_a_recorded_result(pool: PgPool) {
    let setup = setup(pool).await;
    setup.channel("fake", &["chat-1"]).await;
    setup.fail().await;
    let claimed = setup.dispatcher.claim(10).await.expect("claim");
    let outcome = Outcome::Retry {
        error: "HTTP 502".into(),
        wait: Duration::from_secs(60),
    };
    assert!(
        setup
            .dispatcher
            .record(claimed[0].id, 1, &outcome)
            .await
            .expect("record")
    );
    // The stop came after the record: nothing to give back.
    assert_eq!(
        setup
            .dispatcher
            .release(&[(claimed[0].id, 1)])
            .await
            .expect("release"),
        0
    );
    assert_eq!(setup.delivery().await.1, 1);
}

// ------------------------------------------------------------ Fair claims

/// A new organization. Give its id.
async fn other_organization(pool: &PgPool, slug: &str) -> i64 {
    sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $1) RETURNING id")
        .bind(slug)
        .fetch_one(pool)
        .await
        .expect("insert organization")
}

/// Write `count` due deliveries of one test alert of the organization to
/// the provider "fake": the receivers `<prefix>1` to `<prefix><count>`, in
/// this order, the first one due `age_seconds` ago.
async fn due_deliveries(
    pool: &PgPool,
    organization: i64,
    count: i64,
    age_seconds: i64,
    prefix: &str,
) {
    let alert: i64 = sqlx::query_scalar(
        "INSERT INTO alerts (organization_id, kind) VALUES ($1, 'test') RETURNING id",
    )
    .bind(organization)
    .fetch_one(pool)
    .await
    .expect("insert alert");
    sqlx::query(
        "INSERT INTO deliveries (organization_id, alert_id, channel_name, provider, receiver,
                                 next_attempt_at)
         SELECT $1, $2, 'ops', 'fake', $3 || n,
                clock_timestamp() - $4 * interval '1 second' + n * interval '1 millisecond'
         FROM generate_series(1, $5) AS n",
    )
    .bind(organization)
    .bind(alert)
    .bind(prefix)
    .bind(age_seconds)
    .bind(count)
    .execute(pool)
    .await
    .expect("insert deliveries");
}

fn receivers(claimed: &[cronchk::dispatcher::Claimed]) -> Vec<String> {
    claimed
        .iter()
        .map(|delivery| delivery.receiver.clone())
        .collect()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_busy_organization_does_not_delay_the_deliveries_of_another(pool: PgPool) {
    let setup = setup(pool).await;
    let quiet = other_organization(&setup.pool, "quiet").await;
    // The busy organization has 1,000 due deliveries from an hour ago; the
    // quiet one has 1, due now.
    due_deliveries(&setup.pool, setup.organization, 1_000, 3_600, "busy-").await;
    due_deliveries(&setup.pool, quiet, 1, 0, "quiet-").await;
    // The first claim (as many as one provider sends at the same time) has
    // the delivery of the quiet organization.
    let limit = i64::try_from(cronchk::dispatcher::MAX_IN_FLIGHT_PER_PROVIDER).expect("limit");
    let claimed = setup
        .dispatcher
        .claim_for(limit, Some("fake"), &[])
        .await
        .expect("claim");
    assert_eq!(receivers(&claimed), ["busy-1", "busy-2", "quiet-1"]);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_delivery_of_a_quiet_organization_goes_out_in_the_first_sends(pool: PgPool) {
    let setup = setup(pool).await;
    let quiet = other_organization(&setup.pool, "quiet").await;
    due_deliveries(&setup.pool, setup.organization, 30, 3_600, "busy-").await;
    due_deliveries(&setup.pool, quiet, 1, 0, "quiet-").await;
    let report = setup.cycle().await;
    assert_eq!(report.sent, 31);
    let sent: Vec<String> = setup
        .fake
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|(receiver, _)| receiver.clone())
        .collect();
    let first = &sent[..cronchk::dispatcher::MAX_IN_FLIGHT_PER_PROVIDER];
    assert!(first.contains(&"quiet-1".to_string()), "{sent:?}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deliveries_in_flight_count_for_the_turn_of_their_organization(pool: PgPool) {
    let setup = setup(pool).await;
    let quiet = other_organization(&setup.pool, "quiet").await;
    due_deliveries(&setup.pool, setup.organization, 10, 3_600, "busy-").await;
    due_deliveries(&setup.pool, quiet, 1, 0, "quiet-").await;
    let claim = |limit: i64| setup.dispatcher.claim_for(limit, Some("fake"), &[]);
    // Each organization has a first place: the older delivery goes first.
    let first = claim(1).await.expect("claim");
    assert_eq!(receivers(&first), ["busy-1"]);
    // The busy organization has a delivery in flight now: the quiet one goes
    // next, although its delivery is newer.
    let second = claim(1).await.expect("claim");
    assert_eq!(receivers(&second), ["quiet-1"]);
    let third = claim(2).await.expect("claim");
    assert_eq!(receivers(&third), ["busy-2", "busy-3"]);
    // A lease that ended is not in flight: the delivery is free again, and
    // the busy organization has the first place again.
    sqlx::query(
        "UPDATE deliveries SET lease_until = clock_timestamp() - interval '1 second'
         WHERE receiver IN ('busy-1', 'busy-2', 'busy-3')",
    )
    .execute(&setup.pool)
    .await
    .expect("end leases");
    due_deliveries(&setup.pool, quiet, 1, 7_200, "late-").await;
    let fourth = claim(1).await.expect("claim");
    assert_eq!(receivers(&fourth), ["busy-1"]);
    // The claim of one provider does not take the deliveries of another
    // provider, and the claim for no provider takes them in time order.
    assert!(
        setup
            .dispatcher
            .claim_for(1, Some("other"), &[])
            .await
            .expect("claim")
            .is_empty()
    );
    assert!(
        setup
            .dispatcher
            .claim_for(1, Some("fake"), &["fake".to_string()])
            .await
            .expect("claim")
            .is_empty()
    );
    let any = setup.dispatcher.claim(1).await.expect("claim");
    assert_eq!(receivers(&any), ["late-1"]);
}
