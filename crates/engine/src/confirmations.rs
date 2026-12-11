//! Receiver confirmations (security F02).
//!
//! With `signup = "open"`, any person can make an organization and add
//! receivers to its channels. An email or WhatsApp receiver then gets the
//! alerts of the organization only after it confirms: the engine sends it a
//! message with a link (email) or a code (WhatsApp). The person who has the
//! email address opens the link and confirms on a public page. The person who
//! has the phone number gives the code to an admin of the organization, who
//! writes it on the channels page. The dispatcher sends nothing to a receiver
//! that did not confirm (`ReceiverPolicy::refusal`).
//!
//! The table `receiver_confirmations` has one row for each organization,
//! provider and receiver (the routing key: an email address in lowercase).
//! A receiver confirms the alerts of one organization, so a confirmation in
//! one organization does not help another organization. The row keeps only
//! the SHA-256 hash of the secret, as sessions and invitations do. A secret
//! works for 7 days. A WhatsApp receiver allows 5 wrong codes in 24 hours,
//! for all its messages and all organizations together: a new message or a
//! new organization gives no new tries.
//!
//! The routing key has an email address in lowercase, so a confirmation is
//! for each capitalization of the address. This is a choice: the delivery
//! routing also treats them as one receiver, and mail servers almost never
//! treat the part before `@` as case-sensitive.
//!
//! The engine sends a confirmation message at once through the provider (as
//! the provider test does), not through the dispatcher: a delivery row would
//! need the secret in clear text, and the alert log is for alerts. Limits:
//! `CONFIRMATIONS_PER_HOUR` messages for each organization and
//! `CONFIRMATIONS_PER_RECEIVER_PER_DAY` for each receiver of the install
//! (the web handlers count them).
//!
//! Locks: a send and a code check lock the organization row first (as a
//! channel change does), then the confirmation rows. A link confirmation
//! changes only its own row.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};
use cronchk_providers::{Catalog, SendError};
use sqlx::PgPool;
use tokio::task::JoinSet;

use crate::alert_text::{ConfirmationInput, ConfirmationSecret, render_confirmation};
use crate::keys::random_base32;
use crate::orgs::{Role, lock_organization, role_of};
use crate::receivers::{ReceiverPolicy, routing_key};
use crate::users::token_hash;

/// The days that a link or a code works.
pub const CONFIRMATION_DAYS: i32 = 7;

/// The wrong WhatsApp codes that a receiver allows in `CODE_ATTEMPT_HOURS`.
/// Then no code of the receiver works until the period ends.
pub const MAX_CODE_ATTEMPTS: i32 = 5;

/// The period of `MAX_CODE_ATTEMPTS`, from the first wrong code.
pub const CODE_ATTEMPT_HOURS: i64 = 24;

/// Confirmation messages each hour for each organization: enough for a new
/// channel of 20 receivers.
pub const CONFIRMATIONS_PER_HOUR: u32 = 20;

/// Confirmation messages each day for each receiver, from all
/// organizations of the install together: a person gets at most this number
/// of unwanted messages each day, also from many organizations.
pub const CONFIRMATIONS_PER_RECEIVER_PER_DAY: u32 = 5;

/// The longest time of one confirmation send.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// The number of random base32 characters in a link token.
const TOKEN_CHARS: usize = 40;

/// The number of digits in a WhatsApp code.
const CODE_DIGITS: usize = 6;

/// True when a text has the form of a link token (the base32 letters `a` to
/// `z` and the digits `2` to `7`).
pub fn is_token_format(token: &str) -> bool {
    token.len() == TOKEN_CHARS
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

/// A random code of `CODE_DIGITS` digits.
fn new_code() -> String {
    // Take only values below the largest multiple of 1,000,000, so that each
    // code has the same chance.
    const LIMIT: u32 = u32::MAX - u32::MAX % 1_000_000;
    loop {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).expect("the operating system gives random bytes");
        let value = u32::from_le_bytes(bytes);
        if value < LIMIT {
            return format!("{:0width$}", value % 1_000_000, width = CODE_DIGITS);
        }
    }
}

/// The confirmation state of a receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// The receiver gets alerts.
    Confirmed,
    /// A message waits for an answer.
    Waiting { sent_at: DateTime<Utc> },
    /// No message waits: none was sent, the send failed, or the secret
    /// ended.
    NotSent,
}

