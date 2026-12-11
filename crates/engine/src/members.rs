//! Members and invitations of an organization.
//!
//! An organization always keeps one owner. Each change that can remove an
//! owner (a role change, a removal, a leave) locks the organization row
//! first and counts the owners in the same transaction.

use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};

use crate::keys::random_base32;
use crate::orgs::{Role, lock_organization, role_of};
use crate::users::{
    self, InputError, User, check_email, check_language, check_name, check_password, hash_password,
    token_hash,
};

/// The length of an invitation: 7 days.
pub const INVITATION_DAYS: i32 = 7;

/// The most pending invitations of one organization.
pub const MAX_PENDING_INVITATIONS: i64 = 100;

/// The number of random base32 characters in an invitation token.
const INVITATION_TOKEN_CHARS: usize = 40;

/// True when a text has the form of an invitation token (the base32 letters
/// `a` to `z` and the digits `2` to `7`). Check it before a token goes into
/// a URL or a header.
pub fn is_token_format(token: &str) -> bool {
    token.len() == INVITATION_TOKEN_CHARS
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

/// A member in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub user_id: i64,
    pub name: String,
    pub email: String,
    pub role: Role,
    pub joined_at: DateTime<Utc>,
}

/// A pending invitation in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingInvitation {
    pub id: i64,
    pub email: String,
    pub role: Role,
    pub expires_at: DateTime<Utc>,
}

/// A failed member change.
#[derive(Debug, thiserror::Error)]
pub enum MemberError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    #[error("the organization must keep one owner")]
    LastOwner,
    #[error("the user owns the maximum number of organizations")]
    TooManyOwned,
    #[error("the user is not a member")]
    NotMember,
    #[error("the role is not valid")]
    BadRole,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// A failed invitation.
#[derive(Debug, thiserror::Error)]
pub enum InviteError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("the role is not valid")]
    BadRole,
    #[error("the person is a member")]
    AlreadyMember,
    #[error("the organization has the maximum number of pending invitations")]
    TooMany,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// A failed accept.
#[derive(Debug, thiserror::Error)]
pub enum AcceptError {
    #[error("the invitation does not exist, ended or was used")]
    NotValid,
    #[error("the invitation is for another email address")]
    OtherEmail,
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("a user with this email address exists")]
    EmailTaken,
    #[error("the user is a member already")]
    AlreadyMember,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the password hash failed: {0}")]
    Hash(String),
}

/// The members of an organization, owners first, then by name.
pub async fn list(pool: &PgPool, organization_id: i64) -> Result<Vec<Member>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT u.id, u.name, u.email, m.role, m.created_at
         FROM memberships m JOIN users u ON u.id = m.user_id
         WHERE m.organization_id = $1
         ORDER BY CASE m.role WHEN 'owner' THEN 0 WHEN 'admin' THEN 1 ELSE 2 END,
                  lower(u.name), u.id",
        organization_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(Member {
                user_id: row.id,
                name: row.name,
                email: row.email,
                role: Role::parse(&row.role)?,
                joined_at: row.created_at,
            })
        })
        .collect())
}

/// The pending invitations of an organization that have not ended.
pub async fn pending_invitations(
    pool: &PgPool,
    organization_id: i64,
) -> Result<Vec<PendingInvitation>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT id, email, role, expires_at FROM invitations
         WHERE organization_id = $1 AND accepted_at IS NULL AND expires_at > clock_timestamp()
         ORDER BY created_at DESC, id DESC",
        organization_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(PendingInvitation {
                id: row.id,
                email: row.email,
                role: Role::parse(&row.role)?,
                expires_at: row.expires_at,
            })
        })
        .collect())
}

async fn owner_count(
    connection: &mut PgConnection,
    organization_id: i64,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM memberships WHERE organization_id = $1 AND role = 'owner'",
        organization_id
    )
    .fetch_one(&mut *connection)
    .await
}

