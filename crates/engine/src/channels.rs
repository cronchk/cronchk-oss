//! The channels of an organization: list, create, change, delete and test.
//!
//! A channel is a named list of 1 to 20 receivers of one provider. The
//! alert routing (`alerts::write_alert`) sends an alert to the job's own
//! channels, or to the default channels of the organization when the job has
//! none. A disabled channel gets no alerts; a test still goes to it.
//!
//! Each receiver is stored in the normal form that the provider gives
//! (`Provider::check_receiver`), so that the routing finds a receiver that is
//! in two channels.
//!
//! The rules of the install (`ReceiverPolicy`, security F02) apply to each
//! create, change and test: the provider must be allowed, and an email
//! receiver must have an allowed domain.
//!
//! Each change locks the organization row first (`FOR NO KEY UPDATE`) and
//! reads the role of the user again after the lock, as the member changes
//! do. Lock order: organization, jobs (a delete changes the channel lists of
//! the jobs that use the channel), then channel. A job transaction locks the
//! job, its runs, then the channels (`FOR SHARE`); it never waits for the
//! organization lock.

use cronchk_providers::{Catalog, ReceiverError};
use sqlx::{PgConnection, PgPool};

use crate::alerts::{AlertError, AlertKind, NewAlert, write_alert};
use crate::limits::Limits;
use crate::orgs::{Role, lock_organization, role_of};
use crate::receivers::{ReceiverPolicy, routing_key};

/// The most characters in a channel name.
pub const MAX_NAME_CHARS: usize = 60;

/// The most receivers in a channel.
pub const MAX_RECEIVERS: usize = 20;

/// The most characters of a bad receiver in an error message.
const MAX_SHOWN_RECEIVER_CHARS: usize = 60;

/// A channel of an organization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    /// The provider kind, such as `telegram`.
    pub provider: String,
    /// The receivers in their normal form.
    pub receivers: Vec<String>,
    /// Jobs with no channels of their own send their alerts to the default
    /// channels.
    pub is_default: bool,
    pub enabled: bool,
}

/// The fields of the channel form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChannelInput {
    pub name: String,
    pub provider: String,
    /// The receivers as the user wrote them: one on each line.
    pub receivers: String,
    pub is_default: bool,
    pub enabled: bool,
}

/// A channel input after the checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedChannel {
    pub name: String,
    pub provider: String,
    /// The receivers in their normal form, with no duplicates, in the order
    /// of the input.
    pub receivers: Vec<String>,
    pub is_default: bool,
    pub enabled: bool,
}

/// A failed channel action.
#[derive(Debug, thiserror::Error)]
pub enum ChannelError {
    #[error("the role of the user does not allow this action")]
    Forbidden,
    #[error("the channel does not exist")]
    NotFound,
    #[error("the name is empty or too long")]
    Name,
    #[error("a channel with this name exists")]
    NameTaken,
    /// The organization has `max_channels_per_organization` channels.
    #[error("the organization has the maximum number of channels")]
    TooManyChannels { limit: i64 },
    /// A test alert above the daily delivery limit of the organization
    /// (`max_deliveries_per_organization_per_day`).
    #[error("the organization reached its daily delivery limit")]
    DeliveryLimit { limit: i64 },
    #[error("the provider is not configured")]
    Provider,
    /// The install configures the provider, but organizations cannot use it
    /// (`allowed_providers`).
    #[error("the provider is not allowed")]
    NotAllowed,
    #[error("the channel has no receivers")]
    NoReceivers,
    #[error("the channel has too many receivers")]
    TooManyReceivers,
    /// A receiver that the provider does not accept. `line` counts from 1;
    /// `receiver` is the text of the line, cut for a message. (The display
    /// text of this error has no receiver, so that a log line has none.)
    #[error("line {line}: {error}")]
    Receiver {
        line: usize,
        receiver: String,
        error: ReceiverError,
    },
    /// An email receiver whose domain is not in `allowed_email_domains`.
    /// `line` and `receiver` as for `Receiver`.
    #[error("line {line}: the domain is not allowed")]
    Domain { line: usize, receiver: String },
    #[error(transparent)]
    Alert(AlertError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl From<AlertError> for ChannelError {
    fn from(error: AlertError) -> Self {
        match error {
            AlertError::Database(error) => ChannelError::Database(error),
            AlertError::ChannelNotFound => ChannelError::NotFound,
            error @ AlertError::BadRoute => ChannelError::Alert(error),
        }
    }
}

/// Check a channel input: the name, the provider (one that the install
/// configured and allows) and each receiver, with the provider's
/// `check_receiver` and the domain rule of the install. Empty lines do not
/// count. A receiver that is in the input two times is kept one time (the
/// first): the comparison is the one of the alert routing, so the channel has
/// one receiver for each delivery.
pub fn check_input(
    catalog: &Catalog,
    policy: &ReceiverPolicy,
    input: &ChannelInput,
) -> Result<CheckedChannel, ChannelError> {
    let name = input.name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(ChannelError::Name);
    }
    let provider = catalog.get(&input.provider).ok_or(ChannelError::Provider)?;
    if !policy.allows_provider(provider.kind()) {
        return Err(ChannelError::NotAllowed);
    }
    let lines = input
        .receivers
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.trim()))
        .filter(|(_, line)| !line.is_empty());
    let mut receivers: Vec<String> = Vec::new();
    let mut keys: Vec<String> = Vec::new();
    for (line, text) in lines {
        match provider.check_receiver(text) {
            Ok(normal) if !policy.allows_receiver(provider.kind(), &normal) => {
                return Err(ChannelError::Domain {
                    line,
                    receiver: cut(text, MAX_SHOWN_RECEIVER_CHARS),
                });
            }
            Ok(normal) => {
                let key = routing_key(provider.kind(), &normal);
                if keys.contains(&key) {
                    continue;
                }
                // Stop at the first receiver above the limit: the input can
                // be long, and the rest does not change the answer.
                if receivers.len() == MAX_RECEIVERS {
                    return Err(ChannelError::TooManyReceivers);
                }
                keys.push(key);
                receivers.push(normal);
            }
            Err(error) => {
                return Err(ChannelError::Receiver {
                    line,
                    receiver: cut(text, MAX_SHOWN_RECEIVER_CHARS),
                    error,
                });
            }
        }
    }
    if receivers.is_empty() {
        return Err(ChannelError::NoReceivers);
    }
    Ok(CheckedChannel {
        name: name.to_string(),
        provider: provider.kind().to_string(),
        receivers,
        is_default: input.is_default,
        enabled: input.enabled,
    })
}

