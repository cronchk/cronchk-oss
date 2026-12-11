//! Receiver confirmations in the webapp (security F02, `signup = "open"`).
//!
//! - `/confirm/{token}`: the public page of the link in a confirmation
//!   email. A GET only shows the organization and the address, with a
//!   button: a mail scanner that opens the link confirms nothing. The POST
//!   confirms.
//! - `POST /o/{slug}/confirmations`: send a new confirmation message to one
//!   receiver of a channel (admins and owners). A new message replaces the
//!   secret of the last one.
//! - `POST /o/{slug}/confirmations/code`: confirm a WhatsApp receiver with
//!   the code that it got (admins and owners).
//!
//! The messages have limits: `CONFIRMATIONS_PER_HOUR` for each organization,
//! and `CONFIRMATIONS_PER_RECEIVER_PER_DAY` for each receiver of the
//! install. With `signup = "invite_only"`, receivers need no confirmation
//! and the two forms answer 404.

use std::borrow::Cow;

use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Form, Router};
use fluent_templates::fluent_bundle::FluentValue;
use serde::Deserialize;

use crate::VERSION;
use crate::confirmations::{self, ConfirmError, LinkView, SendReport, Sender, Target};
use crate::i18n::{Args, Translator};
use crate::server::AppState;
use crate::users::User;
use crate::web::auth::too_many_after;
use crate::web::channels::{FormValues, Messages, done, render_channels};
use crate::web::orgs::OrgAccess;
use crate::web::session::MaybeUser;
use crate::web::{Lang, error_page_for, page_with_status};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/confirm/{token}", get(link_page).post(confirm_link))
        .route("/o/{slug}/confirmations", post(send_again))
        .route("/o/{slug}/confirmations/code", post(enter_code))
}

/// True when the receivers of the provider `kind` must confirm, and the
/// organizations can use the provider (the install configures and allows
/// it).
pub(crate) fn confirms(state: &AppState, kind: &str) -> bool {
    let policy = &state.receiver_policy;
    policy.needs_confirmation(kind)
        && policy.allows_provider(kind)
        && state.catalog.get(kind).is_some()
}

/// The counts of a send of confirmation messages, for the notices of the
/// channels page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SendCounts {
    /// The provider accepted the message (or did not answer in time: the
    /// message can still arrive).
    pub sent: usize,
    /// The receiver got no message: a limit stopped it, or the provider
    /// did not accept it.
    pub unsent: usize,
    /// When a limit stopped a message: the seconds until the limit gives one
    /// message back (the longest of the limits that stopped one).
    pub retry_after: Option<u64>,
}

