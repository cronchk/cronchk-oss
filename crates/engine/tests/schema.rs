//! Tests for the database schema and the migrations.
//!
//! Each test gets a new database from `#[sqlx::test]`. The tests need the
//! development Postgres from `make db-up` and the `DATABASE_URL` that the
//! Makefile exports.

use sqlx::PgPool;

/// The tables of all migrations, in name order.
const TABLES: &[&str] = &[
    "alerts",
    "api_keys",
    "channels",
    "deliveries",
    "invitations",
    "job_channels",
    "jobs",
    "memberships",
    "organizations",
    "receiver_confirmations",
    "runs",
    "sessions",
    "users",
];

#[sqlx::test(migrations = false)]
async fn migrations_apply_to_an_empty_database(pool: PgPool) {
    let options = pool.connect_options();
    cronchk::db::migrate(&options)
        .await
        .expect("apply migrations");
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = 'public' AND table_name <> '_sqlx_migrations'
         ORDER BY table_name",
    )
    .fetch_all(&pool)
    .await
    .expect("list tables");
    assert_eq!(tables, TABLES);
}

#[sqlx::test(migrations = false)]
async fn two_instances_can_migrate_at_the_same_time(pool: PgPool) {
    let options = pool.connect_options();
    let (first, second) = tokio::join!(
        cronchk::db::migrate(&options),
        cronchk::db::migrate(&options)
    );
    first.expect("first migration");
    second.expect("second migration");
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("count migrations");
    let known = i64::try_from(cronchk::db::MIGRATOR.iter().count()).expect("small number");
    assert_eq!(applied, known);
}

#[sqlx::test(migrations = false)]
async fn migrations_can_run_again(pool: PgPool) {
    let options = pool.connect_options();
    cronchk::db::migrate(&options).await.expect("first run");
    cronchk::db::migrate(&options).await.expect("second run");
}

/// Make an organization and a job. Return the job id.
async fn make_job(pool: &PgPool) -> i64 {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(pool)
    .await
    .expect("insert organization");
    sqlx::query_scalar(
        "INSERT INTO jobs (organization_id, name) VALUES ($1, 'nightly-backup') RETURNING id",
    )
    .bind(organization)
    .fetch_one(pool)
    .await
    .expect("insert job")
}

