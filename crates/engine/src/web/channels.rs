//! The channels page of an organization (`/o/{slug}/channels`): list,
//! create, change, delete and test the channels.
//!
//! Each member sees the channels. Admins and owners change them (PLAN.md,
//! "Roles"); a member gets the 403 page. The forms offer only the providers
//! that the install configured and allows (`allowed_providers`).
//!
//! A channel test writes a test alert with one delivery for each receiver
//! (`channels::send_test`). The dispatcher sends it as any other alert, with
//! its retries, and the alert log shows the result of each delivery. A
//! channel can have 20 receivers, so the request does not wait for the
//! sends.
//!
//! With `signup = "open"`, the page shows the confirmation state of each
//! email and WhatsApp receiver, and a create or a change sends a
//! confirmation message to each new receiver (`web::confirmations`).

use std::borrow::Cow;
use std::collections::HashMap;

use askama::Template;
use axum::extract::rejection::{FormRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use cronchk_providers::Catalog;
use fluent_templates::fluent_bundle::FluentValue;
use serde::Deserialize;

use crate::VERSION;
use crate::channels::{self, Channel, ChannelError, ChannelInput};
use crate::confirmations::{self, Status};
use crate::i18n::{Args, Translator};
use crate::orgs::Membership;
use crate::receivers::{CONFIRMED_PROVIDERS, ReceiverPolicy, routing_key};
use crate::server::AppState;
use crate::users::User;
use crate::web::auth::too_many_after;
use crate::web::confirmations::{SendCounts, confirms, send_confirmations};
use crate::web::members::show_time;
use crate::web::orgs::OrgAccess;
use crate::web::page_with_status;

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/o/{slug}/channels",
            get(channels_page).post(create_channel),
        )
        .route(
            "/o/{slug}/channels/{id}",
            get(edit_page).post(update_channel),
        )
        .route("/o/{slug}/channels/{id}/delete", post(delete_channel))
        .route("/o/{slug}/channels/{id}/test", post(test_channel))
}

/// The name of a provider for a page. A provider that the engine does not
/// know shows its kind.
pub fn provider_label(t: &Translator, kind: &str) -> String {
    match kind {
        "telegram" => t.get("provider-telegram"),
        "slack" => t.get("provider-slack"),
        "email" => t.get("provider-email"),
        "whatsapp" => t.get("provider-whatsapp"),
        other => other.to_string(),
    }
}

/// The receiver format of a provider, for a hint and an error message.
pub fn receiver_hint(t: &Translator, kind: &str) -> String {
    match kind {
        "telegram" => t.get("receiver-hint-telegram"),
        "slack" => t.get("receiver-hint-slack"),
        "email" => t.get("receiver-hint-email"),
        "whatsapp" => t.get("receiver-hint-whatsapp"),
        _ => t.get("receiver-hint-other"),
    }
}

/// A provider in a select list.
pub struct ProviderOption {
    pub kind: &'static str,
    pub label: String,
    pub selected: bool,
    /// The receiver format of the provider.
    pub hint: String,
}

/// The providers that organizations can use (configured and allowed), with
/// `selected` marked.
pub fn provider_options(
    t: &Translator,
    catalog: &Catalog,
    policy: &ReceiverPolicy,
    selected: &str,
) -> Vec<ProviderOption> {
    catalog
        .kinds()
        .filter(|kind| policy.allows_provider(kind))
        .map(|kind| ProviderOption {
            kind,
            label: provider_label(t, kind),
            selected: kind == selected,
            hint: receiver_hint(t, kind),
        })
        .collect()
}

/// The allowed email domains, for a message.
pub fn domain_list(policy: &ReceiverPolicy) -> String {
    policy.allowed_email_domains().join(", ")
}