/// Write new secrets for the receivers of the target that need a message,
/// send the messages, and log the result (ids and counts only).
///
/// A message must pass both limits: the limit of the organization and the
/// limit of the receiver. A limit that refuses a message uses up no token of
/// the other one, so an organization above its limit uses up no limit of a
/// receiver (which protects the person who has the receiver).
///
/// The sends run in their own task: when the client goes away, the messages
/// still go out, so that each receiver that shows "message sent" got one.
pub(crate) async fn send_confirmations(
    state: &AppState,
    access: &OrgAccess,
    target: Target<'_>,
) -> Result<SendCounts, ConfirmError> {
    let membership = &access.membership;
    let organization_id = membership.organization_id;
    let actor_id = access.session.user.id;
    let mut retry_after: Option<u64> = None;
    let prepared = confirmations::prepare(
        &state.pool,
        &state.receiver_policy,
        organization_id,
        actor_id,
        target,
        |provider, key| {
            let organizations = &state.confirmation_limiter;
            let receivers = &state.receiver_confirmation_limiter;
            let wait = if !organizations.would_allow(&organization_id) {
                organizations.seconds_for_one()
            } else if !receivers.allow(format!("{provider}:{key}")) {
                receivers.seconds_for_one()
            } else if !organizations.allow(organization_id) {
                organizations.seconds_for_one()
            } else {
                return true;
            };
            retry_after = Some(retry_after.map_or(wait, |longest| longest.max(wait)));
            false
        },
    )
    .await?;
    if prepared.limited > 0
        && state
            .security_log_limiter
            .allow(format!("confirmation:{organization_id}"))
    {
        tracing::warn!(
            target: "security",
            event = "confirmation_limited",
            request_id = crate::request_id::current(),
            organization_id,
            actor_id,
            receivers = prepared.limited,
            "too many confirmation messages"
        );
    }
    let report = if prepared.pending.is_empty() {
        SendReport::default()
    } else {
        let provider = prepared.pending[0].provider.clone();
        let pending = prepared.pending;
        let count = pending.len();
        let pool = state.pool.clone();
        let catalog = state.catalog.clone();
        let organization = membership.name.clone();
        let language = membership.language.clone();
        let public_url = state.config.public_url.trim_end_matches('/').to_string();
        // The task does not have the request id of the request: take it now.
        let request_id = crate::request_id::current();
        let sends = tokio::spawn(async move {
            let sender = Sender {
                organization_id,
                organization: &organization,
                language: &language,
                public_url: &public_url,
            };
            let report = confirmations::send(&pool, &catalog, sender, pending).await;
            tracing::info!(
                target: "security",
                event = "confirmation_sent",
                request_id,
                organization_id,
                actor_id,
                provider,
                sent = report.sent,
                failed = report.failed,
                "confirmation messages were sent"
            );
            report
        });
        sends.await.unwrap_or_else(|error| {
            tracing::error!(error = %error, "the confirmation sends stopped with a panic");
            SendReport {
                sent: 0,
                failed: count,
            }
        })
    };
    Ok(SendCounts {
        sent: report.sent,
        unsent: report.failed + prepared.limited,
        retry_after,
    })
}