/// Change the role of a member (by an owner, `actor_id`). The last owner
/// cannot stop being an owner. Give true when the role changed, and false
/// when the member already has this role.
pub async fn change_role(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    user_id: i64,
    role: &str,
) -> Result<bool, MemberError> {
    let role = Role::parse(role).ok_or(MemberError::BadRole)?;
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if !role_of(&mut tx, organization_id, actor_id)
        .await?
        .is_some_and(Role::can_manage_members)
    {
        return Err(MemberError::Forbidden);
    }
    let current = role_of(&mut tx, organization_id, user_id)
        .await?
        .ok_or(MemberError::NotMember)?;
    if current == role {
        return Ok(false);
    }
    if current == Role::Owner
        && role != Role::Owner
        && owner_count(&mut tx, organization_id).await? <= 1
    {
        return Err(MemberError::LastOwner);
    }
    if role == Role::Owner && current != Role::Owner {
        // The owner limit of the user, as in `orgs::create` (the same lock).
        sqlx::query!(
            "SELECT id FROM users WHERE id = $1 FOR NO KEY UPDATE",
            user_id
        )
        .fetch_one(&mut *tx)
        .await?;
        let owned = sqlx::query_scalar!(
            "SELECT count(*) AS \"count!\" FROM memberships WHERE user_id = $1 AND role = 'owner'",
            user_id
        )
        .fetch_one(&mut *tx)
        .await?;
        if owned >= crate::orgs::MAX_OWNED_ORGANIZATIONS {
            return Err(MemberError::TooManyOwned);
        }
    }
    sqlx::query!(
        "UPDATE memberships SET role = $3 WHERE organization_id = $1 AND user_id = $2",
        organization_id,
        user_id,
        role.as_str(),
    )
    .execute(&mut *tx)
    .await?;
    if !role.can_invite() {
        revoke_invitations_of(&mut tx, organization_id, user_id).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// Remove the pending invitations that a user made: a user who can no
/// longer invite cannot give a role through an old invitation.
async fn revoke_invitations_of(
    connection: &mut PgConnection,
    organization_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM invitations
         WHERE organization_id = $1 AND invited_by = $2 AND accepted_at IS NULL",
        organization_id,
        user_id,
    )
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Remove a member: a user who leaves (`actor_id == user_id`), or an owner
/// who removes another member. The last owner cannot go.
pub async fn remove(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    user_id: i64,
) -> Result<(), MemberError> {
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if actor_id != user_id
        && !role_of(&mut tx, organization_id, actor_id)
            .await?
            .is_some_and(Role::can_manage_members)
    {
        return Err(MemberError::Forbidden);
    }
    let current = role_of(&mut tx, organization_id, user_id)
        .await?
        .ok_or(MemberError::NotMember)?;
    if current == Role::Owner && owner_count(&mut tx, organization_id).await? <= 1 {
        return Err(MemberError::LastOwner);
    }
    sqlx::query!(
        "DELETE FROM memberships WHERE organization_id = $1 AND user_id = $2",
        organization_id,
        user_id,
    )
    .execute(&mut *tx)
    .await?;
    revoke_invitations_of(&mut tx, organization_id, user_id).await?;
    tx.commit().await?;
    Ok(())
}

/// Invite an email address with a role (admin or member). Give the token
/// for the link (show it one time). A new invitation for the same email
/// replaces a pending one.
pub async fn invite(
    pool: &PgPool,
    organization_id: i64,
    invited_by: i64,
    email: &str,
    role: &str,
) -> Result<String, InviteError> {
    let email = check_email(email)?;
    let role = match Role::parse(role) {
        Some(role @ (Role::Admin | Role::Member)) => role,
        _ => return Err(InviteError::BadRole),
    };
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if !role_of(&mut tx, organization_id, invited_by)
        .await?
        .is_some_and(Role::can_invite)
    {
        return Err(InviteError::Forbidden);
    }
    let member = sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM memberships m JOIN users u ON u.id = m.user_id
                        WHERE m.organization_id = $1 AND u.email = $2) AS \"exists!\"",
        organization_id,
        email,
    )
    .fetch_one(&mut *tx)
    .await?;
    if member {
        return Err(InviteError::AlreadyMember);
    }
    // Remove the pending invitation for this email (it is replaced), the
    // invitations that ended, and the invitations used more than 30 days ago.
    sqlx::query!(
        "DELETE FROM invitations
         WHERE organization_id = $1
           AND ((accepted_at IS NULL AND (email = $2 OR expires_at <= clock_timestamp()))
                OR accepted_at <= clock_timestamp() - interval '30 days')",
        organization_id,
        email,
    )
    .execute(&mut *tx)
    .await?;
    let pending = sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM invitations
         WHERE organization_id = $1 AND accepted_at IS NULL",
        organization_id
    )
    .fetch_one(&mut *tx)
    .await?;
    if pending >= MAX_PENDING_INVITATIONS {
        return Err(InviteError::TooMany);
    }
    let token = random_base32(INVITATION_TOKEN_CHARS);
    sqlx::query!(
        "INSERT INTO invitations (organization_id, email, role, token_hash, invited_by, expires_at)
         VALUES ($1, $2, $3, $4, $5, clock_timestamp() + $6::int * interval '1 day')",
        organization_id,
        email,
        role.as_str(),
        token_hash(&token),
        invited_by,
        INVITATION_DAYS,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(token)
}

