//! The settings page of an organization (`/o/{slug}/settings`): the name,
//! the alert language, the status of each configured provider and a test
//! send through a provider.
//!
//! Each member sees the page. Only an owner changes the name and the
//! language (PLAN.md, "Roles": change organization settings). The provider
//! test is a channel test with a receiver that the user writes, so admins
//! and owners can send it ("test channels").
//!
//! The provider status is the result of the settings check at the start of
//! the engine (`provider_status`): the page does not call the provider. The
//! provider test sends one message at once, through the provider, and shows
//! the result on the page. It does not write an alert: it has no channel and
//! no job.
//!
//! The page shows only the providers that the install allows. The provider
//! test applies the receiver rules of the install (security F02): an allowed
//! email domain, and with `signup = "open"` an email or WhatsApp receiver
//! that confirmed the alerts of the organization. Test sends have a limit
//! for each user and for each organization.

use std::time::Duration;

use askama::Template;
use axum::extract::rejection::{FormRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;

use crate::VERSION;
use crate::alert_text::{AlertInput, render};
use crate::alerts::AlertKind;
use crate::confirmations;
use crate::i18n::Translator;
use crate::orgs::{self, Membership, SettingsError};
use crate::provider_status::CheckResult;
use crate::server::AppState;
use crate::users::User;
use crate::web::auth::{LanguageOption, input_error_key, language_options};
use crate::web::channels::{
    ProviderOption, domain_list, limit_test_send, provider_label, provider_options, receiver_hint,
};
use crate::web::members::show_time;
use crate::web::orgs::OrgAccess;
use crate::web::page_with_status;

/// The longest time of a provider test. It is shorter than the request time
/// limit (30 s), so the page can show a timeout.
pub const TEST_SEND_TIMEOUT: Duration = Duration::from_secs(20);

/// The most characters of a provider error on the page.
const MAX_ERROR_CHARS: usize = 300;

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/o/{slug}/settings", get(settings_page).post(save_settings))
        .route("/o/{slug}/settings/test", post(test_provider))
}

/// A provider row of the status table.
struct ProviderRow {
    label: String,
    /// `ok`, `failed` or `pending`: the CSS class of the status.
    state: &'static str,
    state_label: String,
    checked: Option<String>,
}

#[derive(Template)]
#[template(path = "settings.html")]
struct SettingsPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    can_change: bool,
    can_test: bool,
    name: &'a str,
    languages: Vec<LanguageOption>,
    language_label: String,
    notice: Option<String>,
    error: Option<String>,
    providers: Vec<ProviderRow>,
    test_providers: Vec<ProviderOption>,
    receiver: &'a str,
    test_notice: Option<String>,
    test_error: Option<String>,
}

/// The messages and the form values of the page.
#[derive(Default)]
struct View<'a> {
    /// The name and the language in the form (after a refused change).
    name: Option<&'a str>,
    language: Option<&'a str>,
    notice: Option<String>,
    error: Option<String>,
    provider: &'a str,
    receiver: &'a str,
    test_notice: Option<String>,
    test_error: Option<String>,
}

fn render_settings(
    state: &AppState,
    access: &OrgAccess,
    view: View<'_>,
    status: StatusCode,
) -> Response {
    let t = &access.t;
    let membership = &access.membership;
    let role = membership.role;
    let language = view.language.unwrap_or(&membership.language);
    let policy = state.receiver_policy.as_ref();
    let providers = state
        .catalog
        .kinds()
        .filter(|kind| policy.allows_provider(kind))
        .map(|kind| {
            let check = state.provider_status.get(kind);
            let (state, key) = match check.map(|check| check.result) {
                Some(CheckResult::Ok) => ("ok", "settings-provider-ok"),
                Some(CheckResult::Failed) => ("failed", "settings-provider-failed"),
                Some(CheckResult::TimedOut) => ("failed", "settings-provider-timeout"),
                None => ("pending", "settings-provider-pending"),
            };
            ProviderRow {
                label: provider_label(t, kind),
                state,
                state_label: t.get(key),
                checked: check.map(|check| show_time(&check.checked_at)),
            }
        })
        .collect();
    page_with_status(
        &SettingsPage {
            t,
            version: VERSION,
            user: Some(&access.session.user),
            membership,
            can_change: role.can_change_settings(),
            can_test: role.can_manage_channels(),
            name: view.name.unwrap_or(&membership.name),
            languages: language_options(t, language),
            language_label: t.get(&format!("language-{}", membership.language)),
            notice: view.notice,
            error: view.error,
            providers,
            test_providers: provider_options(t, &state.catalog, policy, view.provider),
            receiver: view.receiver,
            test_notice: view.test_notice,
            test_error: view.test_error,
        },
        t,
        status,
    )
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsQuery {
    saved: Option<String>,
}

async fn settings_page(
    State(state): State<AppState>,
    access: OrgAccess,
    query: Result<Query<SettingsQuery>, QueryRejection>,
) -> Response {
    // A query that cannot be read only loses the notice.
    let query = query.map(|Query(query)| query).unwrap_or_default();
    let view = View {
        notice: query
            .saved
            .is_some()
            .then(|| access.t.get("settings-saved")),
        ..View::default()
    };
    render_settings(&state, &access, view, StatusCode::OK)
}

#[derive(Debug, Default, Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    language: String,
}

