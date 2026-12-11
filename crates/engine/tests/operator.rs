//! Tests for the operator functions of a shared install (H2): the deletion of
//! an organization and of a user on request, and a password reset.

mod common;

use cronchk::limits::Limits;
use cronchk::logs::LogFormat;
use cronchk::members::{self, DeleteUserError};
use cronchk::orgs;
use cronchk::ping::parse_ping;
use cronchk::runs;
use cronchk::users::{self, InputError, ResetError, SignupInput};
use serde_json::json;
use sqlx::PgPool;

const PASSWORD: &str = "correct horse battery";

/// A user with a new organization: the id of the user and of the
/// organization, and the slug.
async fn owner(pool: &PgPool, email: &str, organization: &str) -> (i64, i64, String) {
    let created = users::create_user(
        pool,
        &SignupInput {
            name: "Owner".into(),
            email: email.into(),
            password: PASSWORD.into(),
            language: "en-US".into(),
            organization: organization.into(),
        },
    )
    .await
    .expect("create user");
    let organization_id: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
        .bind(&created.slug)
        .fetch_one(pool)
        .await
        .expect("organization");
    (created.user.id, organization_id, created.slug)
}

/// Add `user_id` to the organization with `role`.
async fn add_member(pool: &PgPool, organization_id: i64, user_id: i64, role: &str) {
    sqlx::query("INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, $3)")
        .bind(organization_id)
        .bind(user_id)
        .bind(role)
        .execute(pool)
        .await
        .expect("insert membership");
}

/// Give the organization a row in each of its tables: a second member, an
/// invitation, an API key, a channel, a job with a Failed run and an alert
/// with a delivery, the channel of the job, and a receiver confirmation.
async fn fill(pool: &PgPool, organization_id: i64, owner_id: i64, member_email: &str) {
    let (member_id, _, _) = owner(pool, member_email, &format!("Own {member_email}")).await;
    add_member(pool, organization_id, member_id, "member").await;
    members::invite(
        pool,
        organization_id,
        owner_id,
        "invited@example.com",
        "member",
    )
    .await
    .expect("invite");
    let key = cronchk::keys::generate_key();
    sqlx::query(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash) VALUES ($1, 'k', $2, $3)",
    )
    .bind(organization_id)
    .bind(&key.shown)
    .bind(&key.hash)
    .execute(pool)
    .await
    .expect("insert key");
    let channel_id: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'ops', 'fake', ARRAY['chat-1']) RETURNING id",
    )
    .bind(organization_id)
    .fetch_one(pool)
    .await
    .expect("insert channel");
    let ping = parse_ping(
        json!({"job": "backup", "event": "fail", "run_id": "r1", "exit_code": 2})
            .to_string()
            .as_bytes(),
    )
    .expect("ping");
    runs::record_ping(pool, organization_id, &ping, &Limits::default())
        .await
        .expect("record ping");
    sqlx::query(
        "INSERT INTO job_channels (organization_id, job_id, channel_id)
         SELECT organization_id, id, $2 FROM jobs WHERE organization_id = $1",
    )
    .bind(organization_id)
    .bind(channel_id)
    .execute(pool)
    .await
    .expect("insert job channel");
    sqlx::query(
        "INSERT INTO receiver_confirmations (organization_id, provider, receiver)
         VALUES ($1, 'email', 'ops@example.com')",
    )
    .bind(organization_id)
    .execute(pool)
    .await
    .expect("insert confirmation");
}

