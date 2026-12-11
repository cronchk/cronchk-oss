//! Organizations, memberships and roles.
//!
//! The roles table is in PLAN.md ("Roles"). Each organization page gets the
//! membership of the user first (`membership`), and each action checks the
//! role with one of the `can_` methods.

use sqlx::{PgConnection, PgPool};

use crate::users::{InputError, check_language, check_name, create_organization};

/// The role of a member in an organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Member,
    Admin,
    Owner,
}

impl Role {
    /// The role of a name in the database.
    pub fn parse(name: &str) -> Option<Role> {
        match name {
            "member" => Some(Role::Member),
            "admin" => Some(Role::Admin),
            "owner" => Some(Role::Owner),
            _ => None,
        }
    }

    /// The name in the database.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Member => "member",
            Role::Admin => "admin",
            Role::Owner => "owner",
        }
    }

    /// Change job settings, pause, resume, delete jobs, remove runs.
    pub fn can_manage_jobs(self) -> bool {
        self >= Role::Admin
    }

    /// Create, change, delete and test channels; change routing.
    pub fn can_manage_channels(self) -> bool {
        self >= Role::Admin
    }

    /// See, create and revoke API keys.
    pub fn can_manage_keys(self) -> bool {
        self >= Role::Admin
    }

    /// Invite members and revoke invitations.
    pub fn can_invite(self) -> bool {
        self >= Role::Admin
    }

    /// Change roles and remove other members.
    pub fn can_manage_members(self) -> bool {
        self == Role::Owner
    }

    /// Change organization settings.
    pub fn can_change_settings(self) -> bool {
        self == Role::Owner
    }
}

/// The membership of a user in an organization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Membership {
    pub organization_id: i64,
    pub slug: String,
    pub name: String,
    /// The language of the alerts of the organization.
    pub language: String,
    pub role: Role,
}

/// The membership of a user in the organization with this slug. An unknown
/// slug and an organization of which the user is not a member both give
/// `None`, so a page cannot tell them apart.
pub async fn membership(
    pool: &PgPool,
    user_id: i64,
    slug: &str,
) -> Result<Option<Membership>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT o.id, o.slug, o.name, o.language, m.role
         FROM organizations o JOIN memberships m ON m.organization_id = o.id
         WHERE o.slug = $1 AND m.user_id = $2",
        slug,
        user_id,
    )
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(role) = Role::parse(&row.role) else {
        // The CHECK constraint allows a role that the code does not know.
        tracing::error!(role = %row.role, "a membership has an unknown role");
        return Ok(None);
    };
    Ok(Some(Membership {
        organization_id: row.id,
        slug: row.slug,
        name: row.name,
        language: row.language,
        role,
    }))
}

/// Lock the organization row: the first step of each change to the members,
/// the channels or the settings of an organization. `NO KEY UPDATE` puts
/// these changes in sequence, but does not block the inserts that refer to
/// the organization (pings, alerts).
pub(crate) async fn lock_organization(
    connection: &mut PgConnection,
    organization_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE",
        organization_id
    )
    .fetch_one(&mut *connection)
    .await?;
    Ok(())
}

/// The role of a member, read in the transaction. After `lock_organization`,
/// this is the current role: a role that changed during the request counts.
pub(crate) async fn role_of(
    connection: &mut PgConnection,
    organization_id: i64,
    user_id: i64,
) -> Result<Option<Role>, sqlx::Error> {
    let role = sqlx::query_scalar!(
        "SELECT role FROM memberships WHERE organization_id = $1 AND user_id = $2",
        organization_id,
        user_id
    )
    .fetch_optional(&mut *connection)
    .await?;
    Ok(role.as_deref().and_then(Role::parse))
}

/// The most organizations that one user can own.
pub const MAX_OWNED_ORGANIZATIONS: i64 = 20;

/// A failed organization create.
#[derive(Debug, thiserror::Error)]
pub enum CreateError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("the user owns the maximum number of organizations")]
    TooMany,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Check the input of a create: the name and the alert language. The one
/// check for the form and for `create`.
pub fn check_input(name: &str, language: &str) -> Result<(String, String), InputError> {
    Ok((
        check_name(name, InputError::OrganizationName)?,
        check_language(language)?,
    ))
}

/// The number of organizations that a user owns.
pub async fn owned_count(pool: &PgPool, user_id: i64) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM memberships WHERE user_id = $1 AND role = 'owner'",
        user_id
    )
    .fetch_one(pool)
    .await
}