async fn save_settings(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<SettingsForm>, FormRejection>,
) -> Response {
    if !access.membership.role.can_change_settings() {
        return access.forbidden();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match orgs::change_settings(
        &state.pool,
        organization_id,
        actor_id,
        &form.name,
        &form.language,
    )
    .await
    {
        Ok(_) => {
            tracing::info!(
                target: "security",
                event = "settings_changed",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                "the organization settings were changed"
            );
            Redirect::to(&format!("/o/{}/settings?saved=1", access.membership.slug)).into_response()
        }
        Err(SettingsError::Input(error)) => {
            let view = View {
                name: Some(&form.name),
                language: Some(&form.language),
                error: Some(access.t.get(input_error_key(error))),
                ..View::default()
            };
            render_settings(&state, &access, view, StatusCode::UNPROCESSABLE_ENTITY)
        }
        Err(SettingsError::Forbidden) => access.forbidden(),
        Err(SettingsError::Database(error)) => {
            access.server_error(&error, "cannot change the organization settings")
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ProviderTestForm {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    receiver: String,
}

/// The result of a provider test, for the log.
fn result_name(
    result: &Result<Result<(), cronchk_providers::SendError>, tokio::time::error::Elapsed>,
) -> &'static str {
    match result {
        Ok(Ok(())) => "sent",
        Ok(Err(_)) => "failed",
        Err(_) => "timeout",
    }
}

async fn test_provider(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<ProviderTestForm>, FormRejection>,
) -> Response {
    if !access.membership.role.can_manage_channels() {
        return access.forbidden();
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return access.form_error(&rejection),
    };
    let t = &access.t;
    let refused = |key_text: String| {
        let view = View {
            provider: &form.provider,
            receiver: &form.receiver,
            test_error: Some(key_text),
            ..View::default()
        };
        render_settings(&state, &access, view, StatusCode::UNPROCESSABLE_ENTITY)
    };
    // Check the input before the limit: a typing mistake does not use it up.
    let policy = state.receiver_policy.as_ref();
    let Some(provider) = state
        .catalog
        .get(&form.provider)
        .filter(|provider| policy.allows_provider(provider.kind()))
        .cloned()
    else {
        return refused(t.get("channels-bad-provider"));
    };
    let receiver = match provider.check_receiver(&form.receiver) {
        Ok(receiver) => receiver,
        Err(_) => {
            return refused(t.with(
                "settings-test-bad-receiver",
                "hint",
                &receiver_hint(t, provider.kind()),
            ));
        }
    };
    if !policy.allows_receiver(provider.kind(), &receiver) {
        return refused(t.with("settings-test-bad-domain", "domains", &domain_list(policy)));
    }
    let membership = &access.membership;
    // With open sign-up, an email or WhatsApp test goes only to a receiver
    // that confirmed the alerts of this organization.
    if policy.needs_confirmation(provider.kind()) {
        match confirmations::is_confirmed(
            &state.pool,
            membership.organization_id,
            provider.kind(),
            &receiver,
        )
        .await
        {
            Ok(true) => {}
            Ok(false) => return refused(t.get("settings-test-not-confirmed")),
            Err(error) => return access.server_error(&error, "cannot read a confirmation"),
        }
    }
    if let Some(answer) = limit_test_send(&state, &access) {
        return answer;
    }
    let link = format!(
        "{}/o/{}",
        state.config.public_url.trim_end_matches('/'),
        membership.slug
    );
    let message = render(&AlertInput {
        kind: AlertKind::Test,
        language: &membership.language,
        organization: &membership.name,
        details: &serde_json::json!({}),
        link: Some(&link),
    });
    let result = tokio::time::timeout(TEST_SEND_TIMEOUT, provider.send(&receiver, &message)).await;
    // The log has ids only: no receiver and no provider error (it can quote
    // the receiver).
    tracing::info!(
        target: "security",
        event = "provider_tested",
        request_id = crate::request_id::current(),
        organization_id = membership.organization_id,
        actor_id = access.session.user.id,
        provider = provider.kind(),
        result = result_name(&result),
        "a test message was sent through a provider"
    );
    let (test_notice, test_error) = match result {
        Ok(Ok(())) => (Some(t.get("settings-test-sent")), None),
        Ok(Err(error)) => {
            let error: String = error.to_string().chars().take(MAX_ERROR_CHARS).collect();
            (None, Some(t.with("settings-test-failed", "error", &error)))
        }
        Err(_) => (
            None,
            Some(t.number(
                "settings-test-timeout",
                &[(
                    "seconds",
                    i64::try_from(TEST_SEND_TIMEOUT.as_secs()).unwrap_or(i64::MAX),
                )],
            )),
        ),
    };
    let view = View {
        provider: provider.kind(),
        receiver: &form.receiver,
        test_notice,
        test_error,
        ..View::default()
    };
    render_settings(&state, &access, view, StatusCode::OK)
}
