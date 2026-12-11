//! Tests for the dashboard (`/o/{slug}`): each role, each job status, the
//! open runs, the strip of recent runs and the refresh.

mod common;

use axum::http::StatusCode;
use common::{TestUser, app, send, sign_up, sign_up_in};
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

fn start(job: &str, run_id: &str) -> Value {
    json!({"job": job, "expected_duration": 600, "run_id": run_id})
}

async fn job_id(pool: &PgPool, name: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM jobs WHERE name = $1")
        .bind(name)
        .fetch_one(pool)
        .await
        .expect("job")
}

/// One job in each status. The names sort in another order than the
/// statuses, so that the tests see the status order of the rows.
async fn jobs_in_each_status(pool: &PgPool, organization: i64) {
    sqlx::query("INSERT INTO jobs (organization_id, name) VALUES ($1, 'a-new')")
        .bind(organization)
        .execute(pool)
        .await
        .expect("new job");
    ping(pool, organization, start("b-running", "r1")).await;
    ping(pool, organization, start("c-ok", "r1")).await;
    ping(
        pool,
        organization,
        json!({"job": "c-ok", "event": "success", "run_id": "r1"}),
    )
    .await;
    ping(pool, organization, start("d-late", "r1")).await;
    sqlx::query(
        "UPDATE runs SET deadline = now() - interval '1 second'
         WHERE job_id = (SELECT id FROM jobs WHERE name = 'd-late')",
    )
    .execute(pool)
    .await
    .expect("move the deadline");
    cronchk::checker::run_cycle(pool, 100, &cronchk::limits::Limits::default())
        .await
        .expect("checker cycle");
    ping(pool, organization, start("e-failed", "r1")).await;
    ping(
        pool,
        organization,
        json!({"job": "e-failed", "event": "fail", "run_id": "r1", "exit_code": 2}),
    )
    .await;
    ping(pool, organization, start("f-paused", "r1")).await;
    let paused = job_id(pool, "f-paused").await;
    cronchk::runs::set_paused(pool, organization, paused, true)
        .await
        .expect("pause");
}

