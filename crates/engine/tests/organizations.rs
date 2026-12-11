//! Tests for organizations: create, switch, and access by a user who is not
//! a member.

mod common;

use axum::http::StatusCode;
use common::{app, send, sign_up};
use sqlx::PgPool;

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_user_creates_another_organization(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    let created = ana
        .post(
            &app,
            "/organizations/new",
            &[("name", "Ação Labs"), ("language", "pt-BR")],
        )
        .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER, "{}", created.body);
    assert_eq!(created.location(), "/o/acao-labs");
    let (role, language): (String, String) = sqlx::query_as(
        "SELECT m.role, o.language FROM memberships m
         JOIN organizations o ON o.id = m.organization_id WHERE o.slug = 'acao-labs'",
    )
    .fetch_one(&pool)
    .await
    .expect("membership");
    assert_eq!((role.as_str(), language.as_str()), ("owner", "pt-BR"));
    let page = ana.get(&app, "/o/acao-labs").await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Ação Labs"));
    assert!(page.body.contains("Your role: Owner"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_user_switches_between_organizations(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    let created = ana
        .post(
            &app,
            "/organizations/new",
            &[("name", "Beta"), ("language", "en-US")],
        )
        .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER);
    let home = ana.get(&app, "/").await;
    assert!(home.body.contains("href=\"/o/acme\""));
    assert!(home.body.contains("href=\"/o/beta\""));
    assert!(home.body.contains("href=\"/organizations/new\""));
    for slug in ["acme", "beta"] {
        let page = ana.get(&app, &format!("/o/{slug}")).await;
        assert_eq!(page.status, StatusCode::OK, "{slug}");
        assert!(page.body.contains("All your organizations"));
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_user_who_is_not_a_member_gets_404(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    let bia = sign_up(&app, "bia@example.com", "Beta").await;
    let other = bia.get(&app, "/o/acme").await;
    assert_eq!(other.status, StatusCode::NOT_FOUND);
    // The same answer as for an organization that does not exist.
    let missing = bia.get(&app, "/o/no-such-org").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(other.body, missing.body);
    assert_eq!(ana.get(&app, "/o/acme").await.status, StatusCode::OK);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn organization_pages_need_a_session(pool: PgPool) {
    let app = app(&pool, "");
    sign_up(&app, "ana@example.com", "Acme").await;
    for (method, path) in [
        ("GET", "/o/acme"),
        ("GET", "/organizations/new"),
        ("POST", "/organizations/new"),
    ] {
        let answer = send(&app, method, path, &[], Some(&[("name", "X")]), None).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{method} {path}");
        assert_eq!(answer.location(), "/login");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_organization_name_shows_the_form_again(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    let answer = ana
        .post(
            &app,
            "/organizations/new",
            &[("name", "  "), ("language", "pt-BR")],
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        answer
            .body
            .contains("Write an organization name of 1 to 80 characters.")
    );
    assert!(answer.body.contains("<option value=\"pt-BR\" selected>"));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM organizations")
            .fetch_one(&pool)
            .await
            .expect("count"),
        1
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn organization_creates_have_limits(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    for n in 0..5 {
        let answer = ana
            .post(
                &app,
                "/organizations/new",
                &[("name", "Acme"), ("language", "en-US")],
            )
            .await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "create {n}");
    }
    // 5 creates each minute for each user.
    let refused = ana
        .post(
            &app,
            "/organizations/new",
            &[("name", "Acme"), ("language", "en-US")],
        )
        .await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    // At most 20 owned organizations: the user owns 6, add 14.
    sqlx::query(
        "INSERT INTO organizations (slug, name)
         SELECT 'extra-' || n, 'Extra' FROM generate_series(1, 14) n",
    )
    .execute(&pool)
    .await
    .expect("organizations");
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, u.id, 'owner' FROM organizations o, users u WHERE o.slug LIKE 'extra-%'",
    )
    .execute(&pool)
    .await
    .expect("memberships");
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users")
        .fetch_one(&pool)
        .await
        .expect("user");
    let full = cronchk::orgs::create(&pool, user_id, "One more", "en-US").await;
    assert!(
        matches!(full, Err(cronchk::orgs::CreateError::TooMany)),
        "{full:?}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn many_organizations_with_one_name_get_free_slugs(pool: PgPool) {
    let mut connection = pool.acquire().await.expect("connection");
    let mut slugs = std::collections::BTreeSet::new();
    for _ in 0..22 {
        let (_, slug) = cronchk::users::create_organization(&mut connection, "Acme", "en-US")
            .await
            .expect("create");
        slugs.insert(slug);
    }
    assert_eq!(slugs.len(), 22);
    assert!(slugs.contains("acme") && slugs.contains("acme-20"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_name_does_not_count_against_the_limit(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    for _ in 0..6 {
        let answer = ana
            .post(
                &app,
                "/organizations/new",
                &[("name", " "), ("language", "en-US")],
            )
            .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let answer = ana
        .post(
            &app,
            "/organizations/new",
            &[("name", "Good"), ("language", "en-US")],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_user_at_the_maximum_sees_the_limit_and_not_429(pool: PgPool) {
    let app = app(&pool, "");
    let ana = sign_up(&app, "ana@example.com", "Acme").await;
    sqlx::query(
        "INSERT INTO organizations (slug, name)
         SELECT 'extra-' || n, 'Extra' FROM generate_series(1, 19) n",
    )
    .execute(&pool)
    .await
    .expect("organizations");
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, u.id, 'owner' FROM organizations o, users u WHERE o.slug LIKE 'extra-%'",
    )
    .execute(&pool)
    .await
    .expect("memberships");
    for _ in 0..6 {
        let answer = ana
            .post(
                &app,
                "/organizations/new",
                &[("name", "One more"), ("language", "en-US")],
            )
            .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(answer.body.contains("maximum number of organizations (20)"));
    }
}
