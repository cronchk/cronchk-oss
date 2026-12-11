//! Users, passwords and sessions.
//!
//! Passwords use Argon2id (the default parameters of the `argon2` crate) in
//! `spawn_blocking`. A session is a random token in a cookie; the database
//! keeps only the SHA-256 hash of the token. Sessions last 30 days.

use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

use crate::config::Signup;
use crate::i18n::LANGUAGES;
use crate::keys::random_base32;

/// The shortest password.
pub const MIN_PASSWORD_CHARS: usize = 10;

/// The longest password, so that a request cannot make the server hash a
/// very long text.
pub const MAX_PASSWORD_BYTES: usize = 1024;

/// The most characters in a user name and an organization name.
pub const MAX_NAME_CHARS: usize = 80;

/// The most bytes in an email address.
pub const MAX_EMAIL_BYTES: usize = 254;

/// The length of a session: 30 days.
pub const SESSION_DAYS: i32 = 30;

/// The number of random base32 characters in a session token (200 bits).
const SESSION_TOKEN_CHARS: usize = 40;

/// A user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub language: String,
}

/// A problem with the input of a form. The webapp shows a translated text
/// for each problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    #[error("the name is empty or too long")]
    Name,
    #[error("the email address is not valid")]
    Email,
    #[error("the password is too short or too long")]
    Password,
    #[error("the language is not supported")]
    Language,
    #[error("the organization name is empty or too long")]
    OrganizationName,
}

/// A failed sign-up.
#[derive(Debug, thiserror::Error)]
pub enum SignupError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("a user with this email address exists")]
    EmailTaken,
    #[error("sign-up needs an invitation")]
    InviteOnly,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the password hash failed: {0}")]
    Hash(String),
}

/// A failed password change.
#[derive(Debug, thiserror::Error)]
pub enum PasswordChangeError {
    #[error("the current password is not correct")]
    WrongPassword,
    #[error(transparent)]
    Input(#[from] InputError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the password hash failed: {0}")]
    Hash(String),
}

/// A failed password reset by the operator.
#[derive(Debug, thiserror::Error)]
pub enum ResetError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error("no user has this email address")]
    NoUser,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the password hash failed: {0}")]
    Hash(String),
}

/// The fields of the sign-up form.
#[derive(Clone, Debug)]
pub struct SignupInput {
    pub name: String,
    pub email: String,
    pub password: String,
    pub language: String,
    pub organization: String,
}

/// A name with no spaces at its ends, 1 to `MAX_NAME_CHARS` characters, and
/// no control characters.
pub fn check_name(name: &str, error: InputError) -> Result<String, InputError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(error);
    }
    Ok(name.to_string())
}

/// An email address in its normal form (lowercase, no spaces at the ends).
pub fn check_email(email: &str) -> Result<String, InputError> {
    let email = email.trim().to_lowercase();
    let valid = email.len() <= MAX_EMAIL_BYTES
        && !email.chars().any(|c| c.is_whitespace() || c.is_control())
        && email.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !domain.contains('@')
        });
    if valid {
        Ok(email)
    } else {
        Err(InputError::Email)
    }
}

/// A new password: at least `MIN_PASSWORD_CHARS` characters, at most
/// `MAX_PASSWORD_BYTES` bytes.
pub fn check_password(password: &str) -> Result<(), InputError> {
    if password.chars().count() < MIN_PASSWORD_CHARS || password.len() > MAX_PASSWORD_BYTES {
        return Err(InputError::Password);
    }
    Ok(())
}

/// A supported language tag.
pub fn check_language(language: &str) -> Result<String, InputError> {
    LANGUAGES
        .iter()
        .find(|tag| **tag == language)
        .map(|tag| (*tag).to_string())
        .ok_or(InputError::Language)
}

/// The most Argon2 jobs at the same time. Each job uses about 19 MiB and one
/// CPU, so many requests at once cannot use up the memory or the blocking
/// threads. Other requests wait (up to the request time limit).
fn argon2_slots() -> usize {
    std::thread::available_parallelism()
        .map(|cpus| cpus.get())
        .unwrap_or(2)
        .clamp(1, 4)
}

static ARGON2_SLOTS: std::sync::LazyLock<usize> = std::sync::LazyLock::new(argon2_slots);

static ARGON2_JOBS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(*ARGON2_SLOTS)));

/// The Argon2 jobs in progress and the most jobs at the same time, for the
/// metrics (`cronchk_argon2_jobs`).
pub fn argon2_jobs() -> (usize, usize) {
    let max = *ARGON2_SLOTS;
    (max.saturating_sub(ARGON2_JOBS.available_permits()), max)
}