/// The state of each receiver of an organization that has a row, by
/// provider and routing key. A receiver with no row is `NotSent`.
pub async fn statuses(
    pool: &PgPool,
    organization_id: i64,
) -> Result<HashMap<(String, String), Status>, sqlx::Error> {
    let rows = sqlx::query!(
        r#"SELECT provider, receiver, confirmed_at IS NOT NULL AS "confirmed!", sent_at,
                  (token_hash IS NOT NULL AND expires_at > clock_timestamp()) AS "waiting!"
           FROM receiver_confirmations WHERE organization_id = $1"#,
        organization_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let status = match (row.confirmed, row.waiting, row.sent_at) {
                (true, _, _) => Status::Confirmed,
                (false, true, Some(sent_at)) => Status::Waiting { sent_at },
                _ => Status::NotSent,
            };
            ((row.provider, row.receiver), status)
        })
        .collect())
}

/// True when the receiver (in any form of the provider) confirmed the alerts
/// of the organization.
pub async fn is_confirmed(
    pool: &PgPool,
    organization_id: i64,
    provider: &str,
    receiver: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT 1 FROM receiver_confirmations
                          WHERE organization_id = $1 AND provider = $2 AND receiver = $3
                            AND confirmed_at IS NOT NULL) AS "exists!""#,
        organization_id,
        provider,
        routing_key(provider, receiver),
    )
    .fetch_one(pool)
    .await
}

/// A failed confirmation action.
#[derive(Debug, thiserror::Error)]
pub enum ConfirmError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    /// The channel or the receiver is not in the organization, or the
    /// receiver needs no confirmation.
    #[error("the receiver is not in a channel of the organization")]
    NotFound,
    #[error("the code is not correct")]
    WrongCode,
    /// No code waits: it ended, or none was sent.
    #[error("the code does not work any more")]
    Expired,
    /// The receiver had `MAX_CODE_ATTEMPTS` wrong codes in the last
    /// `CODE_ATTEMPT_HOURS`.
    #[error("too many wrong codes")]
    TooManyWrongCodes,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The receivers that get a confirmation message.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// The receivers of a channel that are not confirmed and have no message
    /// that waits (after a create or a change of the channel).
    Channel(i64),
    /// One receiver of a channel of the organization, also when a message
    /// waits: a new secret replaces the old one.
    Receiver {
        provider: &'a str,
        receiver: &'a str,
    },
}