/// A text with at most `max` characters: a longer text is cut and gets `…`.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// The channels of an organization, by name.
pub async fn list(pool: &PgPool, organization_id: i64) -> Result<Vec<Channel>, sqlx::Error> {
    sqlx::query_as!(
        Channel,
        "SELECT id, name, provider, receivers, is_default, enabled FROM channels
         WHERE organization_id = $1
         ORDER BY lower(name), id",
        organization_id
    )
    .fetch_all(pool)
    .await
}

/// One channel of an organization.
pub async fn get(
    pool: &PgPool,
    organization_id: i64,
    channel_id: i64,
) -> Result<Option<Channel>, sqlx::Error> {
    sqlx::query_as!(
        Channel,
        "SELECT id, name, provider, receivers, is_default, enabled FROM channels
         WHERE organization_id = $1 AND id = $2",
        organization_id,
        channel_id
    )
    .fetch_optional(pool)
    .await
}

/// Lock the organization and check that the user (`actor_id`) can manage
/// channels, with the role after the lock.
async fn lock_for_change(
    connection: &mut PgConnection,
    organization_id: i64,
    actor_id: i64,
) -> Result<(), ChannelError> {
    lock_organization(connection, organization_id).await?;
    if role_of(connection, organization_id, actor_id)
        .await?
        .is_some_and(Role::can_manage_channels)
    {
        Ok(())
    } else {
        Err(ChannelError::Forbidden)
    }
}

/// True when another channel of the organization has this name. The caller
/// holds the organization lock, so the answer stays true until the commit.
async fn name_taken(
    connection: &mut PgConnection,
    organization_id: i64,
    name: &str,
    except_id: Option<i64>,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT EXISTS (SELECT 1 FROM channels
                        WHERE organization_id = $1 AND name = $2
                          AND id IS DISTINCT FROM $3) AS \"exists!\"",
        organization_id,
        name,
        except_id,
    )
    .fetch_one(&mut *connection)
    .await
}