/// Revoke a pending invitation. Return false when it does not exist.
pub async fn revoke_invitation(
    pool: &PgPool,
    organization_id: i64,
    invitation_id: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query!(
        "DELETE FROM invitations WHERE organization_id = $1 AND id = $2 AND accepted_at IS NULL",
        organization_id,
        invitation_id,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// A valid invitation, as the accept page shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invitation {
    pub id: i64,
    pub organization_id: i64,
    pub organization_name: String,
    pub organization_slug: String,
    pub email: String,
    pub role: Role,
}

/// The invitation of a token, if it is pending and has not ended.
pub async fn find_invitation(
    pool: &PgPool,
    token: &str,
) -> Result<Option<Invitation>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT i.id, i.organization_id, o.name, o.slug, i.email, i.role
         FROM invitations i JOIN organizations o ON o.id = i.organization_id
         WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > clock_timestamp()",
        token_hash(token),
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.and_then(|row| {
        Some(Invitation {
            id: row.id,
            organization_id: row.organization_id,
            organization_name: row.name,
            organization_slug: row.slug,
            email: row.email,
            role: Role::parse(&row.role)?,
        })
    }))
}

/// Lock the organization of an invitation, then the invitation, if it is
/// pending and has not ended. The organization comes first, as in `invite`:
/// an invite and an accept at the same time cannot deadlock, and an invite
/// sees the new membership.
async fn lock_invitation(
    connection: &mut PgConnection,
    token: &str,
) -> Result<Option<(i64, i64, String, String)>, sqlx::Error> {
    let organization_id = sqlx::query_scalar!(
        "SELECT organization_id FROM invitations WHERE token_hash = $1",
        token_hash(token),
    )
    .fetch_optional(&mut *connection)
    .await?;
    let Some(organization_id) = organization_id else {
        return Ok(None);
    };
    lock_organization(connection, organization_id).await?;
    let row = sqlx::query!(
        "SELECT i.id, i.organization_id, i.email, i.role FROM invitations i
         WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > clock_timestamp()
         FOR UPDATE",
        token_hash(token),
    )
    .fetch_optional(&mut *connection)
    .await?;
    Ok(row.map(|row| (row.id, row.organization_id, row.email, row.role)))
}