/// The text of a channel error that the form shows. `None` for the errors
/// that get an error page.
fn error_text(
    t: &Translator,
    state: &AppState,
    error: &ChannelError,
    provider: &str,
) -> Option<String> {
    let line_args = |line: &usize, receiver: &String| {
        Args::from([
            (
                Cow::Borrowed("line"),
                FluentValue::from(i64::try_from(*line).unwrap_or(i64::MAX)),
            ),
            (
                Cow::Borrowed("receiver"),
                FluentValue::from(receiver.clone()),
            ),
        ])
    };
    let text = match error {
        ChannelError::Name => t.get("channels-bad-name"),
        ChannelError::NameTaken => t.get("channels-name-taken"),
        ChannelError::TooManyChannels { limit } => {
            t.number("channels-too-many", &[("limit", *limit)])
        }
        ChannelError::DeliveryLimit { limit } => {
            t.number("channels-test-delivery-limit", &[("limit", *limit)])
        }
        ChannelError::Provider | ChannelError::NotAllowed => t.get("channels-bad-provider"),
        ChannelError::NoReceivers => t.get("channels-no-receivers"),
        ChannelError::TooManyReceivers => t.number(
            "channels-too-many-receivers",
            &[("limit", channels::MAX_RECEIVERS as i64)],
        ),
        ChannelError::Receiver { line, receiver, .. } => {
            let hint = match state.catalog.get(provider) {
                Some(provider) => receiver_hint(t, provider.kind()),
                None => t.get("receiver-hint-other"),
            };
            let mut args = line_args(line, receiver);
            args.insert(Cow::Borrowed("hint"), FluentValue::from(hint));
            t.lookup("channels-bad-receiver", &args)
        }
        ChannelError::Domain { line, receiver } => {
            let mut args = line_args(line, receiver);
            args.insert(
                Cow::Borrowed("domains"),
                FluentValue::from(domain_list(&state.receiver_policy)),
            );
            t.lookup("channels-bad-domain", &args)
        }
        ChannelError::Forbidden
        | ChannelError::NotFound
        | ChannelError::Alert(_)
        | ChannelError::Database(_) => return None,
    };
    Some(text)
}

/// The error page for a channel error that the form does not show.
fn error_page(access: &OrgAccess, error: &ChannelError, what: &str) -> Response {
    match error {
        ChannelError::Forbidden => access.forbidden(),
        ChannelError::NotFound => access.not_found(),
        error => access.server_error(error, what),
    }
}

/// The values of a channel form.
#[derive(Debug, Deserialize)]
pub struct ChannelForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    provider: String,
    #[serde(default)]
    receivers: String,
    /// A checkbox: present when it is on.
    #[serde(default)]
    is_default: Option<String>,
    #[serde(default)]
    enabled: Option<String>,
}

impl ChannelForm {
    fn input(&self) -> ChannelInput {
        ChannelInput {
            name: self.name.clone(),
            provider: self.provider.clone(),
            receivers: self.receivers.clone(),
            is_default: self.is_default.is_some(),
            enabled: self.enabled.is_some(),
        }
    }
}

/// The values that a channel form shows.
pub(crate) struct FormValues {
    name: String,
    provider: String,
    receivers: String,
    is_default: bool,
    enabled: bool,
}

impl FormValues {
    /// The values of a new channel: a default channel that is on.
    pub(crate) fn new_channel() -> FormValues {
        FormValues {
            name: String::new(),
            provider: String::new(),
            receivers: String::new(),
            is_default: true,
            enabled: true,
        }
    }

    fn from_channel(channel: &Channel) -> FormValues {
        FormValues {
            name: channel.name.clone(),
            provider: channel.provider.clone(),
            receivers: channel.receivers.join("\n"),
            is_default: channel.is_default,
            enabled: channel.enabled,
        }
    }

    fn from_input(input: &ChannelInput) -> FormValues {
        FormValues {
            name: input.name.clone(),
            provider: input.provider.clone(),
            receivers: input.receivers.clone(),
            is_default: input.is_default,
            enabled: input.enabled,
        }
    }
}