/// Create an organization with the user as its owner. Return the slug.
pub async fn create(
    pool: &PgPool,
    user_id: i64,
    name: &str,
    language: &str,
) -> Result<String, CreateError> {
    let (name, language) = check_input(name, language)?;
    let mut tx = pool.begin().await?;
    // Lock the user row, so that two creates at the same time count right.
    // `NO KEY UPDATE`: two creates wait for each other, but inserts that
    // refer to the user (sessions) do not wait.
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
    if owned >= MAX_OWNED_ORGANIZATIONS {
        return Err(CreateError::TooMany);
    }
    let (organization_id, slug) = create_organization(&mut tx, &name, &language).await?;
    sqlx::query!(
        "INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, 'owner')",
        organization_id,
        user_id,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(slug)
}

/// A failed settings change.
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    #[error(transparent)]
    Input(#[from] InputError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Change the name and the alert language of an organization (by an owner,
/// `actor_id`). Give the checked name and language.
pub async fn change_settings(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    name: &str,
    language: &str,
) -> Result<(String, String), SettingsError> {
    let (name, language) = check_input(name, language)?;
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if !role_of(&mut tx, organization_id, actor_id)
        .await?
        .is_some_and(Role::can_change_settings)
    {
        return Err(SettingsError::Forbidden);
    }
    sqlx::query!(
        "UPDATE organizations SET name = $2, language = $3 WHERE id = $1",
        organization_id,
        name,
        language,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((name, language))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roles_table() {
        // Member, admin, owner (PLAN.md, "Roles").
        // The name of the action, the check, and the answer for member,
        // admin and owner.
        type Row = (&'static str, fn(Role) -> bool, [bool; 3]);
        let rows: [Row; 6] = [
            ("jobs", Role::can_manage_jobs, [false, true, true]),
            ("channels", Role::can_manage_channels, [false, true, true]),
            ("keys", Role::can_manage_keys, [false, true, true]),
            ("invite", Role::can_invite, [false, true, true]),
            ("members", Role::can_manage_members, [false, false, true]),
            ("settings", Role::can_change_settings, [false, false, true]),
        ];
        for (name, check, expected) in rows {
            for (role, allowed) in [Role::Member, Role::Admin, Role::Owner]
                .into_iter()
                .zip(expected)
            {
                assert_eq!(check(role), allowed, "{name} for {role:?}");
            }
        }
        assert_eq!(Role::parse("admin"), Some(Role::Admin));
        assert_eq!(Role::parse("root"), None);
        assert_eq!(Role::Owner.as_str(), "owner");
    }
}

/// An organization, for the confirmation of a deletion by the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrganizationSummary {
    pub id: i64,
    pub name: String,
    pub jobs: i64,
    pub members: i64,
}

/// The organization with the slug `slug`, with the numbers of its jobs and
/// members.
pub async fn find_by_slug(
    pool: &PgPool,
    slug: &str,
) -> Result<Option<OrganizationSummary>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT o.id, o.name,
                  (SELECT count(*) FROM jobs j WHERE j.organization_id = o.id) AS "jobs!",
                  (SELECT count(*) FROM memberships m WHERE m.organization_id = o.id) AS "members!"
           FROM organizations o WHERE o.slug = $1"#,
        slug
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| OrganizationSummary {
        id: row.id,
        name: row.name,
        jobs: row.jobs,
        members: row.members,
    }))
}

/// Delete an organization and all its rows, for a deletion on request of
/// the operator (`cronchk delete-organization`; LGPD, GDPR). Each table of an
/// organization refers to it with `ON DELETE CASCADE`: jobs (with their runs
/// and job channels), channels, alerts (with their deliveries), API keys,
/// members, invitations and receiver confirmations. False when the
/// organization does not exist.
///
/// Lock order: the job-create lock (no new job comes during the delete), the
/// organization row (`NO KEY UPDATE`: the webapp changes wait, the inserts of
/// pings that refer to it do not), each job row in id order (the pings and
/// the checker cycles in progress complete first), then the deliveries
/// (a dispatcher that records a send locks only its delivery). Then the
/// delete of the organization row cascades to the other rows.
pub async fn delete_organization(pool: &PgPool, organization_id: i64) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    crate::limits::lock(
        &mut tx,
        crate::limits::OrganizationLock::JobCreates,
        organization_id,
    )
    .await?;
    let exists = sqlx::query_scalar!(
        "SELECT id FROM organizations WHERE id = $1 FOR NO KEY UPDATE",
        organization_id
    )
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_none() {
        return Ok(false);
    }
    sqlx::query!(
        "SELECT id FROM jobs WHERE organization_id = $1 ORDER BY id FOR UPDATE",
        organization_id
    )
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query!(
        "DELETE FROM deliveries WHERE organization_id = $1",
        organization_id
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM organizations WHERE id = $1", organization_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(
        target: "security",
        event = "organization_deleted",
        organization_id,
        "the operator deleted an organization and all its data"
    );
    Ok(true)
}
