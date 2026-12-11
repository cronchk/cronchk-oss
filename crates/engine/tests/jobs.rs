//! Tests for the job page and the alert log: each page and each form, for
//! each role in the roles table.

mod common;

use axum::http::StatusCode;
use common::{TestUser, app, sign_up};
use cronchk::ping::parse_ping;
use serde_json::{Value, json};
use sqlx::PgPool;

/// An organization "acme" with an owner, an admin and a member.
struct Team {
    app: axum::Router,
    organization: i64,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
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
    Team {
        app,
        organization,
        owner,
        admin,
        member,
    }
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

fn start(run_id: &str) -> Value {
    json!({"job": "backup", "expected_duration": 600, "run_id": run_id, "host": "db-1"})
}

async fn job_id(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM jobs WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("job")
}

async fn run_number(pool: &PgPool, run_id: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM runs WHERE run_id = $1")
        .bind(run_id)
        .fetch_one(pool)
        .await
        .expect("run")
}

async fn job_flags(pool: &PgPool, job: i64) -> (bool, i32, bool) {
    sqlx::query_as("SELECT paused, alarm_limit, recovery_notice FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .expect("job flags")
}

/// A job "backup" with a failed run "r1" and an open run "r2".
async fn backup_job(pool: &PgPool, organization: i64) -> i64 {
    ping(pool, organization, start("r1")).await;
    ping(
        pool,
        organization,
        json!({"job": "backup", "event": "fail", "run_id": "r1", "exit_code": 3,
               "message": "disk full\nline 2"}),
    )
    .await;
    ping(pool, organization, start("r2")).await;
    job_id(pool, "backup").await
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_job_page(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let path = format!("/o/acme/jobs/{job}");
    for user in [&team.owner, &team.admin, &team.member] {
        let answer = user.get(&team.app, &path).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", user.email);
        let body = &answer.body;
        assert!(
            body.contains("<h1>backup <span class=\"status status-failed\">Failed</span></h1>")
        );
        assert!(body.contains("Expected duration: 10 min"));
        // The open run, with its deadline, and the run history.
        assert!(body.contains("<code>r2</code>"));
        assert!(body.contains("due in 9 min"));
        assert!(body.contains("<pre class=\"message-text\">disk full\nline 2</pre>"));
        assert!(body.contains("<td>db-1</td>"));
        assert!(body.contains("<td>3</td>"));
        // Only an admin or an owner sees the forms.
        let manager = user.email != "member@example.com";
        for action in ["/pause\"", "/settings\"", "/delete\"", "/remove\""] {
            assert_eq!(body.contains(action), manager, "{} {action}", user.email);
        }
    }
    // The dashboard links the job to this page.
    let dashboard = team.member.get(&team.app, "/o/acme").await.body;
    assert!(dashboard.contains(&format!("<a href=\"{path}\">backup</a>")));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_of_another_organization_or_a_bad_path_is_not_found(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    // A non-member, a job of another organization, an unknown job, a bad id.
    let answer = other.get(&team.app, &format!("/o/acme/jobs/{job}")).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = other.get(&team.app, &format!("/o/other/jobs/{job}")).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = team.owner.get(&team.app, "/o/acme/jobs/999999").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = team.owner.get(&team.app, "/o/acme/jobs/abc").await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    let answer = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}?before=x"))
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    // A change through another organization does nothing.
    let answer = other
        .post(&team.app, &format!("/o/other/jobs/{job}/pause"), &[])
        .await;
    // The owner of "other" can change jobs, but not a job of acme.
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = team
        .owner
        .post(&team.app, "/o/acme/jobs/999999/pause", &[])
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(!job_flags(&pool, job).await.0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_pause_and_resume_a_job(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let pause = format!("/o/acme/jobs/{job}/pause");
    let resume = format!("/o/acme/jobs/{job}/resume");
    let answer = team.member.post(&team.app, &pause, &[]).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert!(!job_flags(&pool, job).await.0);
    let answer = team.admin.post(&team.app, &pause, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers["location"], format!("/o/acme/jobs/{job}"));
    assert!(job_flags(&pool, job).await.0);
    let page = team
        .member
        .get(&team.app, &format!("/o/acme/jobs/{job}"))
        .await
        .body;
    assert!(page.contains("status status-paused\">Paused"));
    let answer = team.member.post(&team.app, &resume, &[]).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let answer = team.owner.post(&team.app, &resume, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert!(!job_flags(&pool, job).await.0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_change_the_settings(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let path = format!("/o/acme/jobs/{job}/settings");
    let answer = team
        .member
        .post(&team.app, &path, &[("alarm_limit", "5")])
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(job_flags(&pool, job).await, (false, 3, true));
    // No checkbox: the Recovered alert turns off.
    let answer = team
        .admin
        .post(&team.app, &path, &[("alarm_limit", "5")])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(job_flags(&pool, job).await, (false, 5, false));
    let answer = team
        .owner
        .post(
            &team.app,
            &path,
            &[("alarm_limit", "1"), ("recovery_notice", "on")],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(job_flags(&pool, job).await, (false, 1, true));
    let page = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}"))
        .await
        .body;
    assert!(page.contains("<option value=\"1\" selected>1</option>"));
    // Values that the form does not offer.
    for value in ["0", "11", "abc", ""] {
        let answer = team
            .owner
            .post(&team.app, &path, &[("alarm_limit", value)])
            .await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{value:?}");
    }
    assert_eq!(job_flags(&pool, job).await, (false, 1, true));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_delete_a_job_and_the_alert_log_stays(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let path = format!("/o/acme/jobs/{job}/delete");
    let answer = team.member.post(&team.app, &path, &[]).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let answer = team.admin.post(&team.app, &path, &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.headers["location"], "/o/acme");
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(jobs, 0);
    let answer = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}"))
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    // The Failed alert of r1 stays in the log, with the job name.
    let log = team.member.get(&team.app, "/o/acme/alerts").await.body;
    assert!(
        log.contains("backup <span class=\"hint\">(deleted)</span>"),
        "{log}"
    );
    assert!(!log.contains(&format!("/jobs/{job}")));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn admins_and_owners_remove_an_open_run(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let r1 = run_number(&pool, "r1").await;
    let r2 = run_number(&pool, "r2").await;
    let remove = |run: i64| format!("/o/acme/jobs/{job}/runs/{run}/remove");
    let answer = team.member.post(&team.app, &remove(r2), &[]).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let answer = team.admin.post(&team.app, &remove(r2), &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let state: String = sqlx::query_scalar("SELECT state FROM runs WHERE id = $1")
        .bind(r2)
        .fetch_one(&pool)
        .await
        .expect("state");
    assert_eq!(state, "removed");
    // A closed run: the page shows again, and nothing changes.
    let answer = team.owner.post(&team.app, &remove(r1), &[]).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let state: String = sqlx::query_scalar("SELECT state FROM runs WHERE id = $1")
        .bind(r1)
        .fetch_one(&pool)
        .await
        .expect("state");
    assert_eq!(state, "failed");
    // A run of another job through this job's path: not found.
    ping(
        &pool,
        team.organization,
        json!({"job": "sync", "expected_duration": 60, "run_id": "s1"}),
    )
    .await;
    let s1 = run_number(&pool, "s1").await;
    let answer = team.owner.post(&team.app, &remove(s1), &[]).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let open: bool = sqlx::query_scalar("SELECT ended_at IS NULL FROM runs WHERE id = $1")
        .bind(s1)
        .fetch_one(&pool)
        .await
        .expect("open");
    assert!(open);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_run_history_has_pages(pool: PgPool) {
    let team = team(&pool).await;
    for number in 1..=120 {
        let run_id = format!("run-{number:03}");
        ping(&pool, team.organization, start(&run_id)).await;
        ping(
            &pool,
            team.organization,
            json!({"job": "backup", "event": "success", "run_id": run_id}),
        )
        .await;
    }
    let job = job_id(&pool, "backup").await;
    let first = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}"))
        .await
        .body;
    assert_eq!(first.matches("<code>run-").count(), 50);
    assert!(first.contains("<code>run-120</code>"));
    assert!(first.contains("<code>run-071</code>"));
    assert!(!first.contains("<code>run-070</code>"));
    assert!(!first.contains("Newest runs"));
    let older = run_number(&pool, "run-071").await;
    let link = format!("/o/acme/jobs/{job}?before={older}");
    assert!(first.contains(&format!("href=\"{link}\"")));
    let second = team.owner.get(&team.app, &link).await.body;
    assert_eq!(second.matches("<code>run-").count(), 50);
    assert!(second.contains("<code>run-070</code>"));
    assert!(second.contains("Newest runs"));
    let last = run_number(&pool, "run-021").await;
    let third = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}?before={last}"))
        .await
        .body;
    assert_eq!(third.matches("<code>run-").count(), 20);
    assert!(third.contains("<code>run-001</code>"));
    assert!(!third.contains("Older runs"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_alert_log(pool: PgPool) {
    let team = team(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Ops', 'telegram', ARRAY['123456'])",
    )
    .bind(team.organization)
    .execute(&pool)
    .await
    .expect("channel");
    let job = backup_job(&pool, team.organization).await;
    sqlx::query("UPDATE deliveries SET attempts = 2, last_error = 'HTTP 502: bad gateway'")
        .execute(&pool)
        .await
        .expect("delivery");
    for user in [&team.owner, &team.admin, &team.member] {
        let answer = user.get(&team.app, "/o/acme/alerts").await;
        assert_eq!(answer.status, StatusCode::OK, "{}", user.email);
        let body = &answer.body;
        assert!(body.contains("status status-failed\">Failed</span>"));
        assert!(body.contains(&format!("<a href=\"/o/acme/jobs/{job}\">backup</a>")));
        assert!(body.contains("<code>r1</code>"));
        assert!(body.contains("status-delivery-pending\">Pending</span>"));
        assert!(body.contains("Ops (telegram): <code>123456</code>"));
        assert!(body.contains("2 attempts"));
        assert!(body.contains("HTTP 502: bad gateway"));
    }
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    let answer = other.get(&team.app, "/o/acme/alerts").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let empty = other.get(&team.app, "/o/other/alerts").await.body;
    assert!(empty.contains("No alerts yet."));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_role_that_changed_during_the_request_counts(pool: PgPool) {
    let team = team(&pool).await;
    let job = backup_job(&pool, team.organization).await;
    let admin: i64 = sqlx::query_scalar("SELECT id FROM users WHERE email = 'admin@example.com'")
        .fetch_one(&pool)
        .await
        .expect("admin");
    // The handler saw "admin"; then the owner demoted the admin.
    sqlx::query("UPDATE memberships SET role = 'member' WHERE user_id = $1")
        .bind(admin)
        .execute(&pool)
        .await
        .expect("demote");
    let result = cronchk::jobs::set_paused(&pool, team.organization, admin, job, true).await;
    assert!(
        matches!(result, Err(cronchk::jobs::JobError::Forbidden)),
        "{result:?}"
    );
    let result = cronchk::jobs::delete(&pool, team.organization, admin, job).await;
    assert!(matches!(result, Err(cronchk::jobs::JobError::Forbidden)));
    assert!(!job_flags(&pool, job).await.0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn deleting_a_job_stops_its_pending_deliveries(pool: PgPool) {
    let team = team(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Ops', 'telegram', ARRAY['123456'])",
    )
    .bind(team.organization)
    .execute(&pool)
    .await
    .expect("channel");
    let job = backup_job(&pool, team.organization).await;
    // The pending delivery of another job stays pending.
    ping(
        &pool,
        team.organization,
        json!({"job": "sync", "event": "fail", "run_id": "s1"}),
    )
    .await;
    let answer = team
        .owner
        .post(&team.app, &format!("/o/acme/jobs/{job}/delete"), &[])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT d.status, d.last_error FROM deliveries d JOIN alerts a ON a.id = d.alert_id
         ORDER BY d.id",
    )
    .fetch_all(&pool)
    .await
    .expect("deliveries");
    assert_eq!(
        rows,
        vec![
            ("failed".to_string(), "the job was deleted".to_string()),
            ("pending".to_string(), String::new()),
        ]
    );
    let log = team.owner.get(&team.app, "/o/acme/alerts").await.body;
    assert!(log.contains("the job was deleted"));
    assert!(log.contains("The last 2 alerts (at most 100)."), "{log}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_with_no_start_has_no_expected_duration(pool: PgPool) {
    let team = team(&pool).await;
    ping(
        &pool,
        team.organization,
        json!({"job": "report", "event": "success", "run_id": "x"}),
    )
    .await;
    let job = job_id(&pool, "report").await;
    let page = team
        .owner
        .get(&team.app, &format!("/o/acme/jobs/{job}"))
        .await
        .body;
    assert!(page.contains("Expected duration: —"), "{page}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_delivery_in_progress_keeps_its_result_when_its_job_is_deleted(pool: PgPool) {
    let team = team(&pool).await;
    sqlx::query(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'Ops', 'telegram', ARRAY['123456'])",
    )
    .bind(team.organization)
    .execute(&pool)
    .await
    .expect("channel");
    let job = backup_job(&pool, team.organization).await;
    // The dispatcher has claimed the delivery and sends it now.
    sqlx::query("UPDATE deliveries SET attempts = 1, lease_until = now() + interval '3 minutes'")
        .execute(&pool)
        .await
        .expect("lease");
    let answer = team
        .owner
        .post(&team.app, &format!("/o/acme/jobs/{job}/delete"), &[])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let status: String = sqlx::query_scalar("SELECT status FROM deliveries")
        .fetch_one(&pool)
        .await
        .expect("delivery");
    assert_eq!(status, "pending");
}