/// Wait for a free Argon2 slot. Move the permit into the blocking job: then a
/// request that stops (a timeout) does not free the slot while its job still
/// runs.
async fn argon2_permit() -> Option<tokio::sync::OwnedSemaphorePermit> {
    ARGON2_JOBS.clone().acquire_owned().await.ok()
}

/// Hash a password with Argon2id, in a blocking thread.
pub async fn hash_password(password: String) -> Result<String, String> {
    let permit = argon2_permit().await;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// Check a password against a stored hash, in a blocking thread.
pub async fn verify_password(password: String, hash: String) -> bool {
    let permit = argon2_permit().await;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
    })
    .await
    .unwrap_or(false)
}

/// A hash of a password that nobody knows. A log-in for an unknown email
/// checks it, so that it takes as long as a log-in for a known email.
static DUMMY_HASH: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

/// The dummy hash. The first call makes it in a blocking thread; `serve`
/// calls this at the start, so that the first log-in is not slower.
pub async fn dummy_hash() -> &'static str {
    DUMMY_HASH
        .get_or_init(|| async {
            hash_password(random_base32(32))
                .await
                .unwrap_or_else(|error| {
                    tracing::error!(error = %error, "cannot make the dummy password hash");
                    String::new()
                })
        })
        .await
}

/// Do the same Argon2 work as a log-in with a known email, for a log-in
/// with an unknown email.
async fn spend_like_a_log_in(password: String) {
    let dummy = dummy_hash().await;
    if dummy.is_empty() {
        // No dummy hash: hash the password, which costs the same.
        let _ = hash_password(password).await;
    } else {
        verify_password(password, dummy.to_string()).await;
    }
}

/// True when the install has one or more users.
pub async fn has_users(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!("SELECT EXISTS (SELECT 1 FROM users) AS \"exists!\"")
        .fetch_one(pool)
        .await
}

/// The fields of a new account other than the password, checked and in
/// their normal form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountFields {
    pub name: String,
    pub email: String,
    pub language: String,
    pub organization: String,
}

/// Check the fields of a new account other than the password.
pub fn check_account(input: &SignupInput) -> Result<AccountFields, InputError> {
    Ok(AccountFields {
        name: check_name(&input.name, InputError::Name)?,
        email: check_email(&input.email)?,
        language: check_language(&input.language)?,
        organization: check_name(&input.organization, InputError::OrganizationName)?,
    })
}

/// Check all the fields of a new account and hash its password.
async fn prepare_account(input: &SignupInput) -> Result<(AccountFields, String), SignupError> {
    let fields = check_account(input)?;
    check_password(&input.password)?;
    let password_hash = hash_password(input.password.clone())
        .await
        .map_err(SignupError::Hash)?;
    Ok((fields, password_hash))
}

/// Insert a user, its first organization and the owner membership. Give the
/// user and the slug of the organization.
async fn insert_account(
    connection: &mut PgConnection,
    fields: AccountFields,
    password_hash: &str,
) -> Result<(User, String), SignupError> {
    let AccountFields {
        name,
        email,
        language,
        organization,
    } = fields;
    let user_id = sqlx::query_scalar!(
        "INSERT INTO users (email, name, password_hash, language) VALUES ($1, $2, $3, $4)
         ON CONFLICT (email) DO NOTHING
         RETURNING id",
        email,
        name,
        password_hash,
        language,
    )
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(SignupError::EmailTaken)?;
    let (organization_id, slug) =
        create_organization(&mut *connection, &organization, &language).await?;
    sqlx::query!(
        "INSERT INTO memberships (organization_id, user_id, role) VALUES ($1, $2, 'owner')",
        organization_id,
        user_id,
    )
    .execute(&mut *connection)
    .await?;
    let user = User {
        id: user_id,
        email,
        name,
        language,
    };
    Ok((user, slug))
}

/// The web sign-up: create a user, the first organization, the owner
/// membership and a session. Only `Signup::Open` accepts it. With
/// `Signup::InviteOnly`, a person needs an invitation, also when the install
/// has no user: the operator makes the first user with `create_user`
/// (`cronchk create-user`).
pub async fn sign_up(
    pool: &PgPool,
    input: &SignupInput,
    mode: Signup,
) -> Result<SignedUp, SignupError> {
    // Refuse a closed sign-up first: before the input checks (the page then
    // shows that sign-up is closed) and before the hash (no Argon2 work).
    if mode == Signup::InviteOnly {
        return Err(SignupError::InviteOnly);
    }
    let (fields, password_hash) = prepare_account(input).await?;
    let mut tx = pool.begin().await?;
    let (user, slug) = insert_account(&mut tx, fields, &password_hash).await?;
    // The session of the new user, in the same transaction: a sign-up never
    // ends with an account and no session.
    let token = insert_session(&mut tx, user.id).await?;
    tx.commit().await?;
    Ok(SignedUp { user, slug, token })
}

