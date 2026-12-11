//! The API keys of an organization: create, list and revoke.
//!
//! The database keeps only the SHA-256 hash of a key and its first
//! characters. The webapp shows the full key one time, after the create.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

use crate::keys::{KeyCache, generate_key};
use crate::orgs::{Role, lock_organization, role_of};

/// The most active (not revoked) keys of one organization.
pub const MAX_ACTIVE_KEYS: i64 = 100;

/// The most keys on the keys page (the active keys first).
pub const MAX_LISTED_KEYS: i64 = 200;

/// The most characters in a key name.
pub const MAX_KEY_NAME_CHARS: usize = 60;

/// A key in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKey {
    pub id: i64,
    pub name: String,
    /// The first characters of the key.
    pub prefix: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// A failed create.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    #[error("the name is empty or too long")]
    Name,
    #[error("the organization has the maximum number of active keys")]
    TooMany,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The keys of an organization: the active keys first, then the newest.
pub async fn list(pool: &PgPool, organization_id: i64) -> Result<Vec<ApiKey>, sqlx::Error> {
    sqlx::query_as!(
        ApiKey,
        "SELECT id, name, prefix, created_at, last_used_at, revoked_at FROM api_keys
         WHERE organization_id = $1
         ORDER BY revoked_at IS NOT NULL, created_at DESC, id DESC
         LIMIT $2",
        organization_id,
        MAX_LISTED_KEYS,
    )
    .fetch_all(pool)
    .await
}

/// Create a key. Give the full key (show it one time).
pub async fn create(
    pool: &PgPool,
    organization_id: i64,
    created_by: i64,
    name: &str,
) -> Result<String, KeyError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_KEY_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(KeyError::Name);
    }
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    // The role of the user again, after the lock: a role that changed during
    // the request counts.
    if !role_of(&mut tx, organization_id, created_by)
        .await?
        .is_some_and(Role::can_manage_keys)
    {
        return Err(KeyError::Forbidden);
    }
    let active = sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM api_keys
         WHERE organization_id = $1 AND revoked_at IS NULL",
        organization_id
    )
    .fetch_one(&mut *tx)
    .await?;
    if active >= MAX_ACTIVE_KEYS {
        return Err(KeyError::TooMany);
    }
    let key = generate_key();
    sqlx::query!(
        "INSERT INTO api_keys (organization_id, name, prefix, key_hash, created_by)
         VALUES ($1, $2, $3, $4, $5)",
        organization_id,
        name,
        key.shown,
        key.hash,
        created_by,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(key.key)
}

/// Revoke a key, and forget it in the key cache of this instance. (Other
/// instances forget it when their cache entry ends, in at most 30 seconds.)
/// Return false when the key does not exist or is revoked.
pub async fn revoke(
    pool: &PgPool,
    cache: &KeyCache,
    organization_id: i64,
    key_id: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query!(
        "UPDATE api_keys SET revoked_at = clock_timestamp()
         WHERE organization_id = $1 AND id = $2 AND revoked_at IS NULL",
        organization_id,
        key_id,
    )
    .execute(pool)
    .await?;
    // Forget only a key that this organization revoked now: the id comes from
    // the URL, and a key of another organization must stay in the cache.
    let revoked = result.rows_affected() == 1;
    if revoked {
        cache.forget(key_id);
    }
    Ok(revoked)
}