// ------------------------------------------------------------- Channels page

/// A receiver of a channel row.
struct ReceiverRow {
    text: String,
    /// The mark after the receiver, if any (such as "Not confirmed").
    mark: Option<String>,
    /// The CSS class of the mark: `tag` or `tag tag-warning`.
    mark_class: &'static str,
    /// Show the button that sends a confirmation message.
    can_send: bool,
    /// Show the form for a WhatsApp code that waits.
    can_code: bool,
}

/// A channel row of the page.
struct ChannelRow {
    id: i64,
    name: String,
    /// The provider kind, for the forms.
    kind: String,
    /// The provider name, for the page.
    provider: String,
    receivers: Vec<ReceiverRow>,
    is_default: bool,
    enabled: bool,
    /// False when the install does not configure the provider of the
    /// channel (any more): the channel gets no alerts.
    configured: bool,
    /// False when the install does not allow the provider of the channel
    /// (any more): the channel gets no alerts.
    allowed: bool,
}

#[derive(Template)]
#[template(path = "channels.html")]
struct ChannelsPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    channels: Vec<ChannelRow>,
    can_manage: bool,
    providers: Vec<ProviderOption>,
    /// Show "Add a second channel type.".
    second_type: bool,
    /// Email and WhatsApp receivers must confirm (open sign-up).
    confirms: bool,
    notices: Vec<String>,
    warning: Option<String>,
    error: Option<String>,
    form: FormValues,
}

/// True when the enabled channels use exactly one provider and the
/// organization can use another one: then one provider outage stops all
/// alerts.
fn needs_second_type(channels: &[Channel], catalog: &Catalog, policy: &ReceiverPolicy) -> bool {
    let usable = |kind: &str| catalog.get(kind).is_some() && policy.allows_provider(kind);
    // A channel of a provider that the install no longer configures or
    // allows sends nothing: it does not count.
    let mut used: Vec<&str> = channels
        .iter()
        .filter(|channel| channel.enabled && usable(&channel.provider))
        .map(|channel| channel.provider.as_str())
        .collect();
    used.sort_unstable();
    used.dedup();
    used.len() == 1 && catalog.kinds().any(|kind| kind != used[0] && usable(kind))
}

/// The receiver rows of a channel, with the marks of the receiver rules.
fn receiver_rows(
    t: &Translator,
    state: &AppState,
    statuses: &HashMap<(String, String), Status>,
    channel: &Channel,
) -> Vec<ReceiverRow> {
    let policy = state.receiver_policy.as_ref();
    let provider = channel.provider.as_str();
    let confirm = confirms(state, provider);
    channel
        .receivers
        .iter()
        .map(|receiver| {
            let mut row = ReceiverRow {
                text: receiver.clone(),
                mark: None,
                mark_class: "tag tag-warning",
                can_send: false,
                can_code: false,
            };
            if !policy.allows_receiver(provider, receiver) {
                row.mark = Some(t.get("receiver-domain-not-allowed"));
            } else if confirm {
                let key = (provider.to_string(), routing_key(provider, receiver));
                match statuses.get(&key).unwrap_or(&Status::NotSent) {
                    Status::Confirmed => {
                        row.mark = Some(t.get("receiver-confirmed"));
                        row.mark_class = "tag";
                    }
                    Status::Waiting { sent_at } => {
                        row.mark = Some(t.with("receiver-waiting", "time", &show_time(sent_at)));
                        row.can_send = true;
                        row.can_code = provider == "whatsapp";
                    }
                    Status::NotSent => {
                        row.mark = Some(t.get("receiver-not-sent"));
                        row.can_send = true;
                    }
                }
            }
            row
        })
        .collect()
}

/// The messages at the top of the channels page.
#[derive(Default)]
pub(crate) struct Messages {
    pub notices: Vec<String>,
    pub warning: Option<String>,
    pub error: Option<String>,
}