/// A new account: the user, the slug of the first organization and the
/// session token.
#[derive(Clone, Debug)]
pub struct SignedUp {
    pub user: User,
    pub slug: String,
    pub token: String,
}

/// Create a user, the first organization and the owner membership, with no
/// session. The `cronchk create-user` command uses this function. It works
/// in both sign-up modes, also when the install has users.
pub async fn create_user(pool: &PgPool, input: &SignupInput) -> Result<CreatedUser, SignupError> {
    let (fields, password_hash) = prepare_account(input).await?;
    let mut tx = pool.begin().await?;
    let (user, slug) = insert_account(&mut tx, fields, &password_hash).await?;
    tx.commit().await?;
    Ok(CreatedUser { user, slug })
}

/// A user from `create_user`, and the slug of its first organization.
#[derive(Clone, Debug)]
pub struct CreatedUser {
    pub user: User,
    pub slug: String,
}

/// Create an organization with a free slug made from its name. Return its id
/// and slug.
pub async fn create_organization(
    connection: &mut PgConnection,
    name: &str,
    language: &str,
) -> Result<(i64, String), sqlx::Error> {
    let base = slug_base(name);
    for number in 1..=MAX_SLUG_NUMBER {
        let slug = slug_with_number(&base, number);
        let id = sqlx::query_scalar!(
            "INSERT INTO organizations (slug, name, language) VALUES ($1, $2, $3)
             ON CONFLICT (slug) DO NOTHING
             RETURNING id",
            slug,
            name,
            language,
        )
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(id) = id {
            return Ok((id, slug));
        }
    }
    // Many organizations with one name: add a random part. A random slug can
    // be in use too (by chance, or by a name such as "Acme k3jx7q"): try again.
    for _ in 0..RANDOM_SLUG_TRIES {
        let slug = format!("{base}-{}", random_base32(6).to_lowercase());
        let id = sqlx::query_scalar!(
            "INSERT INTO organizations (slug, name, language) VALUES ($1, $2, $3)
             ON CONFLICT (slug) DO NOTHING
             RETURNING id",
            slug,
            name,
            language,
        )
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(id) = id {
            return Ok((id, slug));
        }
    }
    // Not a protocol error, but sqlx has no better kind: log the real cause.
    // The log never has an organization name (user text).
    tracing::error!("no free organization slug after the random tries");
    Err(sqlx::Error::Protocol(
        "no free organization slug after the random tries".to_string(),
    ))
}

/// The tries with a random slug.
const RANDOM_SLUG_TRIES: u32 = 5;

/// The highest number that a slug gets at its end (`acme-20`). After it, a
/// slug gets a random part, so that a create makes few tries.
const MAX_SLUG_NUMBER: u32 = 20;

/// The slug of a name: lowercase ASCII letters and digits, with single
/// hyphens between the words. Letters with accents lose their accents.
/// A name with no letters or digits gives `org`.
pub fn slug_base(name: &str) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(fold_accent) {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug: String = slug.chars().take(32).collect();
    let slug = slug.trim_end_matches('-').to_string();
    if slug.is_empty() {
        "org".to_string()
    } else {
        slug
    }
}

/// The slug with a number at the end (no number for 1).
fn slug_with_number(base: &str, number: u32) -> String {
    if number == 1 {
        base.to_string()
    } else {
        format!("{base}-{number}")
    }
}

/// A letter with an accent as its letter with no accent (common Latin
/// letters only).
fn fold_accent(c: char) -> Vec<char> {
    let folded = match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => "a",
        'Á' | 'À' | 'Â' | 'Ã' | 'Ä' | 'Å' => "A",
        'é' | 'è' | 'ê' | 'ë' => "e",
        'É' | 'È' | 'Ê' | 'Ë' => "E",
        'í' | 'ì' | 'î' | 'ï' => "i",
        'Í' | 'Ì' | 'Î' | 'Ï' => "I",
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' => "o",
        'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => "O",
        'ú' | 'ù' | 'û' | 'ü' => "u",
        'Ú' | 'Ù' | 'Û' | 'Ü' => "U",
        'ç' => "c",
        'Ç' => "C",
        'ñ' => "n",
        'Ñ' => "N",
        _ => return vec![c],
    };
    folded.chars().collect()
}