/// Create a channel (by an admin or an owner, `actor_id`). Give its id. An
/// organization with `max_channels_per_organization` channels gets no new
/// channel.
pub async fn create(
    pool: &PgPool,
    catalog: &Catalog,
    policy: &ReceiverPolicy,
    organization_id: i64,
    actor_id: i64,
    input: &ChannelInput,
    limits: &Limits,
) -> Result<i64, ChannelError> {
    let channel = check_input(catalog, policy, input)?;
    let mut tx = pool.begin().await?;
    lock_for_change(&mut tx, organization_id, actor_id).await?;
    // The organization lock keeps out the other channel creates until the
    // commit.
    let channels = sqlx::query_scalar!(
        r#"SELECT count(*) AS "count!" FROM
               (SELECT 1 FROM channels WHERE organization_id = $1 LIMIT $2) AS existing"#,
        organization_id,
        limits.channels_per_organization,
    )
    .fetch_one(&mut *tx)
    .await?;
    if channels >= limits.channels_per_organization {
        return Err(ChannelError::TooManyChannels {
            limit: limits.channels_per_organization,
        });
    }
    if name_taken(&mut tx, organization_id, &channel.name, None).await? {
        return Err(ChannelError::NameTaken);
    }
    let id = sqlx::query_scalar!(
        "INSERT INTO channels (organization_id, name, provider, receivers, is_default, enabled)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
        organization_id,
        channel.name,
        channel.provider,
        &channel.receivers,
        channel.is_default,
        channel.enabled,
    )
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Change a channel (by an admin or an owner, `actor_id`). The new values
/// replace all the fields. The deliveries that exist keep their receiver.
pub async fn update(
    pool: &PgPool,
    catalog: &Catalog,
    policy: &ReceiverPolicy,
    organization_id: i64,
    actor_id: i64,
    channel_id: i64,
    input: &ChannelInput,
) -> Result<(), ChannelError> {
    let channel = check_input(catalog, policy, input)?;
    let mut tx = pool.begin().await?;
    lock_for_change(&mut tx, organization_id, actor_id).await?;
    if name_taken(&mut tx, organization_id, &channel.name, Some(channel_id)).await? {
        return Err(ChannelError::NameTaken);
    }
    let changed = sqlx::query!(
        "UPDATE channels
         SET name = $3, provider = $4, receivers = $5, is_default = $6, enabled = $7
         WHERE organization_id = $1 AND id = $2",
        organization_id,
        channel_id,
        channel.name,
        channel.provider,
        &channel.receivers,
        channel.is_default,
        channel.enabled,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(ChannelError::NotFound);
    }
    tx.commit().await?;
    Ok(())
}

/// Delete a channel (by an admin or an owner, `actor_id`). Its links to jobs
/// go too. The deliveries stay in the alert log with the channel name.
/// Return false when the channel does not exist.
///
/// The delete changes the channel lists of the jobs that use the channel, so
/// it locks these job rows first, in id order (the rule for a change to the
/// channel list of a job). An alert of such a job that is in progress
/// completes first.
pub async fn delete(
    pool: &PgPool,
    organization_id: i64,
    actor_id: i64,
    channel_id: i64,
) -> Result<bool, ChannelError> {
    let mut tx = pool.begin().await?;
    lock_for_change(&mut tx, organization_id, actor_id).await?;
    sqlx::query!(
        "SELECT j.id FROM jobs j
         WHERE j.organization_id = $1
           AND j.id IN (SELECT jc.job_id FROM job_channels jc WHERE jc.channel_id = $2)
         ORDER BY j.id
         FOR UPDATE OF j",
        organization_id,
        channel_id,
    )
    .fetch_all(&mut *tx)
    .await?;
    let deleted = sqlx::query!(
        "DELETE FROM channels WHERE organization_id = $1 AND id = $2",
        organization_id,
        channel_id,
    )
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(deleted == 1)
}

/// A test alert in the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TestQueued {
    pub alert_id: i64,
    /// The number of deliveries: one for each receiver of the channel.
    pub deliveries: i64,
}

/// Send a test alert to a channel (by an admin or an owner, `actor_id`),
/// also when the channel is disabled. The alert goes through the normal
/// path: an alert row with one delivery for each receiver, which the
/// dispatcher sends with its retries. The alert log shows the result. The
/// provider of the channel must be configured and allowed. The dispatcher
/// applies the receiver rules of the install to each delivery (a receiver
/// that did not confirm gets nothing). A test above the daily delivery limit
/// of the organization writes nothing and gives `DeliveryLimit`.
pub async fn send_test(
    pool: &PgPool,
    catalog: &Catalog,
    policy: &ReceiverPolicy,
    organization_id: i64,
    actor_id: i64,
    channel_id: i64,
    limits: &Limits,
) -> Result<TestQueued, ChannelError> {
    let mut tx = pool.begin().await?;
    lock_for_change(&mut tx, organization_id, actor_id).await?;
    let provider = sqlx::query_scalar!(
        "SELECT provider FROM channels WHERE organization_id = $1 AND id = $2",
        organization_id,
        channel_id,
    )
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(ChannelError::NotFound)?;
    if catalog.get(&provider).is_none() {
        return Err(ChannelError::Provider);
    }
    if !policy.allows_provider(&provider) {
        return Err(ChannelError::NotAllowed);
    }
    let now = sqlx::query_scalar!("SELECT clock_timestamp() AS \"now!\"")
        .fetch_one(&mut *tx)
        .await?;
    let alert_id = write_alert(
        &mut tx,
        &NewAlert {
            organization_id,
            job_id: None,
            run_number: None,
            kind: AlertKind::Test,
            alarm_number: None,
            details: serde_json::json!({}),
            created_at: now,
            channel_id: Some(channel_id),
        },
        limits,
    )
    .await?
    .id;
    let deliveries = sqlx::query_scalar!(
        "SELECT count(*) AS \"count!\" FROM deliveries WHERE organization_id = $1 AND alert_id = $2",
        organization_id,
        alert_id,
    )
    .fetch_one(&mut *tx)
    .await?;
    if deliveries == 0 {
        // A channel has at least one receiver, so only the daily delivery
        // limit gives a test with no delivery. Write nothing (the
        // transaction rolls back): the page tells the reason.
        return Err(ChannelError::DeliveryLimit {
            limit: limits.deliveries_per_organization_per_day,
        });
    }
    tx.commit().await?;
    Ok(TestQueued {
        alert_id,
        deliveries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_receiver_is_cut_for_a_message() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "ab…");
        assert_eq!(cut("ááááá", 4), "ááá…");
    }
}