pub(crate) async fn render_channels(
    state: &AppState,
    access: &OrgAccess,
    messages: Messages,
    form: FormValues,
    status: StatusCode,
) -> Response {
    let t = &access.t;
    let organization_id = access.membership.organization_id;
    let channels = match channels::list(&state.pool, organization_id).await {
        Ok(channels) => channels,
        Err(error) => return access.server_error(&error, "cannot read the channels"),
    };
    let policy = state.receiver_policy.as_ref();
    let statuses = if policy.confirms() {
        match confirmations::statuses(&state.pool, organization_id).await {
            Ok(statuses) => statuses,
            Err(error) => return access.server_error(&error, "cannot read the confirmations"),
        }
    } else {
        HashMap::new()
    };
    let catalog = &state.catalog;
    page_with_status(
        &ChannelsPage {
            t,
            version: VERSION,
            user: Some(&access.session.user),
            membership: &access.membership,
            second_type: needs_second_type(&channels, catalog, policy),
            channels: channels
                .iter()
                .map(|channel| ChannelRow {
                    id: channel.id,
                    kind: channel.provider.clone(),
                    provider: provider_label(t, &channel.provider),
                    configured: catalog.get(&channel.provider).is_some(),
                    allowed: policy.allows_provider(&channel.provider),
                    receivers: receiver_rows(t, state, &statuses, channel),
                    name: channel.name.clone(),
                    is_default: channel.is_default,
                    enabled: channel.enabled,
                })
                .collect(),
            can_manage: access.membership.role.can_manage_channels(),
            providers: provider_options(t, catalog, policy, &form.provider),
            confirms: CONFIRMED_PROVIDERS.iter().any(|kind| confirms(state, kind)),
            notices: messages.notices,
            warning: messages.warning,
            error: messages.error,
            form,
        },
        t,
        status,
    )
}

/// The notice after a change: the change goes in the query of the redirect,
/// with the counts of the confirmation messages.
#[derive(Debug, Default, Deserialize)]
pub struct ChannelsQuery {
    done: Option<String>,
    /// Confirmation messages that went out.
    sent: Option<u32>,
    /// Receivers that got no confirmation message.
    unsent: Option<u32>,
}

async fn channels_page(
    State(state): State<AppState>,
    access: OrgAccess,
    query: Result<Query<ChannelsQuery>, QueryRejection>,
) -> Response {
    // A query that cannot be read only loses the notice.
    let query = query.map(|Query(query)| query).unwrap_or_default();
    let t = &access.t;
    let notice = match query.done.as_deref() {
        Some("created") => Some("channels-created"),
        Some("changed") => Some("channels-changed"),
        Some("deleted") => Some("channels-deleted"),
        Some("tested") => Some("channels-tested"),
        Some("sent") => Some("channels-confirmation-sent"),
        Some("confirmed") => Some("channels-receiver-confirmed"),
        _ => None,
    };
    let mut messages = Messages::default();
    messages.notices.extend(notice.map(|key| t.get(key)));
    if let Some(sent) = query.sent.filter(|count| *count > 0) {
        messages
            .notices
            .push(t.number("channels-confirmations-sent", &[("count", i64::from(sent))]));
    }
    if let Some(unsent) = query.unsent.filter(|count| *count > 0) {
        messages.warning = Some(t.number(
            "channels-confirmations-unsent",
            &[("count", i64::from(unsent))],
        ));
    }
    render_channels(
        &state,
        &access,
        messages,
        FormValues::new_channel(),
        StatusCode::OK,
    )
    .await
}

/// Back to the channels page with a notice.
pub(crate) fn done(access: &OrgAccess, what: &str) -> Response {
    done_with(access, what, SendCounts::default())
}