/// The rows of the organization in each of its tables.
async fn rows_of(pool: &PgPool, organization_id: i64) -> Vec<(&'static str, i64)> {
    let mut counts = Vec::new();
    for table in [
        "organizations",
        "memberships",
        "invitations",
        "api_keys",
        "jobs",
        "runs",
        "channels",
        "job_channels",
        "alerts",
        "deliveries",
        "receiver_confirmations",
    ] {
        let column = if table == "organizations" {
            "id"
        } else {
            "organization_id"
        };
        let count: i64 =
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE {column} = $1"))
                .bind(organization_id)
                .fetch_one(pool)
                .await
                .expect("count rows");
        counts.push((table, count));
    }
    counts
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deleting_an_organization_removes_each_of_its_rows(pool: PgPool) {
    let (owner_id, deleted, slug) = owner(&pool, "ana@example.com", "Acme").await;
    fill(&pool, deleted, owner_id, "bia@example.com").await;
    let (other_owner, kept, _) = owner(&pool, "caio@example.com", "Other").await;
    fill(&pool, kept, other_owner, "dora@example.com").await;
    let before = rows_of(&pool, deleted).await;
    assert!(
        before.iter().all(|(_, count)| *count > 0),
        "each table has a row: {before:?}"
    );
    let kept_before = rows_of(&pool, kept).await;

    let summary = orgs::find_by_slug(&pool, &slug)
        .await
        .expect("find")
        .expect("the organization");
    assert_eq!((summary.id, summary.jobs, summary.members), (deleted, 1, 2));

    let (logs, guard) = common::capture_logs(LogFormat::Json, "info");
    assert!(
        orgs::delete_organization(&pool, deleted)
            .await
            .expect("delete")
    );
    drop(guard);

    assert!(
        rows_of(&pool, deleted)
            .await
            .iter()
            .all(|(_, count)| *count == 0),
        "no row of the organization stays"
    );
    assert_eq!(rows_of(&pool, kept).await, kept_before);
    // The users stay: they can have other organizations.
    let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .expect("count users");
    assert_eq!(users, 4);
    assert!(
        !orgs::delete_organization(&pool, deleted)
            .await
            .expect("delete again")
    );

    let text = logs.text();
    assert!(
        text.contains("\"event\":\"organization_deleted\""),
        "{text}"
    );
    assert!(
        text.contains(&format!("\"organization_id\":{deleted}")),
        "{text}"
    );
    assert!(!text.contains(&slug), "{text}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deleting_a_user_keeps_each_organization_with_an_owner(pool: PgPool) {
    let (ana, acme, acme_slug) = owner(&pool, "ana@example.com", "Acme").await;
    let (bia, solo, solo_slug) = owner(&pool, "bia@example.com", "Solo").await;
    add_member(&pool, acme, bia, "admin").await;
    members::invite(&pool, acme, bia, "new@example.com", "member")
        .await
        .expect("invite");
    // An open invitation to the address of Bia, from another organization.
    let (dora, other, _) = owner(&pool, "dora@example.com", "Other").await;
    members::invite(&pool, other, dora, "bia@example.com", "member")
        .await
        .expect("invite bia");
    // An accepted invitation also holds the address.
    sqlx::query("UPDATE invitations SET accepted_at = now() WHERE email = 'bia@example.com'")
        .execute(&pool)
        .await
        .expect("accept");
    users::create_session(&pool, bia).await.expect("session");

    // Bia is the last owner of Solo, the only member there.
    match members::delete_user(&pool, bia).await {
        Err(DeleteUserError::LastOwner(slugs)) => {
            assert_eq!(slugs, std::slice::from_ref(&solo_slug));
        }
        other => panic!("expected LastOwner, got {other:?}"),
    }
    // Ana is the last owner of Acme, which has another member.
    match members::delete_user(&pool, ana).await {
        Err(DeleteUserError::LastOwner(slugs)) => assert_eq!(slugs, [acme_slug]),
        other => panic!("expected LastOwner, got {other:?}"),
    }

    // With Solo deleted, Bia can go: her sessions, her membership in Acme
    // and her open invitations go too.
    assert!(
        orgs::delete_organization(&pool, solo)
            .await
            .expect("delete solo")
    );
    let (logs, guard) = common::capture_logs(LogFormat::Json, "info");
    members::delete_user(&pool, bia).await.expect("delete bia");
    drop(guard);
    for (query, expected) in [
        ("SELECT count(*) FROM users WHERE id = $1", 0_i64),
        ("SELECT count(*) FROM sessions WHERE user_id = $1", 0),
        ("SELECT count(*) FROM memberships WHERE user_id = $1", 0),
        ("SELECT count(*) FROM invitations WHERE invited_by = $1", 0),
        (
            "SELECT count(*) FROM invitations WHERE email = 'bia@example.com' AND $1 > 0",
            0,
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(bia)
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(count, expected, "{query}");
    }
    let open_invitations: i64 =
        sqlx::query_scalar("SELECT count(*) FROM invitations WHERE organization_id = $1")
            .bind(acme)
            .fetch_one(&pool)
            .await
            .expect("count invitations");
    assert_eq!(open_invitations, 0);
    let text = logs.text();
    assert!(text.contains("\"event\":\"user_deleted\""), "{text}");
    assert!(text.contains(&format!("\"user_id\":{bia}")), "{text}");
    assert!(!text.contains("bia@example.com"), "{text}");

    // A second owner lets Ana go.
    let (caio, _, _) = owner(&pool, "caio@example.com", "Caio").await;
    add_member(&pool, acme, caio, "owner").await;
    members::delete_user(&pool, ana).await.expect("delete ana");
    assert!(matches!(
        members::delete_user(&pool, ana).await,
        Err(DeleteUserError::NoUser)
    ));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn find_user_gives_the_organizations_and_roles(pool: PgPool) {
    let (_, acme, _) = owner(&pool, "ana@example.com", "Acme").await;
    let (bia, _, _) = owner(&pool, "bia@example.com", "Bia").await;
    add_member(&pool, acme, bia, "member").await;
    let summary = members::find_user(&pool, " BIA@Example.com ")
        .await
        .expect("find")
        .expect("the user");
    assert_eq!(summary.id, bia);
    assert_eq!(summary.email, "bia@example.com");
    assert_eq!(
        summary.organizations,
        [
            ("acme".to_string(), "member".to_string()),
            ("bia".to_string(), "owner".to_string())
        ]
    );
    assert!(
        members::find_user(&pool, "nobody@example.com")
            .await
            .expect("find")
            .is_none()
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_password_reset_sets_the_password_and_closes_the_sessions(pool: PgPool) {
    let (ana, _, _) = owner(&pool, "ana@example.com", "Acme").await;
    users::create_session(&pool, ana).await.expect("session");
    users::create_session(&pool, ana).await.expect("session");

    let (logs, guard) = common::capture_logs(LogFormat::Json, "info");
    let user_id = users::reset_password(&pool, "Ana@Example.com", "a new long password")
        .await
        .expect("reset");
    drop(guard);
    assert_eq!(user_id, ana);
    let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM sessions WHERE user_id = $1")
        .bind(ana)
        .fetch_one(&pool)
        .await
        .expect("count sessions");
    assert_eq!(sessions, 0);
    assert!(
        users::authenticate(&pool, "ana@example.com", "a new long password")
            .await
            .expect("authenticate")
            .is_some()
    );
    assert!(
        users::authenticate(&pool, "ana@example.com", PASSWORD)
            .await
            .expect("authenticate")
            .is_none()
    );
    let text = logs.text();
    assert!(
        text.contains("\"event\":\"password_reset_by_operator\""),
        "{text}"
    );
    assert!(!text.contains("a new long password"), "{text}");
    assert!(!text.contains("ana@example.com"), "{text}");

    assert!(matches!(
        users::reset_password(&pool, "nobody@example.com", "a new long password").await,
        Err(ResetError::NoUser)
    ));
    assert!(matches!(
        users::reset_password(&pool, "ana@example.com", "short").await,
        Err(ResetError::Input(InputError::Password))
    ));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deleting_an_organization_during_pings_has_no_deadlock(pool: PgPool) {
    let (_, organization_id, _) = owner(&pool, "ana@example.com", "Acme").await;
    let ping = |body: serde_json::Value| parse_ping(body.to_string().as_bytes()).expect("ping");
    for job in 0..20 {
        runs::record_ping(
            &pool,
            organization_id,
            &ping(json!({"job": format!("job-{job}"), "expected_duration": "1h", "run_id": "r0"})),
            &Limits::default(),
        )
        .await
        .expect("first ping");
    }
    // Pings on each job (starts, successes and fails, which write alerts)
    // while the organization goes.
    let mut tasks = tokio::task::JoinSet::new();
    for worker in 0..4 {
        let pool = pool.clone();
        tasks.spawn(async move {
            let mut errors = Vec::new();
            for round in 0..30 {
                let job = format!("job-{}", (worker * 7 + round) % 20);
                let event = ["start", "success", "fail"][round % 3];
                let body = json!({
                    "job": job, "event": event, "run_id": format!("w{worker}-{round}"),
                    "expected_duration": "1h", "exit_code": 1,
                });
                let ping = parse_ping(body.to_string().as_bytes()).expect("ping");
                if let Err(error) =
                    runs::record_ping(&pool, organization_id, &ping, &Limits::default()).await
                {
                    errors.push(error.to_string());
                }
            }
            errors
        });
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(
        orgs::delete_organization(&pool, organization_id)
            .await
            .expect("the delete does not fail")
    );
    while let Some(errors) = tasks.join_next().await {
        for error in errors.expect("task") {
            // A ping after the delete fails (its organization is gone), but
            // never with a deadlock.
            assert!(!error.contains("deadlock"), "{error}");
        }
    }
    assert!(
        rows_of(&pool, organization_id)
            .await
            .iter()
            .all(|(_, count)| *count == 0)
    );
}