/// The part of the body for the row of a job.
fn row<'a>(body: &'a str, job: &str) -> &'a str {
    let start = body
        .find(&format!(">{job}</a></th>"))
        .unwrap_or_else(|| panic!("no row for {job}"));
    let end = body[start..].find("</tr>").expect("end of the row") + start;
    &body[start..end]
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_jobs_in_each_status(pool: PgPool) {
    let team = team(&pool).await;
    jobs_in_each_status(&pool, team.organization).await;
    for user in [&team.owner, &team.admin, &team.member] {
        let answer = user.get(&team.app, "/o/acme").await;
        assert_eq!(answer.status, StatusCode::OK, "{}", user.email);
        let body = &answer.body;
        for status in ["late", "failed", "running", "new", "ok", "paused"] {
            assert!(
                body.contains(&format!(
                    "count-{status}\"><span class=\"count-number\">1</span>"
                )),
                "{} sees no count for {status}",
                user.email
            );
        }
        assert!(body.contains("6 jobs"), "{}", user.email);
        // The problems first, then the others.
        let order = [
            "d-late",
            "e-failed",
            "b-running",
            "a-new",
            "c-ok",
            "f-paused",
        ];
        let places: Vec<usize> = order
            .iter()
            .map(|job| body.find(&format!(">{job}</a></th>")).expect("a row"))
            .collect();
        assert!(places.is_sorted(), "{order:?} at {places:?}");
        for (job, label) in [
            ("a-new", "New"),
            ("b-running", "Running"),
            ("c-ok", "OK"),
            ("d-late", "Late"),
            ("e-failed", "Failed"),
            ("f-paused", "Paused"),
        ] {
            let status = label.to_lowercase();
            assert!(
                row(body, job).contains(&format!(
                    "<span class=\"status status-{status}\">{label}</span>"
                )),
                "{job}"
            );
        }
        // A job with no run has no start, no open run, no duration and no
        // strip of recent runs.
        assert!(!row(body, "a-new").contains("ago"));
        assert!(!row(body, "a-new").contains("run-strip"));
        // Each name links to the job page.
        assert!(body.contains("/o/acme/jobs/"));
        // The open run of a running job, and the late run after its deadline.
        assert!(
            row(body, "b-running").contains("<code>r1</code> due in 9 min"),
            "{}",
            row(body, "b-running")
        );
        assert!(row(body, "d-late").contains("class=\"overdue\""));
        assert!(row(body, "d-late").contains("late by "));
        // The closed run of an OK job.
        assert!(row(body, "c-ok").contains("run-cell run-ok"));
        assert!(!row(body, "c-ok").contains("<code>"));
        // Only an admin or an owner sees the link to the API keys.
        let keys_link = body.contains("/o/acme/keys");
        assert_eq!(
            keys_link,
            user.email != "member@example.com",
            "{}",
            user.email
        );
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn others_cannot_see_the_dashboard(pool: PgPool) {
    let team = team(&pool).await;
    jobs_in_each_status(&pool, team.organization).await;
    let other = sign_up(&team.app, "other@example.com", "Other").await;
    let answer = other.get(&team.app, "/o/acme").await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(!answer.body.contains("d-late"));
    let anonymous = send(&team.app, "GET", "/o/acme", &[], None, None).await;
    assert_eq!(anonymous.status, StatusCode::SEE_OTHER);
    assert!(
        anonymous.headers["location"]
            .to_str()
            .expect("location")
            .starts_with("/login")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_open_runs_of_a_job_show_together(pool: PgPool) {
    let team = team(&pool).await;
    for number in 1..=7 {
        ping(
            &pool,
            team.organization,
            start("sync", &format!("run-{number}")),
        )
        .await;
    }
    // The first run is after its deadline, but the checker did not run yet.
    sqlx::query("UPDATE runs SET deadline = now() - interval '90 seconds' WHERE run_id = 'run-1'")
        .execute(&pool)
        .await
        .expect("move the deadline");
    let body = team.owner.get(&team.app, "/o/acme").await.body;
    let sync = row(&body, "sync");
    let places: Vec<usize> = (1..=5)
        .map(|number| {
            sync.find(&format!("<code>run-{number}</code>"))
                .unwrap_or_else(|| panic!("run-{number} is not shown"))
        })
        .collect();
    assert!(places.is_sorted(), "the oldest open run comes first");
    assert!(!sync.contains("run-6"));
    assert!(sync.contains("2 more open runs"), "{sync}");
    assert!(
        sync.contains("<code>run-1</code> late by 1 min 3"),
        "{sync}"
    );
    assert!(sync.contains("title=\"Deadline: "));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_row_shows_the_recent_runs_the_last_start_and_the_duration(pool: PgPool) {
    let team = team(&pool).await;
    for number in 1..=25 {
        let run_id = format!("run-{number}");
        ping(&pool, team.organization, start("backup", &run_id)).await;
        let event = if number % 5 == 0 { "fail" } else { "success" };
        ping(
            &pool,
            team.organization,
            json!({"job": "backup", "event": event, "run_id": run_id}),
        )
        .await;
    }
    // The last run started 5 minutes ago and took 90 seconds.
    sqlx::query(
        "UPDATE runs SET started_at = now() - interval '5 minutes',
                         ended_at = now() - interval '5 minutes' + interval '90 seconds'
         WHERE run_id = 'run-25'",
    )
    .execute(&pool)
    .await
    .expect("set the times");
    let body = team.owner.get(&team.app, "/o/acme").await.body;
    let backup = row(&body, "backup");
    assert_eq!(
        backup.matches("run-cell run-").count(),
        20,
        "the last 20 runs"
    );
    assert_eq!(backup.matches("run-cell run-failed").count(), 4);
    assert!(backup.contains("aria-label=\"The last 20 runs, oldest first\""));
    // The newest run (a fail) is the last cell.
    let last_cell = backup.rfind("run-cell run-").expect("a cell");
    assert!(backup[last_cell..].starts_with("run-cell run-failed"));
    assert!(
        backup.contains(">5 min ago<") || backup.contains(">5 min 1 s ago<"),
        "{backup}"
    );
    assert!(backup.contains("<td>1 min 30 s</td>"), "{backup}");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_dashboard_escapes_job_names(pool: PgPool) {
    let team = team(&pool).await;
    ping(&pool, team.organization, start("a<b>&\"c", "r1")).await;
    let body = team.owner.get(&team.app, "/o/acme").await.body;
    assert!(body.contains(">a&#60;b&#62;&#38;&#34;c</a></th>"), "{body}");
    assert!(!body.contains("a<b>"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_dashboard_refreshes_and_shows_an_empty_state(pool: PgPool) {
    let team = team(&pool).await;
    let body = team.owner.get(&team.app, "/o/acme").await.body;
    assert!(body.contains("<section class=\"panel\" id=\"dashboard\" data-refresh=\"10\""));
    assert!(body.contains("The dashboard refreshes every 10 seconds."));
    assert!(body.contains("class=\"message error stale-notice\" hidden>"));
    assert!(body.contains("<noscript><meta http-equiv=\"refresh\" content=\"10\"></noscript>"));
    assert!(body.contains("No jobs yet."));
    assert!(body.contains("0 jobs"));
    assert!(!body.contains("<table class=\"jobs\">"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_table_shows_at_most_500_jobs(pool: PgPool) {
    let team = team(&pool).await;
    sqlx::query(
        "INSERT INTO jobs (organization_id, name)
         SELECT $1, 'job-' || lpad(n::text, 3, '0') FROM generate_series(1, 501) n",
    )
    .bind(team.organization)
    .execute(&pool)
    .await
    .expect("jobs");
    let body = team.owner.get(&team.app, "/o/acme").await.body;
    assert_eq!(body.matches("<tr class=\"job-row").count(), 500);
    assert!(body.contains("The table shows the first 500 jobs of 501."));
    assert!(body.contains("count-new\"><span class=\"count-number\">501</span>"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_dashboard_has_no_raw_keys_in_each_language(pool: PgPool) {
    let app = app(&pool, "");
    for language in cronchk::i18n::LANGUAGES {
        // The sign-up stores the email in lowercase.
        let email = format!("user-{}@example.com", language.to_lowercase());
        let user = sign_up_in(&app, &email, &format!("Org {language}"), language).await;
        let slug: String = sqlx::query_scalar(
            "SELECT o.slug FROM organizations o JOIN memberships m ON m.organization_id = o.id
             JOIN users u ON u.id = m.user_id WHERE u.email = $1",
        )
        .bind(&email)
        .fetch_one(&pool)
        .await
        .expect("slug");
        let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = $1")
            .bind(&slug)
            .fetch_one(&pool)
            .await
            .expect("organization");
        for number in 1..=7 {
            ping(&pool, organization, start("sync", &format!("run-{number}"))).await;
        }
        ping(
            &pool,
            organization,
            json!({"job": "sync", "event": "fail", "run_id": "run-7"}),
        )
        .await;
        let body = user.get(&app, &format!("/o/{slug}")).await.body;
        assert!(body.contains(&format!("<html lang=\"{language}\">")));
        for raw in ["dashboard-", "job-status-", "role-"] {
            assert!(!body.contains(raw), "{language}: a raw key {raw}");
        }
        // A new organization of this user, with no jobs: "0 jobs" (pt-BR
        // puts 0 in the "one" plural form).
        let empty = user
            .post(
                &app,
                "/organizations/new",
                &[("name", "Empty"), ("language", language)],
            )
            .await;
        assert_eq!(empty.status, axum::http::StatusCode::SEE_OTHER);
        let location = empty.headers["location"]
            .to_str()
            .expect("location")
            .to_string();
        let body = user.get(&app, &location).await.body;
        assert!(body.contains("0 jobs"), "{language}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_empty_dashboard_shows_the_ping_url(pool: PgPool) {
    let app = app(&pool, "api_url = \"https://api.example.net\"\n");
    let user = sign_up(&app, "ana@example.com", "Acme").await;
    let page = user.get(&app, "/o/acme").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains("https://api.example.net/api/v1/ping"),
        "{}",
        page.body
    );
}