/// Back to the channels page with a notice and the counts of the
/// confirmation messages.
fn done_with(access: &OrgAccess, what: &str, counts: SendCounts) -> Response {
    let mut to = format!("/o/{}/channels?done={what}", access.membership.slug);
    if counts.sent > 0 {
        to.push_str(&format!("&sent={}", counts.sent));
    }
    if counts.unsent > 0 {
        to.push_str(&format!("&unsent={}", counts.unsent));
    }
    Redirect::to(&to).into_response()
}

/// Send the confirmation messages of a channel (of the provider `kind`)
/// after a create or a change. An error goes to the log only: the channel is
/// saved.
async fn confirm_channel(
    state: &AppState,
    access: &OrgAccess,
    channel_id: i64,
    kind: &str,
) -> SendCounts {
    if !confirms(state, kind) {
        return SendCounts::default();
    }
    match send_confirmations(state, access, confirmations::Target::Channel(channel_id)).await {
        Ok(counts) => counts,
        Err(error) => {
            tracing::error!(error = %error, "cannot send the confirmations of a channel");
            SendCounts::default()
        }
    }
}

async fn create_channel(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<ChannelForm>, FormRejection>,
) -> Response {
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    let input = form.input();
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match channels::create(
        &state.pool,
        &state.catalog,
        &state.receiver_policy,
        organization_id,
        actor_id,
        &input,
        &state.config.limits,
    )
    .await
    {
        Ok(channel_id) => {
            tracing::info!(
                target: "security",
                event = "channel_created",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                channel_id,
                "a channel was created"
            );
            let counts = confirm_channel(&state, &access, channel_id, &input.provider).await;
            done_with(&access, "created", counts)
        }
        Err(error) => match error_text(&access.t, &state, &error, &input.provider) {
            Some(text) => {
                if let ChannelError::TooManyChannels { limit } = &error {
                    log_limit_reached(&state, organization_id, actor_id, "channels", *limit);
                }
                render_channels(
                    &state,
                    &access,
                    Messages {
                        error: Some(text),
                        ..Messages::default()
                    },
                    FormValues::from_input(&input),
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
                .await
            }
            None => error_page(&access, &error, "cannot create a channel"),
        },
    }
}

// ----------------------------------------------------------------- Edit page

#[derive(Template)]
#[template(path = "channel.html")]
struct ChannelPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    channel_id: i64,
    providers: Vec<ProviderOption>,
    /// The text for a provider of the channel that the organization cannot
    /// use: the install does not configure it, or does not allow it.
    missing_provider: Option<String>,
    error: Option<String>,
    form: FormValues,
}

fn render_channel(
    state: &AppState,
    access: &OrgAccess,
    channel_id: i64,
    error: Option<String>,
    form: FormValues,
    status: StatusCode,
) -> Response {
    let t = &access.t;
    let policy = state.receiver_policy.as_ref();
    let missing_provider = if form.provider.is_empty() {
        None
    } else if state.catalog.get(&form.provider).is_none() {
        Some(t.with(
            "channels-provider-missing",
            "provider",
            &provider_label(t, &form.provider),
        ))
    } else if !policy.allows_provider(&form.provider) {
        Some(t.with(
            "channels-provider-not-allowed",
            "provider",
            &provider_label(t, &form.provider),
        ))
    } else {
        None
    };
    page_with_status(
        &ChannelPage {
            t,
            version: VERSION,
            user: Some(&access.session.user),
            membership: &access.membership,
            channel_id,
            providers: provider_options(t, &state.catalog, policy, &form.provider),
            missing_provider,
            error,
            form,
        },
        t,
        status,
    )
}

async fn edit_page(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, channel_id))) = path else {
        return access.bad_request();
    };
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    match channels::get(&state.pool, access.membership.organization_id, channel_id).await {
        Ok(Some(channel)) => render_channel(
            &state,
            &access,
            channel_id,
            None,
            FormValues::from_channel(&channel),
            StatusCode::OK,
        ),
        Ok(None) => access.not_found(),
        Err(error) => access.server_error(&error, "cannot read a channel"),
    }
}