/// The channels page with an error for a confirmation form.
async fn refused(state: &AppState, access: &OrgAccess, key: &str) -> Response {
    render_channels(
        state,
        access,
        Messages {
            error: Some(access.t.get(key)),
            ..Messages::default()
        },
        FormValues::new_channel(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

#[derive(Debug, Default, Deserialize)]
pub struct SendForm {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    receiver: String,
}

async fn send_again(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<SendForm>, FormRejection>,
) -> Response {
    // With `signup = "invite_only"`, the form does not exist for any role.
    if !state.receiver_policy.confirms() {
        return access.not_found();
    }
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    if !confirms(&state, &form.provider) {
        return access.not_found();
    }
    let target = Target::Receiver {
        provider: &form.provider,
        receiver: &form.receiver,
    };
    match send_confirmations(&state, &access, target).await {
        Ok(counts) if counts.sent > 0 => done(&access, "sent"),
        // A limit stopped the message.
        Ok(SendCounts {
            retry_after: Some(seconds),
            ..
        }) => too_many_after(&access.t, Some(&access.session.user), seconds),
        Ok(counts) if counts.unsent > 0 => {
            refused(&state, &access, "channels-confirmation-failed").await
        }
        // No message was necessary: the receiver is confirmed.
        Ok(_) => done(&access, "confirmed"),
        Err(ConfirmError::Forbidden) => access.forbidden(),
        Err(ConfirmError::NotFound) => access.not_found(),
        Err(error) => access.server_error(&error, "cannot send a confirmation"),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct CodeForm {
    #[serde(default)]
    receiver: String,
    #[serde(default)]
    code: String,
}

async fn enter_code(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<CodeForm>, FormRejection>,
) -> Response {
    // With `signup = "invite_only"`, the form does not exist for any role.
    if !state.receiver_policy.confirms() {
        return access.not_found();
    }
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    if !confirms(&state, "whatsapp") {
        return access.not_found();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    let result = confirmations::confirm_code(
        &state.pool,
        organization_id,
        actor_id,
        &form.receiver,
        &form.code,
    )
    .await;
    match result {
        Ok(confirmed) => {
            if confirmed {
                tracing::info!(
                    target: "security",
                    event = "receiver_confirmed",
                    request_id = crate::request_id::current(),
                    organization_id,
                    actor_id,
                    provider = "whatsapp",
                    method = "code",
                    "a receiver was confirmed"
                );
            }
            done(&access, "confirmed")
        }
        Err(ConfirmError::WrongCode) => {
            tracing::warn!(
                target: "security",
                event = "confirmation_code_failed",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                "a wrong confirmation code"
            );
            refused(&state, &access, "channels-code-wrong").await
        }
        Err(ConfirmError::Expired) => refused(&state, &access, "channels-code-expired").await,
        Err(ConfirmError::TooManyWrongCodes) => {
            refused(&state, &access, "channels-code-blocked").await
        }
        Err(ConfirmError::Forbidden) => access.forbidden(),
        Err(ConfirmError::NotFound) => access.not_found(),
        Err(error @ ConfirmError::Database(_)) => {
            access.server_error(&error, "cannot check a confirmation code")
        }
    }
}

// ------------------------------------------------------------- Link page

#[derive(Template)]
#[template(path = "confirm.html")]
struct ConfirmPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    token: &'a str,
    /// The link does not work: it ended, or a newer message replaced it.
    invalid: bool,
    confirmed: bool,
    /// The question, or the result after the confirmation.
    text: String,
}

fn render_link(
    t: &Translator,
    user: Option<&User>,
    token: &str,
    view: Option<&LinkView>,
) -> Response {
    let Some(view) = view else {
        return page_with_status(
            &ConfirmPage {
                t,
                version: VERSION,
                user,
                token,
                invalid: true,
                confirmed: false,
                text: t.get("confirm-invalid"),
            },
            t,
            StatusCode::NOT_FOUND,
        );
    };
    let args = Args::from([
        (
            Cow::Borrowed("organization"),
            FluentValue::from(view.organization.clone()),
        ),
        (
            Cow::Borrowed("receiver"),
            FluentValue::from(view.receiver.clone()),
        ),
    ]);
    let key = if view.confirmed {
        "confirm-done"
    } else {
        "confirm-text"
    };
    page_with_status(
        &ConfirmPage {
            t,
            version: VERSION,
            user,
            token,
            invalid: false,
            confirmed: view.confirmed,
            text: t.lookup(key, &args),
        },
        t,
        StatusCode::OK,
    )
}

async fn link_page(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    Path(token): Path<String>,
) -> Response {
    let user = session.as_ref().map(|s| &s.user);
    if !confirmations::is_token_format(&token) {
        return render_link(&t, user, "", None);
    }
    match confirmations::find_link(&state.pool, &token).await {
        Ok(view) => render_link(&t, user, &token, view.as_ref()),
        Err(error) => {
            tracing::error!(error = %error, "cannot read a confirmation");
            error_page_for(&t, user, StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn confirm_link(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    Path(token): Path<String>,
) -> Response {
    let user = session.as_ref().map(|s| &s.user);
    if !confirmations::is_token_format(&token) {
        return render_link(&t, user, "", None);
    }
    match confirmations::confirm_link(&state.pool, &token).await {
        Ok(Some((view, confirmed))) => {
            if confirmed {
                tracing::info!(
                    target: "security",
                    event = "receiver_confirmed",
                    request_id = crate::request_id::current(),
                    organization_id = view.organization_id,
                    provider = "email",
                    method = "link",
                    "a receiver was confirmed"
                );
            }
            render_link(&t, user, &token, Some(&view))
        }
        Ok(None) => render_link(&t, user, "", None),
        Err(error) => {
            tracing::error!(error = %error, "cannot confirm a receiver");
            error_page_for(&t, user, StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