/// A confirmation message to send. It holds the secret: it never goes to a
/// log.
pub struct Pending {
    pub provider: String,
    /// The receiver as the channel stores it: the message goes to it.
    receiver: String,
    /// The routing key: the row of the receiver.
    key: String,
    secret: String,
    hash: Vec<u8>,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending")
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

/// The messages to send, and the receivers that a limit stopped.
#[derive(Debug, Default)]
pub struct Prepared {
    pub pending: Vec<Pending>,
    pub limited: usize,
}

/// Write a new secret for each receiver of the target that needs a
/// confirmation message (by an admin or an owner, `actor_id`). Give the
/// messages to send. `allow` counts one message for a provider and a
/// routing key, and gives false when a limit stops it.
///
/// A receiver needs a message when the rules of the install allow it, its
/// provider needs confirmation, and it is not confirmed. A receiver whose
/// message still waits gets no new message, except with `Target::Receiver`.
pub async fn prepare(
    pool: &PgPool,
    policy: &ReceiverPolicy,
    organization_id: i64,
    actor_id: i64,
    target: Target<'_>,
    mut allow: impl FnMut(&str, &str) -> bool,
) -> Result<Prepared, ConfirmError> {
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if !role_of(&mut tx, organization_id, actor_id)
        .await?
        .is_some_and(Role::can_manage_channels)
    {
        return Err(ConfirmError::Forbidden);
    }
    let (provider, receivers) = match target {
        Target::Channel(channel_id) => {
            let row = sqlx::query!(
                "SELECT provider, receivers FROM channels WHERE organization_id = $1 AND id = $2",
                organization_id,
                channel_id,
            )
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(ConfirmError::NotFound)?;
            (row.provider, row.receivers)
        }
        Target::Receiver { provider, receiver } => {
            let stored = sqlx::query_scalar!(
                r#"SELECT r.receiver AS "receiver!"
                   FROM channels c CROSS JOIN LATERAL unnest(c.receivers) AS r(receiver)
                   WHERE c.organization_id = $1 AND c.provider = $2
                     AND CASE WHEN c.provider = 'email' THEN lower(btrim(r.receiver))
                              ELSE btrim(r.receiver) END = $3
                   ORDER BY c.id
                   LIMIT 1"#,
                organization_id,
                provider,
                routing_key(provider, receiver),
            )
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(ConfirmError::NotFound)?;
            (provider.to_string(), vec![stored])
        }
    };
    let force = matches!(target, Target::Receiver { .. });
    if !(policy.needs_confirmation(&provider) && policy.allows_provider(&provider)) {
        return if force {
            Err(ConfirmError::NotFound)
        } else {
            Ok(Prepared::default())
        };
    }
    let mut candidates: Vec<(String, String)> = Vec::new();
    for receiver in receivers {
        let key = routing_key(&provider, &receiver);
        if policy.allows_receiver(&provider, &receiver)
            && !candidates.iter().any(|(_, k)| *k == key)
        {
            candidates.push((receiver, key));
        }
    }
    if candidates.is_empty() && force {
        return Err(ConfirmError::NotFound);
    }
    let keys: Vec<String> = candidates.iter().map(|(_, key)| key.clone()).collect();
    let now = sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(&mut *tx)
        .await?;
    let states: HashMap<String, (bool, bool)> = sqlx::query!(
        r#"SELECT receiver, confirmed_at IS NOT NULL AS "confirmed!",
                  coalesce(token_hash IS NOT NULL AND expires_at > $4, false) AS "waiting!"
           FROM receiver_confirmations
           WHERE organization_id = $1 AND provider = $2 AND receiver = ANY($3)
           FOR UPDATE"#,
        organization_id,
        provider,
        &keys,
        now,
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .map(|row| (row.receiver, (row.confirmed, row.waiting)))
    .collect();
    let expires_at = now + chrono::Duration::days(i64::from(CONFIRMATION_DAYS));
    let mut prepared = Prepared::default();
    for (receiver, key) in candidates {
        let (confirmed, waiting) = states.get(&key).copied().unwrap_or((false, false));
        if confirmed || (waiting && !force) {
            continue;
        }
        if !allow(&provider, &key) {
            prepared.limited += 1;
            continue;
        }
        let secret = if provider == "whatsapp" {
            new_code()
        } else {
            random_base32(TOKEN_CHARS)
        };
        let hash = token_hash(&secret);
        sqlx::query!(
            "INSERT INTO receiver_confirmations
                 (organization_id, provider, receiver, token_hash, sent_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (organization_id, provider, receiver) DO UPDATE
             SET token_hash = EXCLUDED.token_hash, sent_at = EXCLUDED.sent_at,
                 expires_at = EXCLUDED.expires_at
             WHERE receiver_confirmations.confirmed_at IS NULL",
            organization_id,
            provider,
            key,
            hash,
            now,
            expires_at,
        )
        .execute(&mut *tx)
        .await?;
        prepared.pending.push(Pending {
            provider: provider.clone(),
            receiver,
            key,
            secret,
            hash,
        });
    }
    tx.commit().await?;
    Ok(prepared)
}

/// The organization of the messages, for their text and their link.
#[derive(Clone, Copy, Debug)]
pub struct Sender<'a> {
    pub organization_id: i64,
    pub organization: &'a str,
    pub language: &'a str,
    /// The public URL of the install, with no slash at the end.
    pub public_url: &'a str,
}

/// What the sends did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendReport {
    /// The provider accepted the message, or did not answer in time (the
    /// message can still arrive: its secret stays, and the receiver shows
    /// "message sent").
    pub sent: usize,
    /// The provider refused the message.
    pub failed: usize,
}

/// Send the confirmation messages at the same time, each with a time limit
/// of `SEND_TIMEOUT`. A message that the provider refuses loses its secret,
/// so that the receiver shows "no message" and a person can send it again.
/// A message with no answer in time keeps its secret: it can still arrive.
/// (A send that stops with a panic keeps its secret too: the task has the
/// message. A person can send it again.)
pub async fn send(
    pool: &PgPool,
    catalog: &Catalog,
    sender: Sender<'_>,
    pending: Vec<Pending>,
) -> SendReport {
    let mut sends = JoinSet::new();
    for item in pending {
        let Some(provider) = catalog.get(&item.provider).cloned() else {
            sends.spawn(async move {
                let result: Result<_, tokio::time::error::Elapsed> =
                    Ok(Err(SendError::Permanent("provider not configured".into())));
                (item, result)
            });
            continue;
        };
        let link = format!("{}/confirm/{}", sender.public_url, item.secret);
        let secret = if item.provider == "whatsapp" {
            ConfirmationSecret::Code(&item.secret)
        } else {
            ConfirmationSecret::Link(&link)
        };
        let message = render_confirmation(&ConfirmationInput {
            language: sender.language,
            organization: sender.organization,
            secret,
            days: i64::from(CONFIRMATION_DAYS),
        });
        sends.spawn(async move {
            let result =
                tokio::time::timeout(SEND_TIMEOUT, provider.send(&item.receiver, &message)).await;
            (item, result)
        });
    }
    let mut report = SendReport::default();
    while let Some(joined) = sends.join_next().await {
        let Ok((item, result)) = joined else {
            report.failed += 1;
            continue;
        };
        match result {
            Ok(Ok(())) | Err(_) => report.sent += 1,
            Ok(Err(_)) => {
                report.failed += 1;
                if let Err(error) = clear(pool, sender.organization_id, &item).await {
                    tracing::error!(error = %error, "cannot clear a confirmation that failed");
                }
            }
        }
    }
    report
}

/// Remove the secret of a message that the provider refused, if no newer
/// message replaced it.
async fn clear(pool: &PgPool, organization_id: i64, item: &Pending) -> Result<(), sqlx::Error> {
    sqlx::query!(
        "UPDATE receiver_confirmations
         SET token_hash = NULL, sent_at = NULL, expires_at = NULL
         WHERE organization_id = $1 AND provider = $2 AND receiver = $3 AND token_hash = $4
           AND confirmed_at IS NULL",
        organization_id,
        item.provider,
        item.key,
        item.hash,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// What a confirmation link shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkView {
    pub organization_id: i64,
    pub organization: String,
    /// The email address in lowercase.
    pub receiver: String,
    pub confirmed: bool,
}

/// The receiver of a link token, while the link works (also after the
/// confirmation, so that a second visit shows the result).
pub async fn find_link(pool: &PgPool, token: &str) -> Result<Option<LinkView>, sqlx::Error> {
    let row = sqlx::query!(
        r#"SELECT rc.organization_id, o.name, rc.receiver,
                  rc.confirmed_at IS NOT NULL AS "confirmed!"
           FROM receiver_confirmations rc JOIN organizations o ON o.id = rc.organization_id
           WHERE rc.provider = 'email' AND rc.token_hash = $1
             AND rc.expires_at > clock_timestamp()"#,
        token_hash(token),
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| LinkView {
        organization_id: row.organization_id,
        organization: row.name,
        receiver: row.receiver,
        confirmed: row.confirmed,
    }))
}

/// Confirm the receiver of a link token. Give the view after the
/// confirmation and true when this call confirmed it (false when it was
/// confirmed already). `None` for a token that does not work.
pub async fn confirm_link(
    pool: &PgPool,
    token: &str,
) -> Result<Option<(LinkView, bool)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query!(
        r#"SELECT rc.organization_id, rc.receiver, rc.expires_at,
                  rc.confirmed_at IS NOT NULL AS "confirmed!"
           FROM receiver_confirmations rc
           WHERE rc.provider = 'email' AND rc.token_hash = $1
           FOR UPDATE"#,
        token_hash(token),
    )
    .fetch_optional(&mut *tx)
    .await?;
    let now = sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(&mut *tx)
        .await?;
    let Some(row) = row.filter(|row| row.expires_at.is_some_and(|end| end > now)) else {
        return Ok(None);
    };
    if !row.confirmed {
        sqlx::query!(
            "UPDATE receiver_confirmations SET confirmed_at = $3
             WHERE organization_id = $1 AND provider = 'email' AND receiver = $2",
            row.organization_id,
            row.receiver,
            now,
        )
        .execute(&mut *tx)
        .await?;
    }
    let organization = sqlx::query_scalar!(
        "SELECT name FROM organizations WHERE id = $1",
        row.organization_id
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    let view = LinkView {
        organization_id: row.organization_id,
        organization,
        receiver: row.receiver,
        confirmed: true,
    };
    Ok(Some((view, !row.confirmed)))
}

/// Confirm a WhatsApp receiver with the code that it got (by an admin or an
/// owner, `actor_id`). Give true when this call confirmed it (false when it
/// was confirmed already).
///
/// A receiver allows `MAX_CODE_ATTEMPTS` wrong codes in `CODE_ATTEMPT_HOURS`
/// (from the first wrong code of each organization), for all its messages and
/// all organizations of the install together: many organizations cannot give
/// more guesses for one phone number. Then no code works until the period
/// ends. A text that is not 6 digits does not count.
///
/// Locks: the organization row, then a transaction advisory lock for the
/// receiver (so that two organizations cannot count the wrong codes at the
/// same time), then the row of the receiver in this organization.
pub async fn confirm_code(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    receiver: &str,
    code: &str,
) -> Result<bool, ConfirmError> {
    let mut tx = pool.begin().await?;
    lock_organization(&mut tx, organization_id).await?;
    if !role_of(&mut tx, organization_id, actor_id)
        .await?
        .is_some_and(Role::can_manage_channels)
    {
        return Err(ConfirmError::Forbidden);
    }
    let now = sqlx::query_scalar!(r#"SELECT clock_timestamp() AS "now!""#)
        .fetch_one(&mut *tx)
        .await?;
    let key = routing_key("whatsapp", receiver);
    sqlx::query!(
        "SELECT pg_advisory_xact_lock(hashtextextended('cronchk.confirm_code:' || $1, 0))",
        key,
    )
    .execute(&mut *tx)
    .await?;
    let period_start = now - chrono::Duration::hours(CODE_ATTEMPT_HOURS);
    let all_wrong_codes = sqlx::query_scalar!(
        r#"SELECT coalesce(sum(failed_attempts), 0)::integer AS "count!"
           FROM receiver_confirmations
           WHERE provider = 'whatsapp' AND receiver = $1 AND failed_since > $2"#,
        key,
        period_start,
    )
    .fetch_one(&mut *tx)
    .await?;
    let row = sqlx::query!(
        r#"SELECT token_hash, expires_at, failed_attempts, failed_since,
                  confirmed_at IS NOT NULL AS "confirmed!"
           FROM receiver_confirmations
           WHERE organization_id = $1 AND provider = 'whatsapp' AND receiver = $2
           FOR UPDATE"#,
        organization_id,
        key,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ConfirmError::Expired)?;
    if row.confirmed {
        return Ok(false);
    }
    if all_wrong_codes >= MAX_CODE_ATTEMPTS {
        return Err(ConfirmError::TooManyWrongCodes);
    }
    // The wrong codes of the current period of this organization, if one is
    // open.
    let wrong_codes = match row.failed_since {
        Some(since) if since > period_start => row.failed_attempts,
        _ => 0,
    };
    let live = row.expires_at.is_some_and(|end| end > now);
    let Some(expected) = row.token_hash.filter(|_| live) else {
        return Err(ConfirmError::Expired);
    };
    let code: String = code.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    if code.len() != CODE_DIGITS || !code.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfirmError::WrongCode);
    }
    if token_hash(&code) == expected {
        sqlx::query!(
            "UPDATE receiver_confirmations SET confirmed_at = $3
             WHERE organization_id = $1 AND provider = 'whatsapp' AND receiver = $2",
            organization_id,
            key,
            now,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    } else {
        // The first wrong code of a period starts a new period.
        let failed_since = if wrong_codes == 0 {
            now
        } else {
            row.failed_since.unwrap_or(now)
        };
        sqlx::query!(
            "UPDATE receiver_confirmations SET failed_attempts = $3, failed_since = $4
             WHERE organization_id = $1 AND provider = 'whatsapp' AND receiver = $2",
            organization_id,
            key,
            wrong_codes + 1,
            failed_since,
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Err(ConfirmError::WrongCode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_six_digits() {
        for _ in 0..100 {
            let code = new_code();
            assert_eq!(code.len(), 6, "{code}");
            assert!(code.bytes().all(|b| b.is_ascii_digit()), "{code}");
        }
    }

    #[test]
    fn token_format() {
        assert!(is_token_format(&random_base32(TOKEN_CHARS)));
        assert!(!is_token_format("short"));
        assert!(!is_token_format(&"A".repeat(TOKEN_CHARS)));
    }

    #[test]
    fn debug_hides_the_secret() {
        let pending = Pending {
            provider: "email".into(),
            receiver: "ops@example.com".into(),
            key: "ops@example.com".into(),
            secret: "the-secret".into(),
            hash: Vec::new(),
        };
        let debug = format!("{pending:?}");
        assert!(!debug.contains("the-secret"), "{debug}");
        assert!(!debug.contains("ops@example.com"), "{debug}");
    }
}