/// Insert a run with `state`, `ended_at` and `end_reason` as SQL text.
async fn insert_run(
    pool: &PgPool,
    job: i64,
    run_id: &str,
    state: &str,
    ended_at: &str,
    end_reason: &str,
) -> Result<(), sqlx::Error> {
    let sql = format!(
        "INSERT INTO runs (organization_id, job_id, run_id, state, expected_duration_seconds, deadline, ended_at, end_reason)
         SELECT organization_id, id, $2, $3, 60, now() + interval '1 minute', {ended_at}, {end_reason}
         FROM jobs WHERE id = $1"
    );
    sqlx::query(&sql)
        .bind(job)
        .bind(run_id)
        .bind(state)
        .execute(pool)
        .await
        .map(|_| ())
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn runs_accept_the_valid_states(pool: PgPool) {
    let job = make_job(&pool).await;
    insert_run(&pool, job, "a", "running", "NULL", "NULL")
        .await
        .expect("open Running run");
    insert_run(&pool, job, "b", "late", "NULL", "NULL")
        .await
        .expect("open Late run");
    insert_run(&pool, job, "c", "late", "now()", "'success'")
        .await
        .expect("closed Late run");
    insert_run(&pool, job, "d", "ok", "now()", "'later_success'")
        .await
        .expect("OK run");
    insert_run(&pool, job, "e", "failed", "now()", "'fail'")
        .await
        .expect("Failed run");
    insert_run(&pool, job, "f", "removed", "now()", "'removed'")
        .await
        .expect("Removed run");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn runs_refuse_states_that_do_not_agree_with_the_end_time(pool: PgPool) {
    let job = make_job(&pool).await;
    assert!(
        insert_run(&pool, job, "a", "running", "now()", "'success'")
            .await
            .is_err()
    );
    assert!(
        insert_run(&pool, job, "b", "ok", "NULL", "NULL")
            .await
            .is_err()
    );
    assert!(
        insert_run(&pool, job, "c", "failed", "NULL", "NULL")
            .await
            .is_err()
    );
    assert!(
        insert_run(&pool, job, "d", "late", "now()", "NULL")
            .await
            .is_err()
    );
    assert!(
        insert_run(&pool, job, "e", "unknown", "NULL", "NULL")
            .await
            .is_err()
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn runs_refuse_an_end_reason_that_does_not_agree_with_the_state(pool: PgPool) {
    let job = make_job(&pool).await;
    for (run_id, state, reason) in [
        ("a", "ok", "'fail'"),
        ("b", "failed", "'success'"),
        ("c", "removed", "'success'"),
        ("d", "late", "'fail'"),
        ("e", "ok", "'removed'"),
    ] {
        assert!(
            insert_run(&pool, job, run_id, state, "now()", reason)
                .await
                .is_err(),
            "{state} with {reason} must fail"
        );
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn only_late_alerts_have_an_alarm_number(pool: PgPool) {
    let job = make_job(&pool).await;
    let insert = |kind: &'static str, number: Option<i32>| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO alerts (organization_id, job_id, kind, alarm_number)
                 SELECT organization_id, id, $2, $3 FROM jobs WHERE id = $1",
            )
            .bind(job)
            .bind(kind)
            .bind(number)
            .execute(&pool)
            .await
        }
    };
    assert!(insert("late", Some(1)).await.is_ok());
    assert!(insert("failed", None).await.is_ok());
    assert!(insert("late", None).await.is_err());
    assert!(insert("recovered", Some(2)).await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn only_sent_deliveries_have_a_send_time(pool: PgPool) {
    let job = make_job(&pool).await;
    let alert: i64 = sqlx::query_scalar(
        "INSERT INTO alerts (organization_id, job_id, kind)
         SELECT organization_id, id, 'failed' FROM jobs WHERE id = $1 RETURNING id",
    )
    .bind(job)
    .fetch_one(&pool)
    .await
    .expect("insert alert");
    let insert = |status: &'static str, sent_at: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(&format!(
                "INSERT INTO deliveries (organization_id, alert_id, channel_name, provider, receiver, status, sent_at)
                 SELECT organization_id, id, 'ops', 'email', 'ops@example.com', $2, {sent_at}
                 FROM alerts WHERE id = $1"
            ))
            .bind(alert)
            .bind(status)
            .execute(&pool)
            .await
        }
    };
    assert!(insert("sent", "now()").await.is_ok());
    assert!(insert("pending", "NULL").await.is_ok());
    assert!(insert("sent", "NULL").await.is_err());
    assert!(insert("failed", "now()").await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn run_id_is_unique_for_each_job(pool: PgPool) {
    let job = make_job(&pool).await;
    insert_run(&pool, job, "same", "running", "NULL", "NULL")
        .await
        .expect("first run");
    assert!(
        insert_run(&pool, job, "same", "running", "NULL", "NULL")
            .await
            .is_err()
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn job_name_is_unique_for_each_organization(pool: PgPool) {
    let job = make_job(&pool).await;
    let organization: i64 = sqlx::query_scalar("SELECT organization_id FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(&pool)
        .await
        .expect("read job");
    let duplicate =
        sqlx::query("INSERT INTO jobs (organization_id, name) VALUES ($1, 'nightly-backup')")
            .bind(organization)
            .execute(&pool)
            .await;
    assert!(duplicate.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn channels_have_1_to_20_receivers(pool: PgPool) {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert organization");
    let insert = |name: &'static str, count: usize| {
        let receivers: Vec<String> = (0..count).map(|i| format!("r{i}@example.com")).collect();
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO channels (organization_id, name, provider, receivers)
                 VALUES ($1, $2, 'email', $3)",
            )
            .bind(organization)
            .bind(name)
            .bind(receivers)
            .execute(&pool)
            .await
        }
    };
    assert!(insert("none", 0).await.is_err());
    assert!(insert("one", 1).await.is_ok());
    assert!(insert("twenty", 20).await.is_ok());
    assert!(insert("twenty-one", 21).await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn languages_are_limited_to_en_us_and_pt_br(pool: PgPool) {
    let insert = |language: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO organizations (slug, name, language) VALUES ($1, 'X', $2)")
                .bind(language.to_lowercase())
                .bind(language)
                .execute(&pool)
                .await
        }
    };
    assert!(insert("en-US").await.is_ok());
    assert!(insert("pt-BR").await.is_ok());
    assert!(insert("fr-FR").await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn emails_must_be_lowercase(pool: PgPool) {
    let insert = |email: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO users (email, password_hash) VALUES ($1, 'x')")
                .bind(email)
                .execute(&pool)
                .await
        }
    };
    assert!(insert("ops@example.com").await.is_ok());
    assert!(insert("Ops@Example.com").await.is_err());
}

/// Make an organization and a channel in it. Return the organization id and the channel id.
async fn make_channel(pool: &PgPool, slug: &str) -> (i64, i64) {
    let organization: i64 =
        sqlx::query_scalar("INSERT INTO organizations (slug, name) VALUES ($1, $1) RETURNING id")
            .bind(slug)
            .fetch_one(pool)
            .await
            .expect("insert organization");
    let channel: i64 = sqlx::query_scalar(
        "INSERT INTO channels (organization_id, name, provider, receivers)
         VALUES ($1, 'ops', 'email', '{ops@example.com}') RETURNING id",
    )
    .bind(organization)
    .fetch_one(pool)
    .await
    .expect("insert channel");
    (organization, channel)
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_job_cannot_use_a_channel_of_another_organization(pool: PgPool) {
    let job = make_job(&pool).await;
    let (own_organization, own_channel) = {
        let organization: i64 =
            sqlx::query_scalar("SELECT organization_id FROM jobs WHERE id = $1")
                .bind(job)
                .fetch_one(&pool)
                .await
                .expect("read job");
        let channel: i64 = sqlx::query_scalar(
            "INSERT INTO channels (organization_id, name, provider, receivers)
             VALUES ($1, 'ops', 'email', '{ops@example.com}') RETURNING id",
        )
        .bind(organization)
        .fetch_one(&pool)
        .await
        .expect("insert channel");
        (organization, channel)
    };
    let (other_organization, other_channel) = make_channel(&pool, "other").await;
    let link = |organization: i64, channel: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "INSERT INTO job_channels (organization_id, job_id, channel_id) VALUES ($1, $2, $3)",
            )
            .bind(organization)
            .bind(job)
            .bind(channel)
            .execute(&pool)
            .await
        }
    };
    assert!(link(own_organization, own_channel).await.is_ok());
    assert!(link(own_organization, other_channel).await.is_err());
    assert!(link(other_organization, other_channel).await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_delivery_cannot_use_a_channel_of_another_organization(pool: PgPool) {
    let job = make_job(&pool).await;
    let alert: i64 = sqlx::query_scalar(
        "INSERT INTO alerts (organization_id, job_id, kind)
         SELECT organization_id, id, 'failed' FROM jobs WHERE id = $1 RETURNING id",
    )
    .bind(job)
    .fetch_one(&pool)
    .await
    .expect("insert alert");
    let (_, other_channel) = make_channel(&pool, "other").await;
    let result = sqlx::query(
        "INSERT INTO deliveries (organization_id, alert_id, channel_id, channel_name, provider, receiver)
         SELECT organization_id, id, $2, 'ops', 'email', 'ops@example.com' FROM alerts WHERE id = $1",
    )
    .bind(alert)
    .bind(other_channel)
    .execute(&pool)
    .await;
    assert!(result.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_alert_log_stays_when_a_job_is_deleted(pool: PgPool) {
    let job = make_job(&pool).await;
    insert_run(&pool, job, "a", "failed", "now()", "'fail'")
        .await
        .expect("insert run");
    let alert: i64 = sqlx::query_scalar(
        "INSERT INTO alerts (organization_id, job_id, run_number, kind)
         SELECT j.organization_id, j.id, r.id, 'failed' FROM jobs j JOIN runs r ON r.job_id = j.id
         WHERE j.id = $1 RETURNING id",
    )
    .bind(job)
    .fetch_one(&pool)
    .await
    .expect("insert alert");
    sqlx::query("DELETE FROM jobs WHERE id = $1")
        .bind(job)
        .execute(&pool)
        .await
        .expect("delete job");
    let (job_id, run_number): (Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT job_id, run_number FROM alerts WHERE id = $1")
            .bind(alert)
            .fetch_one(&pool)
            .await
            .expect("the alert stays");
    assert_eq!((job_id, run_number), (None, None));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn slugs_use_single_hyphens_between_letters_and_digits(pool: PgPool) {
    let insert = |slug: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query("INSERT INTO organizations (slug, name) VALUES ($1, 'X')")
                .bind(slug)
                .execute(&pool)
                .await
        }
    };
    for good in ["a", "acme", "acme-2", "a1-b2-c3"] {
        assert!(insert(good).await.is_ok(), "{good} must be valid");
    }
    for bad in ["", "-acme", "acme-", "a--b", "Acme", "acme_2"] {
        assert!(insert(bad).await.is_err(), "{bad} must be refused");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_running_run_has_no_alarms(pool: PgPool) {
    let job = make_job(&pool).await;
    let result = sqlx::query(
        "INSERT INTO runs (organization_id, job_id, run_id, state, expected_duration_seconds, deadline, alarm_count)
         SELECT organization_id, id, 'a', 'running', 60, now(), 1 FROM jobs WHERE id = $1",
    )
    .bind(job)
    .execute(&pool)
    .await;
    assert!(result.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_closed_run_has_no_next_alarm(pool: PgPool) {
    let job = make_job(&pool).await;
    let result = sqlx::query(
        "INSERT INTO runs (organization_id, job_id, run_id, state, expected_duration_seconds, deadline,
                           ended_at, end_reason, next_alarm_at)
         SELECT organization_id, id, 'a', 'late', 60, now(), now(), 'success', now() FROM jobs WHERE id = $1",
    )
    .bind(job)
    .execute(&pool)
    .await;
    assert!(result.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_alert_cannot_use_a_run_of_another_job(pool: PgPool) {
    let job = make_job(&pool).await;
    let other_job: i64 = sqlx::query_scalar(
        "INSERT INTO jobs (organization_id, name) SELECT organization_id, 'other' FROM jobs WHERE id = $1 RETURNING id",
    )
    .bind(job)
    .fetch_one(&pool)
    .await
    .expect("insert job");
    insert_run(&pool, other_job, "a", "failed", "now()", "'fail'")
        .await
        .expect("insert run");
    let result = sqlx::query(
        "INSERT INTO alerts (organization_id, job_id, run_number, kind)
         SELECT j.organization_id, j.id, (SELECT id FROM runs WHERE job_id = $2), 'failed'
         FROM jobs j WHERE j.id = $1",
    )
    .bind(job)
    .bind(other_job)
    .execute(&pool)
    .await;
    assert!(result.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_removed_run_with_alarms_has_a_resolved_incident(pool: PgPool) {
    let job = make_job(&pool).await;
    let insert = |run_id: &'static str, resolved: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(&format!(
                "INSERT INTO runs (organization_id, job_id, run_id, state, expected_duration_seconds, deadline,
                                   ended_at, end_reason, alarm_count, incident_resolved_at)
                 SELECT organization_id, id, $2, 'removed', 60, now(), now(), 'removed', 2, {resolved}
                 FROM jobs WHERE id = $1"
            ))
            .bind(job)
            .bind(run_id)
            .execute(&pool)
            .await
        }
    };
    assert!(insert("a", "now()").await.is_ok());
    assert!(insert("b", "NULL").await.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_alert_with_no_job_cannot_use_a_run_of_another_organization(pool: PgPool) {
    let job = make_job(&pool).await;
    insert_run(&pool, job, "a", "failed", "now()", "'fail'")
        .await
        .expect("insert run");
    let (other_organization, _) = make_channel(&pool, "other").await;
    let result = sqlx::query(
        "INSERT INTO alerts (organization_id, job_id, run_number, kind)
         VALUES ($1, NULL, (SELECT id FROM runs WHERE job_id = $2), 'failed')",
    )
    .bind(other_organization)
    .bind(job)
    .execute(&pool)
    .await;
    assert!(result.is_err());
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn one_pending_invitation_for_each_email(pool: PgPool) {
    let organization: i64 = sqlx::query_scalar(
        "INSERT INTO organizations (slug, name) VALUES ('acme', 'Acme') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .expect("insert organization");
    let invite = |token: &'static [u8], accepted: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query(&format!(
                "INSERT INTO invitations (organization_id, email, role, token_hash, expires_at, accepted_at)
                 VALUES ($1, 'ops@example.com', 'member', $2, now() + interval '7 days', {accepted})"
            ))
            .bind(organization)
            .bind(token)
            .execute(&pool)
            .await
        }
    };
    assert!(invite(b"a", "now()").await.is_ok());
    assert!(invite(b"b", "NULL").await.is_ok());
    assert!(invite(b"c", "NULL").await.is_err());
}