/// The user with this email and password, or `None`. An unknown email takes
/// as long as a wrong password.
pub async fn authenticate(
    pool: &PgPool,
    email: &str,
    password: &str,
) -> Result<Option<Authenticated>, sqlx::Error> {
    let email = email.trim().to_lowercase();
    let row = sqlx::query!(
        "SELECT id, email, name, language, password_hash FROM users WHERE email = $1",
        email
    )
    .fetch_optional(pool)
    .await?;
    let password = password.to_string();
    let Some(row) = row else {
        spend_like_a_log_in(password).await;
        return Ok(None);
    };
    if !verify_password(password, row.password_hash.clone()).await {
        return Ok(None);
    }
    Ok(Some(Authenticated {
        user: User {
            id: row.id,
            email: row.email,
            name: row.name,
            language: row.language,
        },
        password_hash: row.password_hash,
    }))
}

/// A user whose password is checked, with the hash that the check used.
#[derive(Clone, Debug)]
pub struct Authenticated {
    pub user: User,
    pub password_hash: String,
}

/// Open a session after a log-in, only while the password hash is still the
/// one that the log-in checked. The row lock (`FOR SHARE`) and the lock of a
/// password change (`UPDATE`) wait for each other: a log-in at the same time
/// as a password change cannot keep a session after the change. Return
/// `None` when the password changed.
pub async fn create_login_session(
    pool: &PgPool,
    login: &Authenticated,
) -> Result<Option<String>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current = sqlx::query_scalar!(
        "SELECT id FROM users WHERE id = $1 AND password_hash = $2 FOR SHARE",
        login.user.id,
        login.password_hash,
    )
    .fetch_optional(&mut *tx)
    .await?;
    if current.is_none() {
        return Ok(None);
    }
    let token = insert_session(&mut tx, login.user.id).await?;
    tx.commit().await?;
    Ok(Some(token))
}

/// The SHA-256 hash of a session token.
pub fn token_hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Open a session for a user and give its token (for the cookie). Remove
/// all the sessions that ended (of all users).
pub async fn create_session(pool: &PgPool, user_id: i64) -> Result<String, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let token = insert_session(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(token)
}

/// Insert a new session and remove all the sessions that ended.
pub(crate) async fn insert_session(
    connection: &mut PgConnection,
    user_id: i64,
) -> Result<String, sqlx::Error> {
    let token = random_base32(SESSION_TOKEN_CHARS);
    sqlx::query!("DELETE FROM sessions WHERE expires_at <= clock_timestamp()")
        .execute(&mut *connection)
        .await?;
    sqlx::query!(
        "INSERT INTO sessions (token_hash, user_id, expires_at)
         VALUES ($1, $2, clock_timestamp() + $3::int * interval '1 day')",
        token_hash(&token),
        user_id,
        SESSION_DAYS,
    )
    .execute(&mut *connection)
    .await?;
    Ok(token)
}

/// The user of a session token that has not ended.
pub async fn session_user(pool: &PgPool, token: &str) -> Result<Option<User>, sqlx::Error> {
    let row = sqlx::query!(
        "SELECT u.id, u.email, u.name, u.language
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1 AND s.expires_at > clock_timestamp()",
        token_hash(token),
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| User {
        id: row.id,
        email: row.email,
        name: row.name,
        language: row.language,
    }))
}

