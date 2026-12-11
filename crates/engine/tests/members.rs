//! Tests for members, invitations and API keys: each form and each role in
//! the roles table, and the last-owner rule.

mod common;

use axum::http::StatusCode;
use common::{TestUser, app, send, sign_up};
use cronchk::web::auth::safe_next;
use sqlx::PgPool;

/// An organization "acme" with an owner, an admin and a member.
struct Team {
    app: axum::Router,
    owner: TestUser,
    admin: TestUser,
    member: TestUser,
}

async fn team(pool: &PgPool, extra_config: &str) -> Team {
    let app = app(pool, extra_config);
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
        app,
        owner,
        admin,
        member,
    }
}

async fn role_of(pool: &PgPool, email: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT m.role FROM memberships m JOIN users u ON u.id = m.user_id
         JOIN organizations o ON o.id = m.organization_id
         WHERE o.slug = 'acme' AND u.email = $1",
    )
    .bind(email)
    .fetch_optional(pool)
    .await
    .expect("role")
}

async fn user_id(pool: &PgPool, email: &str) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE email = $1")
        .bind(email)
        .fetch_one(pool)
        .await
        .expect("user")
}

/// The invitation token in a members page that shows a new link.
fn invitation_token(body: &str) -> String {
    let start = body.find("/invite/").expect("invitation link") + "/invite/".len();
    body[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// The API key in a keys page that shows a new key.
fn new_key(body: &str) -> String {
    let start = body.find("ck_").expect("new key");
    body[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect()
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn each_role_sees_the_members(pool: PgPool) {
    let team = team(&pool, "").await;
    for user in [&team.owner, &team.admin, &team.member] {
        let page = user.get(&team.app, "/o/acme/members").await;
        assert_eq!(page.status, StatusCode::OK, "{}", user.email);
        assert!(page.body.contains("member@example.com"));
    }
    // Only admins and owners see the invitation form.
    assert!(
        !team
            .member
            .get(&team.app, "/o/acme/members")
            .await
            .body
            .contains("/o/acme/invitations")
    );
    assert!(
        team.admin
            .get(&team.app, "/o/acme/members")
            .await
            .body
            .contains("/o/acme/invitations")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn only_the_owner_changes_roles_and_removes_members(pool: PgPool) {
    let team = team(&pool, "").await;
    let member_id = user_id(&pool, "member@example.com").await;
    let path = format!("/o/acme/members/{member_id}/role");
    for user in [&team.admin, &team.member] {
        let answer = user.post(&team.app, &path, &[("role", "admin")]).await;
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", user.email);
    }
    assert_eq!(
        role_of(&pool, "member@example.com").await.as_deref(),
        Some("member")
    );
    let answer = team
        .owner
        .post(&team.app, &path, &[("role", "admin")])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(
        role_of(&pool, "member@example.com").await.as_deref(),
        Some("admin")
    );
    let remove = format!("/o/acme/members/{member_id}/remove");
    assert_eq!(
        team.admin.post(&team.app, &remove, &[]).await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        team.owner.post(&team.app, &remove, &[]).await.status,
        StatusCode::SEE_OTHER
    );
    assert_eq!(role_of(&pool, "member@example.com").await, None);
    // A bad role is refused.
    let admin_id = user_id(&pool, "admin@example.com").await;
    let bad = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/members/{admin_id}/role"),
            &[("role", "root")],
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_organization_keeps_one_owner(pool: PgPool) {
    let team = team(&pool, "").await;
    let owner_id = user_id(&pool, "owner@example.com").await;
    let demote = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/members/{owner_id}/role"),
            &[("role", "member")],
        )
        .await;
    assert_eq!(demote.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(demote.body.contains("must keep one owner"));
    let leave = team.owner.post(&team.app, "/o/acme/leave", &[]).await;
    assert_eq!(leave.status, StatusCode::UNPROCESSABLE_ENTITY);
    let remove = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/members/{owner_id}/remove"),
            &[],
        )
        .await;
    assert_eq!(remove.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        role_of(&pool, "owner@example.com").await.as_deref(),
        Some("owner")
    );
    // With a second owner, the first can leave.
    let admin_id = user_id(&pool, "admin@example.com").await;
    team.owner
        .post(
            &team.app,
            &format!("/o/acme/members/{admin_id}/role"),
            &[("role", "owner")],
        )
        .await;
    let leave = team.owner.post(&team.app, "/o/acme/leave", &[]).await;
    assert_eq!(leave.status, StatusCode::SEE_OTHER);
    assert_eq!(role_of(&pool, "owner@example.com").await, None);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_member_can_leave(pool: PgPool) {
    let team = team(&pool, "").await;
    let leave = team.member.post(&team.app, "/o/acme/leave", &[]).await;
    assert_eq!(leave.status, StatusCode::SEE_OTHER);
    assert_eq!(role_of(&pool, "member@example.com").await, None);
    assert_eq!(
        team.member.get(&team.app, "/o/acme").await.status,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_invitation_works_for_a_user_with_the_right_email(pool: PgPool) {
    let team = team(&pool, "").await;
    let other = sign_up(&team.app, "new@example.com", "New Org").await;
    let refused = team
        .member
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "new@example.com"), ("role", "member")],
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    let page = team
        .admin
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "New@Example.com"), ("role", "admin")],
        )
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let token = invitation_token(&page.body);
    assert_eq!(token.len(), 40);
    // The link shows one time: the members page does not show it again.
    assert!(
        !team
            .admin
            .get(&team.app, "/o/acme/members")
            .await
            .body
            .contains(&token)
    );
    // Another user cannot use it.
    let wrong = team
        .member
        .post(&team.app, &format!("/invite/{token}"), &[])
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let joined = other
        .post(&team.app, &format!("/invite/{token}"), &[])
        .await;
    assert_eq!(joined.status, StatusCode::SEE_OTHER);
    assert_eq!(joined.location(), "/o/acme");
    assert_eq!(
        role_of(&pool, "new@example.com").await.as_deref(),
        Some("admin")
    );
    // An invitation works one time.
    let again = other.get(&team.app, &format!("/invite/{token}")).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_new_person_signs_up_with_an_invitation_on_an_invite_only_install(pool: PgPool) {
    let team = team(&pool, "").await;
    // An invite-only app on the same database.
    let closed = common::app_with(&pool, "signup = \"invite_only\"\n");
    let page = team
        .owner
        .post(
            &closed,
            "/o/acme/invitations",
            &[("email", "guest@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    let invite = send(&closed, "GET", &format!("/invite/{token}"), &[], None, None).await;
    assert_eq!(invite.status, StatusCode::OK);
    assert!(invite.body.contains("guest@example.com"));
    let created = send(
        &closed,
        "POST",
        &format!("/invite/{token}/signup"),
        &[],
        Some(&[
            ("name", "Guest"),
            ("password", "correct horse battery"),
            ("language", "pt-BR"),
        ]),
        None,
    )
    .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER, "{}", created.body);
    assert_eq!(created.location(), "/o/acme");
    assert!(created.session_token().is_some());
    assert_eq!(
        role_of(&pool, "guest@example.com").await.as_deref(),
        Some("member")
    );
    // No new organization for the guest.
    let organizations: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memberships m JOIN users u ON u.id = m.user_id
         WHERE u.email = 'guest@example.com'",
    )
    .fetch_one(&pool)
    .await
    .expect("count");
    assert_eq!(organizations, 1);
}

/// The first user of an invite-only install comes from `cronchk create-user`
/// (here its function, `users::create_user`). This user logs in and invites
/// a person, who signs up with the invitation.
#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_first_user_of_an_invite_only_install_invites_a_person(pool: PgPool) {
    let closed = common::app_with(&pool, "");
    cronchk::users::create_user(
        &pool,
        &cronchk::users::SignupInput {
            name: "Owner".to_string(),
            email: "owner@example.com".to_string(),
            password: common::PASSWORD.to_string(),
            language: "en-US".to_string(),
            organization: "Acme".to_string(),
        },
    )
    .await
    .expect("first user");
    let login = send(
        &closed,
        "POST",
        "/login",
        &[],
        Some(&[
            ("email", "owner@example.com"),
            ("password", common::PASSWORD),
        ]),
        None,
    )
    .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    let owner = TestUser {
        email: "owner@example.com".to_string(),
        cookie: format!(
            "cronchk_session={}",
            login.session_token().expect("session")
        ),
    };
    let page = owner
        .post(
            &closed,
            "/o/acme/invitations",
            &[("email", "guest@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    let created = send(
        &closed,
        "POST",
        &format!("/invite/{token}/signup"),
        &[],
        Some(&[
            ("name", "Guest"),
            ("password", common::PASSWORD),
            ("language", "en-US"),
        ]),
        None,
    )
    .await;
    assert_eq!(created.status, StatusCode::SEE_OTHER, "{}", created.body);
    assert_eq!(created.location(), "/o/acme");
    assert_eq!(
        role_of(&pool, "guest@example.com").await.as_deref(),
        Some("member")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_ended_or_revoked_invitation_does_not_work(pool: PgPool) {
    let team = team(&pool, "").await;
    let page = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "late@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    sqlx::query("UPDATE invitations SET expires_at = clock_timestamp() - interval '1 second'")
        .execute(&pool)
        .await
        .expect("end invitation");
    let ended = send(
        &team.app,
        "GET",
        &format!("/invite/{token}"),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(ended.status, StatusCode::NOT_FOUND);
    let page = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "gone@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    let id: i64 = sqlx::query_scalar("SELECT id FROM invitations WHERE email = 'gone@example.com'")
        .fetch_one(&pool)
        .await
        .expect("invitation");
    let member_revoke = team
        .member
        .post(&team.app, &format!("/o/acme/invitations/{id}/revoke"), &[])
        .await;
    assert_eq!(member_revoke.status, StatusCode::FORBIDDEN);
    let revoked = team
        .admin
        .post(&team.app, &format!("/o/acme/invitations/{id}/revoke"), &[])
        .await;
    assert_eq!(revoked.status, StatusCode::SEE_OTHER);
    let answer = send(
        &team.app,
        "GET",
        &format!("/invite/{token}"),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_invitation_for_a_member_or_for_owner_is_refused(pool: PgPool) {
    let team = team(&pool, "").await;
    let member = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "member@example.com"), ("role", "member")],
        )
        .await;
    assert_eq!(member.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(member.body.contains("is a member already"));
    let owner = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "x@example.com"), ("role", "owner")],
        )
        .await;
    assert_eq!(owner.status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_log_in_from_an_invitation_comes_back_to_it(pool: PgPool) {
    let team = team(&pool, "").await;
    let page = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "member2@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    sign_up(&team.app, "member2@example.com", "Other").await;
    let invite = send(
        &team.app,
        "GET",
        &format!("/invite/{token}"),
        &[],
        None,
        None,
    )
    .await;
    assert!(
        invite
            .body
            .contains(&format!("/login?next=/invite/{token}"))
    );
    let login = send(
        &team.app,
        "POST",
        "/login",
        &[],
        Some(&[
            ("email", "member2@example.com"),
            ("password", common::PASSWORD),
            ("next", &format!("/invite/{token}")),
        ]),
        None,
    )
    .await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    assert_eq!(login.location(), format!("/invite/{token}"));
}

#[test]
fn the_next_path_stays_on_this_site() {
    assert_eq!(safe_next("/invite/abc"), "/invite/abc");
    assert_eq!(safe_next("/o/acme?x=1"), "/o/acme?x=1");
    assert_eq!(safe_next("/o/acme?name=a b"), "/o/acme?name=a%20b");
    for bad in [
        "https://evil.example",
        "//evil.example",
        "/\\evil.example",
        "evil",
        "",
        "/a\nb",
    ] {
        assert_eq!(safe_next(bad), "/", "{bad:?}");
    }
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn api_keys_are_for_admins_and_owners(pool: PgPool) {
    let team = team(&pool, "").await;
    assert_eq!(
        team.member.get(&team.app, "/o/acme/keys").await.status,
        StatusCode::FORBIDDEN
    );
    let refused = team
        .member
        .post(&team.app, "/o/acme/keys", &[("name", "x")])
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    for user in [&team.admin, &team.owner] {
        assert_eq!(
            user.get(&team.app, "/o/acme/keys").await.status,
            StatusCode::OK
        );
    }
    // The organization page links to the keys only for admins and owners.
    assert!(
        !team
            .member
            .get(&team.app, "/o/acme")
            .await
            .body
            .contains("/o/acme/keys")
    );
    assert!(
        team.admin
            .get(&team.app, "/o/acme")
            .await
            .body
            .contains("/o/acme/keys")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_new_key_shows_one_time_and_a_revoked_key_stops_working(pool: PgPool) {
    let team = team(&pool, "").await;
    let page = team
        .admin
        .post(&team.app, "/o/acme/keys", &[("name", "backup server")])
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let key = new_key(&page.body);
    assert_eq!(key.len(), 43);
    let list = team.admin.get(&team.app, "/o/acme/keys").await;
    assert!(list.body.contains("backup server"));
    assert!(
        !list.body.contains(&key),
        "the full key shows one time only"
    );
    assert!(list.body.contains(&key[..10]));
    // The key works for a ping.
    let ping = |key: String| {
        let app = team.app.clone();
        async move {
            send(
                &app,
                "POST",
                "/api/v1/ping",
                &[("authorization", &format!("Bearer {key}"))],
                None,
                None,
            )
            .await
        }
    };
    let ok = send(
        &team.app,
        "POST",
        &format!("/api/v1/ping/{key}"),
        &[],
        Some(&[]),
        None,
    )
    .await;
    // A form body is not JSON: 400 shows that the key was accepted.
    assert_eq!(ok.status, StatusCode::BAD_REQUEST, "{}", ok.body);
    let id: i64 = sqlx::query_scalar("SELECT id FROM api_keys")
        .fetch_one(&pool)
        .await
        .expect("key");
    let member_revoke = team
        .member
        .post(&team.app, &format!("/o/acme/keys/{id}/revoke"), &[])
        .await;
    assert_eq!(member_revoke.status, StatusCode::FORBIDDEN);
    let revoked = team
        .owner
        .post(&team.app, &format!("/o/acme/keys/{id}/revoke"), &[])
        .await;
    assert_eq!(revoked.status, StatusCode::SEE_OTHER);
    // The cache of this instance forgot the key: it stops at once.
    assert_eq!(ping(key).await.status, StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn another_organization_cannot_touch_these_members_or_keys(pool: PgPool) {
    let team = team(&pool, "").await;
    let stranger = sign_up(&team.app, "stranger@example.com", "Strangers").await;
    let member_id = user_id(&pool, "member@example.com").await;
    for path in ["/o/acme/members", "/o/acme/keys"] {
        assert_eq!(
            stranger.get(&team.app, path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let answer = stranger
        .post(
            &team.app,
            &format!("/o/acme/members/{member_id}/remove"),
            &[],
        )
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(
        role_of(&pool, "member@example.com").await.as_deref(),
        Some("member")
    );
    // An owner of another organization cannot remove an acme member by id
    // through the own organization path either.
    let own = stranger
        .post(
            &team.app,
            &format!("/o/strangers/members/{member_id}/remove"),
            &[],
        )
        .await;
    assert_eq!(own.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        role_of(&pool, "member@example.com").await.as_deref(),
        Some("member")
    );
}

#[test]
fn a_next_path_with_other_characters_is_encoded() {
    assert_eq!(safe_next("/é"), "/%C3%A9");
    assert_eq!(safe_next("/o/acme\u{2028}"), "/o/acme%E2%80%A8");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_invitation_token_gets_404_and_no_crash(pool: PgPool) {
    let team = team(&pool, "").await;
    for path in [
        "/invite/%C3%A9",
        "/invite/abc",
        "/invite/ABCDEFGHIJKLMNOPQRSTUVWXYZABCDEFGHIJKLMN",
    ] {
        let page = send(&team.app, "GET", path, &[], None, None).await;
        assert_eq!(page.status, StatusCode::NOT_FOUND, "{path}");
        let post = send(&team.app, "POST", path, &[], None, None).await;
        assert_eq!(post.status, StatusCode::NOT_FOUND, "{path}");
    }
    let page = send(
        &team.app,
        "GET",
        "/login?next=/%C3%A9",
        &[("cookie", &team.owner.cookie)],
        None,
        None,
    )
    .await;
    assert_eq!(page.status, StatusCode::SEE_OTHER);
    assert_eq!(page.location(), "/%C3%A9");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn invited_sign_ups_have_a_limit(pool: PgPool) {
    let team = team(&pool, "").await;
    let token = "a".repeat(40);
    for n in 0..10 {
        let answer = send(
            &team.app,
            "POST",
            &format!("/invite/{token}/signup"),
            &[],
            Some(&[
                ("name", "X"),
                ("password", "correct horse battery"),
                ("language", "en-US"),
            ]),
            Some("198.51.100.5:1"),
        )
        .await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "try {n}");
    }
    let answer = send(
        &team.app,
        "POST",
        &format!("/invite/{token}/signup"),
        &[],
        Some(&[
            ("name", "X"),
            ("password", "correct horse battery"),
            ("language", "en-US"),
        ]),
        Some("198.51.100.5:1"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_revoke_by_another_organization_changes_nothing(pool: PgPool) {
    let team = team(&pool, "").await;
    let page = team
        .owner
        .post(&team.app, "/o/acme/keys", &[("name", "k")])
        .await;
    let key = new_key(&page.body);
    let id: i64 = sqlx::query_scalar("SELECT id FROM api_keys")
        .fetch_one(&pool)
        .await
        .expect("key");
    let stranger = sign_up(&team.app, "stranger@example.com", "Strangers").await;
    let answer = stranger
        .post(&team.app, &format!("/o/strangers/keys/{id}/revoke"), &[])
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    let revoked: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("key");
    assert!(revoked.is_none());
    let ping = send(
        &team.app,
        "POST",
        &format!("/api/v1/ping/{key}"),
        &[],
        Some(&[]),
        None,
    )
    .await;
    assert_eq!(ping.status, StatusCode::BAD_REQUEST, "the key still works");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_new_owner_must_be_below_the_owner_limit(pool: PgPool) {
    let team = team(&pool, "").await;
    let member_id = user_id(&pool, "member@example.com").await;
    // The member owns 1 organization ("Member Org"); add 19.
    sqlx::query(
        "INSERT INTO organizations (slug, name) SELECT 'extra-' || n, 'Extra' FROM generate_series(1, 19) n",
    )
    .execute(&pool)
    .await
    .expect("organizations");
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, $1, 'owner' FROM organizations o WHERE o.slug LIKE 'extra-%'",
    )
    .bind(member_id)
    .execute(&pool)
    .await
    .expect("memberships");
    let answer = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/members/{member_id}/role"),
            &[("role", "owner")],
        )
        .await;
    assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(answer.body.contains("maximum number of organizations"));
    assert_eq!(
        role_of(&pool, "member@example.com").await.as_deref(),
        Some("member")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_bad_id_in_a_path_gets_the_html_400_page(pool: PgPool) {
    let team = team(&pool, "").await;
    let answer = team
        .owner
        .post(&team.app, "/o/acme/members/abc/role", &[("role", "admin")])
        .await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    assert!(answer.body.contains("The request is not valid"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_log_in_over_the_limit_keeps_the_next_path(pool: PgPool) {
    let team = team(&pool, "").await;
    let form = [
        ("email", "x@example.com"),
        ("password", "wrong password"),
        ("next", "/invite/abc"),
    ];
    for _ in 0..10 {
        send(
            &team.app,
            "POST",
            "/login",
            &[],
            Some(&form),
            Some("198.51.100.9:1"),
        )
        .await;
    }
    let answer = send(
        &team.app,
        "POST",
        "/login",
        &[],
        Some(&form),
        Some("198.51.100.9:1"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(answer.body.contains("value=\"/invite/abc\""));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_accept_with_no_session_goes_to_the_invitation_page(pool: PgPool) {
    let team = team(&pool, "").await;
    let page = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "nobody@example.com"), ("role", "member")],
        )
        .await;
    let token = invitation_token(&page.body);
    let answer = send(
        &team.app,
        "POST",
        &format!("/invite/{token}"),
        &[],
        None,
        None,
    )
    .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), format!("/invite/{token}"));
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_owner_who_removes_themselves_goes_to_the_start_page(pool: PgPool) {
    let team = team(&pool, "").await;
    let admin_id = user_id(&pool, "admin@example.com").await;
    team.owner
        .post(
            &team.app,
            &format!("/o/acme/members/{admin_id}/role"),
            &[("role", "owner")],
        )
        .await;
    let owner_id = user_id(&pool, "owner@example.com").await;
    let answer = team
        .owner
        .post(
            &team.app,
            &format!("/o/acme/members/{owner_id}/remove"),
            &[],
        )
        .await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location(), "/");
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn an_invitation_for_an_existing_member_is_not_used(pool: PgPool) {
    let team = team(&pool, "").await;
    let bob = sign_up(&team.app, "bob@example.com", "Bob Org").await;
    let page = team
        .owner
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "bob@example.com"), ("role", "admin")],
        )
        .await;
    let token = invitation_token(&page.body);
    // Bob becomes a member by another path.
    sqlx::query(
        "INSERT INTO memberships (organization_id, user_id, role)
         SELECT o.id, u.id, 'member' FROM organizations o, users u
         WHERE o.slug = 'acme' AND u.email = 'bob@example.com'",
    )
    .execute(&pool)
    .await
    .expect("membership");
    let answer = bob.post(&team.app, &format!("/invite/{token}"), &[]).await;
    assert_eq!(answer.status, StatusCode::CONFLICT);
    assert!(
        answer
            .body
            .contains("You are a member of this organization already")
    );
    assert_eq!(
        role_of(&pool, "bob@example.com").await.as_deref(),
        Some("member")
    );
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM invitations WHERE accepted_at IS NULL")
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(pending, 1);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_demoted_inviter_loses_the_pending_invitations(pool: PgPool) {
    let team = team(&pool, "").await;
    team.admin
        .post(
            &team.app,
            "/o/acme/invitations",
            &[("email", "x@example.com"), ("role", "admin")],
        )
        .await;
    let admin_id = user_id(&pool, "admin@example.com").await;
    team.owner
        .post(
            &team.app,
            &format!("/o/acme/members/{admin_id}/role"),
            &[("role", "member")],
        )
        .await;
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM invitations")
        .fetch_one(&pool)
        .await
        .expect("count");
    assert_eq!(pending, 0);
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn a_role_that_changed_during_the_request_counts(pool: PgPool) {
    let _team = team(&pool, "").await;
    let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(&pool)
        .await
        .expect("organization");
    let admin_id = user_id(&pool, "admin@example.com").await;
    // The handler saw "admin"; then the owner demoted the admin.
    sqlx::query(
        "UPDATE memberships SET role = 'member' WHERE user_id = $1 AND organization_id = $2",
    )
    .bind(admin_id)
    .bind(organization)
    .execute(&pool)
    .await
    .expect("demote");
    let invite =
        cronchk::members::invite(&pool, organization, admin_id, "x@example.com", "admin").await;
    assert!(
        matches!(invite, Err(cronchk::members::InviteError::Forbidden)),
        "{invite:?}"
    );
    let key = cronchk::api_keys::create(&pool, organization, admin_id, "k").await;
    assert!(
        matches!(key, Err(cronchk::api_keys::KeyError::Forbidden)),
        "{key:?}"
    );
    let member_id = user_id(&pool, "member@example.com").await;
    let role =
        cronchk::members::change_role(&pool, organization, admin_id, member_id, "admin").await;
    assert!(
        matches!(role, Err(cronchk::members::MemberError::Forbidden)),
        "{role:?}"
    );
    let remove = cronchk::members::remove(&pool, organization, admin_id, member_id).await;
    assert!(
        matches!(remove, Err(cronchk::members::MemberError::Forbidden)),
        "{remove:?}"
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn change_role_tells_whether_the_role_changed(pool: PgPool) {
    let _team = team(&pool, "").await;
    let organization: i64 = sqlx::query_scalar("SELECT id FROM organizations WHERE slug = 'acme'")
        .fetch_one(&pool)
        .await
        .expect("organization");
    let owner_id = user_id(&pool, "owner@example.com").await;
    let admin_id = user_id(&pool, "admin@example.com").await;
    let same =
        cronchk::members::change_role(&pool, organization, owner_id, admin_id, "admin").await;
    assert!(matches!(same, Ok(false)), "{same:?}");
    let changed =
        cronchk::members::change_role(&pool, organization, owner_id, admin_id, "member").await;
    assert!(matches!(changed, Ok(true)), "{changed:?}");
    assert_eq!(
        role_of(&pool, "admin@example.com").await.as_deref(),
        Some("member")
    );
}

#[sqlx::test(migrator = "cronchk::db::MIGRATOR")]
async fn the_keys_page_shows_the_ping_url_of_the_install(pool: PgPool) {
    // With no api_url: the ping API is on the public URL.
    let team = team(&pool, "").await;
    let list = team.admin.get(&team.app, "/o/acme/keys").await;
    assert!(
        list.body.contains("https://c.example.com/api/v1/ping"),
        "{}",
        list.body
    );
    // An install with the ping API on another host. The sessions are in the
    // database, so the same users work with this router.
    let api_app = app(&pool, "api_url = \"https://api.example.net/\"\n");
    let page = team
        .admin
        .post(&api_app, "/o/acme/keys", &[("name", "k")])
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let key = new_key(&page.body);
    assert!(page.body.contains("https://api.example.net/api/v1/ping"));
    assert!(
        page.body.contains(&format!(
            "CRONCHK_URL=https://api.example.net\nCRONCHK_KEY={key}"
        )),
        "{}",
        page.body
    );
    // The two lines show only with a new key.
    let list = team.admin.get(&api_app, "/o/acme/keys").await;
    assert!(!list.body.contains("CRONCHK_URL="));
}