async fn update_channel(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    form: Result<Form<ChannelForm>, FormRejection>,
) -> Response {
    let Ok(Path((_, channel_id))) = path else {
        return access.bad_request();
    };
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    let input = form.input();
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    let result = channels::update(
        &state.pool,
        &state.catalog,
        &state.receiver_policy,
        organization_id,
        actor_id,
        channel_id,
        &input,
    )
    .await;
    match result {
        Ok(()) => {
            tracing::info!(
                target: "security",
                event = "channel_changed",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                channel_id,
                "a channel was changed"
            );
            let counts = confirm_channel(&state, &access, channel_id, &input.provider).await;
            done_with(&access, "changed", counts)
        }
        Err(error) => match error_text(&access.t, &state, &error, &input.provider) {
            // An unknown channel gets 404, also with a form error.
            Some(text) => match channels::get(&state.pool, organization_id, channel_id).await {
                Ok(Some(_)) => render_channel(
                    &state,
                    &access,
                    channel_id,
                    Some(text),
                    FormValues::from_input(&input),
                    StatusCode::UNPROCESSABLE_ENTITY,
                ),
                Ok(None) => access.not_found(),
                Err(error) => access.server_error(&error, "cannot read a channel"),
            },
            None => error_page(&access, &error, "cannot change a channel"),
        },
    }
}

async fn delete_channel(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, channel_id))) = path else {
        return access.bad_request();
    };
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match channels::delete(&state.pool, organization_id, actor_id, channel_id).await {
        Ok(true) => {
            tracing::info!(
                target: "security",
                event = "channel_deleted",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                channel_id,
                "a channel was deleted"
            );
            done(&access, "deleted")
        }
        // A second delete (such as a double click) comes back to the list,
        // with no notice.
        Ok(false) => {
            Redirect::to(&format!("/o/{}/channels", access.membership.slug)).into_response()
        }
        Err(error) => error_page(&access, &error, "cannot delete a channel"),
    }
}

async fn test_channel(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, channel_id))) = path else {
        return access.bad_request();
    };
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    // Check the channel before the limit: a test that cannot go does not use
    // it up. `send_test` checks again after its lock.
    match channels::get(&state.pool, organization_id, channel_id).await {
        Ok(Some(channel)) if state.catalog.get(&channel.provider).is_none() => {
            return test_refused(&state, &access, ChannelError::Provider).await;
        }
        Ok(Some(channel)) if !state.receiver_policy.allows_provider(&channel.provider) => {
            return test_refused(&state, &access, ChannelError::NotAllowed).await;
        }
        Ok(Some(channel)) => match has_usable_receiver(&state, organization_id, &channel).await {
            Ok(true) => {}
            Ok(false) => return refused_with(&state, &access, "channels-test-no-receiver").await,
            Err(error) => return access.server_error(&error, "cannot read the confirmations"),
        },
        Ok(None) => return access.not_found(),
        Err(error) => return access.server_error(&error, "cannot read a channel"),
    }
    if let Some(refused) = limit_test_send(&state, &access) {
        return refused;
    }
    let result = channels::send_test(
        &state.pool,
        &state.catalog,
        &state.receiver_policy,
        organization_id,
        actor_id,
        channel_id,
        &state.config.limits,
    )
    .await;
    match result {
        Ok(queued) => {
            tracing::info!(
                target: "security",
                event = "channel_tested",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                channel_id,
                alert_id = queued.alert_id,
                deliveries = queued.deliveries,
                "a test alert was sent to a channel"
            );
            // `send_test` committed: count the test alert.
            state
                .metrics
                .alerts_written(crate::alerts::AlertKind::Test, queued.deliveries > 0, 1);
            done(&access, "tested")
        }
        Err(error) => test_refused(&state, &access, error).await,
    }
}