/// Mark an invitation as used and add the membership (no change for a user
/// who is a member).
async fn join(
    connection: &mut PgConnection,
    invitation_id: i64,
    organization_id: i64,
    user_id: i64,
    role: &str,
) -> Result<(), AcceptError> {
    let added = sqlx::query!(
        "INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, $3)
         ON CONFLICT (organization_id, user_id) DO NOTHING",
        organization_id,
        user_id,
        role,
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    // A member keeps the role: the invitation stays unused, so an admin can
    // revoke it or change the role on the members page.
    if added == 0 {
        return Err(AcceptError::AlreadyMember);
    }
    sqlx::query!(
        "UPDATE invitations SET accepted_at = clock_timestamp() WHERE id = $1",
        invitation_id
    )
    .execute(&mut *connection)
    .await?;
    Ok(())
}

/// Accept an invitation as a user with a session. The email of the user must
/// be the email of the invitation. Give the slug of the organization.
pub async fn accept(pool: &PgPool, token: &str, user: &User) -> Result<Accepted, AcceptError> {
    let mut tx = pool.begin().await?;
    let (id, organization_id, email, role) = lock_invitation(&mut tx, token)
        .await?
        .ok_or(AcceptError::NotValid)?;
    if email != user.email {
        return Err(AcceptError::OtherEmail);
    }
    join(&mut tx, id, organization_id, user.id, &role).await?;
    let slug = sqlx::query_scalar!(
        "SELECT slug FROM organizations WHERE id = $1",
        organization_id
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Accepted {
        organization_id,
        slug,
    })
}

/// The organization that a user joined with an invitation.
#[derive(Debug)]
pub struct Accepted {
    pub organization_id: i64,
    pub slug: String,
}

/// The fields of the sign-up with an invitation. The email comes from the
/// invitation.
#[derive(Clone, Debug)]
pub struct InvitedSignup {
    pub name: String,
    pub password: String,
    pub language: String,
}

/// Create a user from an invitation (also on an invite-only install), add
/// the membership and open a session. Give the slug and the session token.
pub async fn sign_up_invited(
    pool: &PgPool,
    token: &str,
    input: &InvitedSignup,
) -> Result<InvitedSignedUp, AcceptError> {
    let name = check_name(&input.name, InputError::Name)?;
    check_password(&input.password)?;
    let language = check_language(&input.language)?;
    // Check the invitation before the hash, so that a bad token costs no
    // Argon2 work.
    if find_invitation(pool, token).await?.is_none() {
        return Err(AcceptError::NotValid);
    }
    let password_hash = hash_password(input.password.clone())
        .await
        .map_err(AcceptError::Hash)?;
    let mut tx = pool.begin().await?;
    let (id, organization_id, email, role) = lock_invitation(&mut tx, token)
        .await?
        .ok_or(AcceptError::NotValid)?;
    let user_id = sqlx::query_scalar!(
        "INSERT INTO users (email, name, password_hash, language) VALUES ($1, $2, $3, $4)
         ON CONFLICT (email) DO NOTHING
         RETURNING id",
        email,
        name,
        password_hash,
        language,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AcceptError::EmailTaken)?;
    join(&mut tx, id, organization_id, user_id, &role).await?;
    let slug = sqlx::query_scalar!(
        "SELECT slug FROM organizations WHERE id = $1",
        organization_id
    )
    .fetch_one(&mut *tx)
    .await?;
    let session = users::insert_session(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(InvitedSignedUp {
        user_id,
        organization_id,
        slug,
        token: session,
    })
}

/// The result of a sign-up from an invitation.
#[derive(Debug)]
pub struct InvitedSignedUp {
    pub user_id: i64,
    pub organization_id: i64,
    /// The slug of the organization of the invitation.
    pub slug: String,
    /// The token of the new session.
    pub token: String,
}

/// A user, for the confirmation of a deletion by the operator: the
/// organizations (slug and role) of the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSummary {
    pub id: i64,
    pub email: String,
    pub organizations: Vec<(String, String)>,
}

/// The user with the email address `email` (any capitalization).
pub async fn find_user(pool: &PgPool, email: &str) -> Result<Option<UserSummary>, sqlx::Error> {
    let email = email.trim().to_lowercase();
    let Some(user) = sqlx::query!("SELECT id, email FROM users WHERE email = $1", email)
        .fetch_optional(pool)
        .await?
    else {
        return Ok(None);
    };
    let organizations = sqlx::query!(
        "SELECT o.slug, m.role FROM memberships m
         JOIN organizations o ON o.id = m.organization_id
         WHERE m.user_id = $1 ORDER BY o.slug",
        user.id
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(|row| (row.slug, row.role))
    .collect();
    Ok(Some(UserSummary {
        id: user.id,
        email: user.email,
        organizations,
    }))
}

/// A failed deletion of a user by the operator.
#[derive(Debug, thiserror::Error)]
pub enum DeleteUserError {
    /// The user is the last owner of these organizations (their slugs).
    #[error("the user is the last owner of the organizations {}", .0.join(", "))]
    LastOwner(Vec<String>),
    #[error("the user does not exist")]
    NoUser,
    /// The organizations of the user changed during the deletion.
    #[error("the organizations of the user changed: run the command again")]
    Changed,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Delete a user, for a deletion on request of the operator
/// (`cronchk delete-user`; LGPD, GDPR): the user row, the sessions and the
/// memberships (`ON DELETE CASCADE`). The open invitations that the user made,
/// and each invitation to the address of the user, go too; the other rows (API keys, invitations) keep
/// no link to the user (`ON DELETE SET NULL`). The deletion refuses a user
/// who is the last owner of an organization, also of an organization with no
/// other member: the operator deletes the organization first, or the owner
/// gives the role to another member.
///
/// Lock order: the organization rows of the user in id order (as each member
/// change), then the user row. A membership that a join adds after the first
/// read gives `Changed`.
pub async fn delete_user(pool: &PgPool, user_id: i64) -> Result<(), DeleteUserError> {
    let mut tx = pool.begin().await?;
    let organizations = sqlx::query_scalar!(
        "SELECT organization_id FROM memberships WHERE user_id = $1 ORDER BY organization_id",
        user_id
    )
    .fetch_all(&mut *tx)
    .await?;
    for organization_id in &organizations {
        // As `lock_organization`, but an organization that an operator
        // deleted after the first read gives `Changed`, not an error.
        let locked = sqlx::query_scalar!(
            "SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE",
            organization_id
        )
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            return Err(DeleteUserError::Changed);
        }
    }
    // Each invitation to the address of the user, open or accepted, in each
    // organization: the address is personal data. Before the user lock: an
    // accept of such an invitation that is in progress completes first, and
    // its new membership then gives `Changed` below. An invitation that an
    // organization sends during the deletion stays: an admin can invite any
    // address, and that invitation is a new act.
    sqlx::query!(
        "DELETE FROM invitations WHERE email = (SELECT email FROM users WHERE id = $1)",
        user_id
    )
    .execute(&mut *tx)
    .await?;
    let exists = sqlx::query_scalar!("SELECT id FROM users WHERE id = $1 FOR UPDATE", user_id)
        .fetch_optional(&mut *tx)
        .await?;
    if exists.is_none() {
        return Err(DeleteUserError::NoUser);
    }
    let memberships = sqlx::query!(
        "SELECT m.organization_id, m.role, o.slug FROM memberships m
         JOIN organizations o ON o.id = m.organization_id
         WHERE m.user_id = $1 ORDER BY m.organization_id",
        user_id
    )
    .fetch_all(&mut *tx)
    .await?;
    if memberships
        .iter()
        .map(|row| row.organization_id)
        .ne(organizations.iter().copied())
    {
        return Err(DeleteUserError::Changed);
    }
    let mut last_owner = Vec::new();
    for row in &memberships {
        if row.role == Role::Owner.as_str() && owner_count(&mut tx, row.organization_id).await? <= 1
        {
            last_owner.push(row.slug.clone());
        }
    }
    if !last_owner.is_empty() {
        last_owner.sort();
        return Err(DeleteUserError::LastOwner(last_owner));
    }
    for organization_id in &organizations {
        revoke_invitations_of(&mut tx, *organization_id, user_id).await?;
    }
    sqlx::query!("DELETE FROM users WHERE id = $1", user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(
        target: "security",
        event = "user_deleted",
        user_id,
        "the operator deleted a user"
    );
    Ok(())
}
