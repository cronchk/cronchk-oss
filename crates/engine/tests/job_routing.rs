//! Tests for the routing on the job page: the channels of a job, for each
//! role in the roles table, and their effect on the alert deliveries.

mod common;

use axum::http::StatusCode;
use common::{TestUser, app, send, sign_up};
use cronchk::ping::parse_ping;
use serde_json::{Value, json};
use sqlx::PgPool;

/// An organization "acme" with an owner, an admin and a member, two
/// channels ("Ops", default, and "Night", not default) and a job "backup".
struct Team {
    app: axum::Router,
    organization: i64,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
    job: i64,
    ops: i64,
    night: i64,
}

async fn channel(
    pool: &PgPool,
    organization: i64,
    name: &str,
    receiver: &str,
    default: bool,
) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers, is_default)
         VALUES ($1, $2, 'telegram', ARRAY[$3], $4) RETURNING id",
    )
    .bind(organization)
    .bind(name)
    .bind(receiver)
    .bind(default)
    .fetch_one(pool)
    .await
    .expect("channel")
}

async fn ping(pool: &PgPool, organization: i64, body: Value) {
    let ping = parse_ping(body.to_string().as_bytes()).expect("valid ping");
    cronchk::runs::record_ping(
        pool,
        organization,
        &ping,
        &cronchk::limits::Limits::default(),
    )
    .await
    .expect("record ping");
}

async fn team(pool: &PgPool) -> Team {
    let app = app(pool, "");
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
    let organization = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(pool)
        .await
        .expect("organization");
    let ops = channel(pool, organization, "Ops", "111", true).await;
    let night = channel(pool, organization, "Night", "222", false).await;
    ping(
        pool,
        organization,
        json!({"job": "backup", "expected_duration": 60, "run_id": "r0"}),
    )
    .await;
    let job = sqlx::query_scalar("SELECT id FROM jobs WHERE name = 'backup'")
        .fetch_one(pool)
        .await
        .expect("job");
    Team {
        app,
        organization,
        owner,
        admin,
        member,
        job,
        ops,
        night,
    }
}

async fn job_channels(pool: &PgPool, job: i64) -> Vec<i64> {
    sqlx::query_scalar("SELECT channel_id FROM job_channels WHERE job_id = $1 ORDER BY channel_id")
        .bind(job)
        .fetch_all(pool)
        .await
        .expect("job channels")
}