/// Close a session.
pub async fn delete_session(pool: &PgPool, token: &str) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "DELETE FROM sessions WHERE token_hash = $1",
        token_hash(token)
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Change the name and the language of a user.
pub async fn update_profile(
    pool: &PgPool,
    user_id: i64,
    name: &str,
    language: &str,
) -> Result<(), ProfileError> {
    let name = check_name(name, InputError::Name)?;
    let language = check_language(language)?;
    sqlx::query!(
        "UPDATE users SET name = $2, language = $3 WHERE id = $1",
        user_id,
        name,
        language,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// A failed profile change.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error(transparent)]
    Input(#[from] InputError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Change the password of a user. The current password must be correct.
/// Close all the sessions of the user, so that a stolen session token stops
/// working, and give the token of a new session for this browser.
pub async fn change_password(
    pool: &PgPool,
    user_id: i64,
    current: &str,
    new: &str,
) -> Result<String, PasswordChangeError> {
    check_password(new)?;
    if current.len() > MAX_PASSWORD_BYTES {
        return Err(PasswordChangeError::WrongPassword);
    }
    let stored = sqlx::query_scalar!("SELECT password_hash FROM users WHERE id = $1", user_id)
        .fetch_one(pool)
        .await?;
    if !verify_password(current.to_string(), stored.clone()).await {
        return Err(PasswordChangeError::WrongPassword);
    }
    let new_hash = hash_password(new.to_string())
        .await
        .map_err(PasswordChangeError::Hash)?;
    // Change the hash only if it is still the one that the check used: of two
    // changes at the same time, the second finds another hash and fails.
    let mut tx = pool.begin().await?;
    let changed = sqlx::query!(
        "UPDATE users SET password_hash = $3 WHERE id = $1 AND password_hash = $2",
        user_id,
        stored,
        new_hash
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(PasswordChangeError::WrongPassword);
    }
    sqlx::query!("DELETE FROM sessions WHERE user_id = $1", user_id)
        .execute(&mut *tx)
        .await?;
    // The new session of this browser, in the same transaction.
    let token = insert_session(&mut tx, user_id).await?;
    tx.commit().await?;
    Ok(token)
}

/// Set a new password for the user with the email address `email`, for the
/// operator (`cronchk reset-password`), with the password rules of the
/// sign-up. Close all the sessions of the user. Give the id of the user.
pub async fn reset_password(pool: &PgPool, email: &str, password: &str) -> Result<i64, ResetError> {
    let email = check_email(email)?;
    check_password(password)?;
    let hash = hash_password(password.to_string())
        .await
        .map_err(ResetError::Hash)?;
    let mut tx = pool.begin().await?;
    let user_id = sqlx::query_scalar!(
        "SELECT id FROM users WHERE email = $1 FOR NO KEY UPDATE",
        email
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ResetError::NoUser)?;
    sqlx::query!(
        "UPDATE users SET password_hash = $2 WHERE id = $1",
        user_id,
        hash
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!("DELETE FROM sessions WHERE user_id = $1", user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(
        target: "security",
        event = "password_reset_by_operator",
        user_id,
        "the operator set a new password; the sessions of the user are closed"
    );
    Ok(user_id)
}

/// The organizations of a user: id, slug, name and role, in name order.
pub async fn organizations(
    pool: &PgPool,
    user_id: i64,
) -> Result<Vec<(i64, String, String, String)>, sqlx::Error> {
    let rows = sqlx::query!(
        "SELECT o.id, o.slug, o.name, m.role
         FROM memberships m JOIN organizations o ON o.id = m.organization_id
         WHERE m.user_id = $1
         ORDER BY lower(o.name), o.id",
        user_id
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.id, row.slug, row.name, row.role))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slug_base("Acme Corp"), "acme-corp");
        assert_eq!(slug_base("  Ação & Cia.  "), "acao-cia");
        assert_eq!(slug_base("---"), "org");
        assert_eq!(slug_base("日本"), "org");
        assert_eq!(slug_base(&"a".repeat(60)), "a".repeat(32));
        assert_eq!(
            slug_base("abc def ghi jkl mno pqr stu vwx yz"),
            "abc-def-ghi-jkl-mno-pqr-stu-vwx"
        );
        assert_eq!(slug_with_number("acme", 2), "acme-2");
    }

    #[test]
    fn emails() {
        assert_eq!(
            check_email(" Ops@Example.COM "),
            Ok("ops@example.com".into())
        );
        for bad in [
            "",
            "ops",
            "ops@",
            "@example.com",
            "ops@example",
            "o ps@example.com",
            "a@b@c.com",
            "ops@.com",
        ] {
            assert_eq!(check_email(bad), Err(InputError::Email), "{bad}");
        }
    }

    #[test]
    fn passwords() {
        assert!(check_password("0123456789").is_ok());
        assert!(check_password("012345678").is_err());
        assert!(check_password(&"x".repeat(1025)).is_err());
        // Characters, not bytes, count for the minimum.
        assert!(check_password("áéíóúáéíóú").is_ok());
    }

    #[test]
    fn names() {
        assert_eq!(check_name("  Ana  ", InputError::Name), Ok("Ana".into()));
        assert!(check_name("", InputError::Name).is_err());
        assert!(check_name("a\nb", InputError::Name).is_err());
        assert!(check_name(&"a".repeat(81), InputError::Name).is_err());
    }

    #[tokio::test]
    async fn a_hash_verifies_only_its_password() {
        let hash = hash_password("correct horse".into()).await.expect("hash");
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password("correct horse".into(), hash.clone()).await);
        assert!(!verify_password("wrong horse".into(), hash).await);
        assert!(!verify_password("x".into(), "not a hash".into()).await);
    }
}