/// True when a receiver of the channel can get a message: its domain is
/// allowed, and it confirmed when its provider needs a confirmation. (The
/// dispatcher refuses the others.)
async fn has_usable_receiver(
    state: &AppState,
    organization_id: i64,
    channel: &Channel,
) -> Result<bool, sqlx::Error> {
    let policy = state.receiver_policy.as_ref();
    let provider = channel.provider.as_str();
    let allowed: Vec<&String> = channel
        .receivers
        .iter()
        .filter(|receiver| policy.allows_receiver(provider, receiver))
        .collect();
    if !policy.needs_confirmation(provider) || allowed.is_empty() {
        return Ok(!allowed.is_empty());
    }
    let statuses = confirmations::statuses(&state.pool, organization_id).await?;
    Ok(allowed.iter().any(|receiver| {
        let key = (provider.to_string(), routing_key(provider, receiver));
        statuses.get(&key) == Some(&Status::Confirmed)
    }))
}

/// The page for a channel test that cannot go.
async fn test_refused(state: &AppState, access: &OrgAccess, error: ChannelError) -> Response {
    let key = match error {
        ChannelError::Provider => "channels-test-no-provider",
        ChannelError::NotAllowed => "channels-test-not-allowed",
        ChannelError::DeliveryLimit { limit } => {
            log_limit_reached(
                state,
                access.membership.organization_id,
                access.session.user.id,
                "deliveries_per_day",
                limit,
            );
            let text = access
                .t
                .number("channels-test-delivery-limit", &[("limit", limit)]);
            return refused_with_text(state, access, text).await;
        }
        error => return error_page(access, &error, "cannot send a test alert"),
    };
    refused_with(state, access, key).await
}

/// Log that an organization reached one of its limits (security F03), at
/// most once each minute for each organization and limit.
fn log_limit_reached(
    state: &AppState,
    organization_id: i64,
    actor_id: i64,
    limit: &'static str,
    max: i64,
) {
    if state
        .security_log_limiter
        .allow(format!("limit:{limit}:{organization_id}"))
    {
        tracing::warn!(
            target: "security",
            event = "organization_limit_reached",
            request_id = crate::request_id::current(),
            limit,
            organization_id,
            actor_id,
            max,
            "an organization reached one of its limits"
        );
    }
}

/// The channels page with the error `key` (422).
async fn refused_with(state: &AppState, access: &OrgAccess, key: &str) -> Response {
    refused_with_text(state, access, access.t.get(key)).await
}

/// The channels page with the error `text` (422).
async fn refused_with_text(state: &AppState, access: &OrgAccess, text: String) -> Response {
    render_channels(
        state,
        access,
        Messages {
            error: Some(text),
            ..Messages::default()
        },
        FormValues::new_channel(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

/// Count one test send of the user and of the organization. Give the 429
/// answer (and log one event each minute) when the user or the
/// organization is over its limit. A limit that refuses the test uses up no
/// token of the other one.
pub(crate) fn limit_test_send(state: &AppState, access: &OrgAccess) -> Option<Response> {
    let user_id = access.session.user.id;
    let organization_id = access.membership.organization_id;
    let users = &state.test_send_limiter;
    let organizations = &state.org_test_send_limiter;
    let (reason, retry_after) = if !organizations.would_allow(&organization_id) {
        ("organization", organizations.seconds_for_one())
    } else if !users.allow(user_id) {
        ("user", 60)
    } else if !organizations.allow(organization_id) {
        ("organization", organizations.seconds_for_one())
    } else {
        return None;
    };
    if state
        .security_log_limiter
        .allow(format!("test_send:{reason}:{user_id}:{organization_id}"))
    {
        tracing::warn!(
            target: "security",
            event = "test_send_limited",
            request_id = crate::request_id::current(),
            reason,
            user_id,
            organization_id,
            "too many test sends"
        );
    }
    Some(too_many_after(
        &access.t,
        Some(&access.session.user),
        retry_after,
    ))
}