/// Send a fail ping for a new run, and give the receivers of the new
/// deliveries.
async fn alert_receivers(pool: &PgPool, organization: i64, run_id: &str) -> Vec<String> {
    let before: i64 = sqlx::query_scalar("SELECT COALESCE(max(id), 0) FROM deliveries")
        .fetch_one(pool)
        .await
        .expect("max");
    ping(
        pool,
        organization,
        json!({"job": "backup", "event": "fail", "run_id": run_id}),
    )
    .await;
    sqlx::query_scalar("SELECT receiver FROM deliveries WHERE id > $1 ORDER BY receiver")
        .bind(before)
        .fetch_all(pool)
        .await
        .expect("receivers")
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_channels_of_a_job(pool: PgPool) {
    let team = team(&pool).await;
    let path = format!("/o/acme/jobs/{}", team.job);
    for user in [&team.owner, &team.admin, &team.member] {
        let body = user.get(&team.app, &path).await.body;
        assert!(body.contains("<h2>Channels</h2>"), "{}", user.email);
        assert!(body.contains(&format!("value=\"{}\"> Ops", team.ops)));
        assert!(body.contains(&format!("value=\"{}\"> Night", team.night)));
        assert!(body.contains("go to the default channels: Ops."));
        let manager = user.email != "member@example.com";
        assert_eq!(
            body.contains("Save the channels"),
            manager,
            "{}",
            user.email
        );
        assert_eq!(
            body.contains("<fieldset class=\"channel-choices\" disabled>"),
            !manager,
            "{}",
            user.email
        );
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_select_the_channels_of_a_job(pool: PgPool) {
    let team = team(&pool).await;
    let path = format!("/o/acme/jobs/{}/channels", team.job);
    let night = team.night.to_string();
    let ops = team.ops.to_string();
    // No channel of its own: the alerts go to the default channel.
    assert_eq!(
        alert_receivers(&pool, team.organization, "r1").await,
        ["111"]
    );

    let answer = team
        .member
        .post(&team.app, &path, &[("channel", night.as_str())])
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(job_channels(&pool, team.job).await.is_empty());

    let answer = team
        .admin
        .post(&team.app, &path, &[("channel", night.as_str())])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(job_channels(&pool, team.job).await, [team.night]);
    assert_eq!(
        alert_receivers(&pool, team.organization, "r2").await,
        ["222"]
    );
    let page = team
        .member
        .get(&team.app, &format!("/o/acme/jobs/{}", team.job))
        .await
        .body;
    assert!(page.contains(&format!("value=\"{night}\" checked> Night")));

    // Two channels, one of them twice.
    let answer = team
        .owner
        .post(
            &team.app,
            &path,
            &[
                ("channel", ops.as_str()),
                ("channel", night.as_str()),
                ("channel", ops.as_str()),
            ],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let mut both = vec![team.ops, team.night];
    both.sort_unstable();
    assert_eq!(job_channels(&pool, team.job).await, both);
    assert_eq!(
        alert_receivers(&pool, team.organization, "r3").await,
        ["111", "222"]
    );

    // No channel: back to the default channels.
    let answer = team.owner.post(&team.app, &path, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert!(job_channels(&pool, team.job).await.is_empty());
    assert_eq!(
        alert_receivers(&pool, team.organization, "r4").await,
        ["111"]
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_channel_selection_changes_nothing(pool: PgPool) {
    let team = team(&pool).await;
    let path = format!("/o/acme/jobs/{}/channels", team.job);
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    let other_org: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'other'")
        .fetch_one(&pool)
        .await
        .expect("other");
    let foreign = channel(&pool, other_org, "Foreign", "333", true)
        .await
        .to_string();
    let night = team.night.to_string();
    // A channel of another organization or an unknown id: the job page
    // again, with a notice.
    for value in [foreign.as_str(), "999999"] {
        let answer = team
            .owner
            .post(
                &team.app,
                &path,
                &[("channel", night.as_str()), ("channel", value)],
            )
            .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{value}");
        let location = answer.headers["location"].to_str().expect("location");
        assert_eq!(
            location,
            format!("/o/acme/jobs/{}?notice=channels-invalid", team.job)
        );
        let page = team.owner.get(&team.app, location).await.body;
        assert!(page.contains("The channels did not change"));
    }
    // A value that is not a number.
    let answer = team.owner.post(&team.app, &path, &[("channel", "x")]).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    // An unknown notice shows nothing.
    let page = team
        .owner
        .get(
            &team.app,
            &format!("/o/acme/jobs/{}?notice=other", team.job),
        )
        .await
        .body;
    assert!(!page.contains("message error"));
    assert!(job_channels(&pool, team.job).await.is_empty());
    // A job of another organization, through its own organization path.
    let answer = other
        .post(
            &team.app,
            &format!("/o/other/jobs/{}/channels", team.job),
            &[("channel", foreign.as_str())],
        )
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    // A body that is not a form.
    let answer = send(
        &team.app,
        "POST",
        &path,
        &[
            ("cookie", team.owner.cookie.as_str()),
            ("content-type", "application/json"),
        ],
        None,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(job_channels(&pool, team.job).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_role_that_changed_during_the_request_counts(pool: PgPool) {
    let team = team(&pool).await;
    let admin: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = 'admin@example.com'")
        .fetch_one(&pool)
        .await
        .expect("admin");
    sqlx::query("UPDATE memberships SET role = 'member' WHERE user_id = $1")
        .bind(admin)
        .execute(&pool)
        .await
        .expect("demote");
    let result =
        cronchk::jobs::set_channels(&pool, team.organization, admin, team.job, &[team.night]).await;
    assert!(
        matches!(result, Err(cronchk::jobs::JobError::Forbidden)),
        "{result:?}"
    );
    assert!(job_channels(&pool, team.job).await.is_empty());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_organization_with_no_channels_links_to_the_channels_page(pool: PgPool) {
    let app = app(&pool, "");
    let owner = sign_up(&app, "owner@example.com", "Acme").await;
    let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(&pool)
        .await
        .expect("organization");
    ping(
        &pool,
        organization,
        json!({"job": "backup", "expected_duration": 60}),
    )
    .await;
    let job: i64 = sqlx::query_scalar("SELECT id FROM jobs")
        .fetch_one(&pool)
        .await
        .expect("job");
    let body = owner.get(&app, &format!("/o/acme/jobs/{job}")).await.body;
    assert!(body.contains("This organization has no channels yet."));
    assert!(body.contains("<a href=\"/o/acme/channels\">Create a channel</a>"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_with_only_disabled_channels_gets_a_warning(pool: PgPool) {
    let team = team(&pool).await;
    sqlx::query("UPDATE channels SET enabled = false WHERE id = $1")
        .bind(team.night)
        .execute(&pool)
        .await
        .expect("disable");
    let night = team.night.to_string();
    let path = format!("/o/acme/jobs/{}", team.job);
    let page = team.owner.get(&team.app, &path).await.body;
    assert!(!page.contains("Each channel of this job is off"));
    team.owner
        .post(
            &team.app,
            &format!("{path}/channels"),
            &[("channel", night.as_str())],
        )
        .await;
    let page = team.owner.get(&team.app, &path).await.body;
    assert!(page.contains("Each channel of this job is off"));
}
