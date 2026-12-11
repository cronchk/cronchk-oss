//! The job page (run history, open runs, settings, pause, resume, delete)
//! and the alert log of an organization.

use askama::Template;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, FormRejection, PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use serde::Deserialize;

use crate::VERSION;
use crate::channels::{self, Channel};
use crate::i18n::Translator;
use crate::jobs::{self, Alert, JobError, JobPage, Run};
use crate::orgs::Membership;
use crate::runs::ALARM_LIMITS;
use crate::server::AppState;
use crate::users::User;
use crate::web::channels::provider_label;
use crate::web::dashboard::span;
use crate::web::orgs::OrgAccess;
use crate::web::{error_page_for, page};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/o/{slug}/jobs/{job_id}", get(job_page))
        .route("/o/{slug}/jobs/{job_id}/pause", post(pause))
        .route("/o/{slug}/jobs/{job_id}/resume", post(resume))
        .route("/o/{slug}/jobs/{job_id}/settings", post(save_settings))
        .route("/o/{slug}/jobs/{job_id}/delete", post(delete))
        .route("/o/{slug}/jobs/{job_id}/channels", post(save_channels))
        .route(
            "/o/{slug}/jobs/{job_id}/runs/{run}/remove",
            post(remove_run),
        )
        .route("/o/{slug}/alerts", get(alert_log))
}

fn error_page(access: &OrgAccess, status: StatusCode) -> Response {
    error_page_for(&access.t, Some(&access.session.user), status)
}

fn server_error(access: &OrgAccess, error: &dyn std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %error, "{what}");
    error_page(access, StatusCode::INTERNAL_SERVER_ERROR)
}

/// The answer for a failed job change.
fn change_error(access: &OrgAccess, job_error: &JobError) -> Response {
    match job_error {
        JobError::Forbidden => error_page(access, StatusCode::FORBIDDEN),
        JobError::NotFound => error_page(access, StatusCode::NOT_FOUND),
        JobError::Invalid(_) => error_page(access, StatusCode::BAD_REQUEST),
        // `remove_run` shows the job page again for this error.
        JobError::RunClosed => error_page(access, StatusCode::BAD_REQUEST),
        JobError::Database(_) | JobError::Internal(_) => {
            server_error(access, job_error, "cannot change a job")
        }
    }
}

fn job_url(access: &OrgAccess, job_id: i64) -> String {
    format!("/o/{}/jobs/{job_id}", access.membership.slug)
}

// --------------------------------------------------------------- Job page

#[derive(Template)]
#[template(path = "job.html")]
struct JobTemplate<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    can_manage: bool,
    job_id: i64,
    name: String,
    status: &'static str,
    status_label: String,
    paused: bool,
    expected: String,
    alarm_limit: i32,
    alarm_limits: Vec<i32>,
    recovery_notice: bool,
    open_runs: Vec<RunView>,
    more_open: Option<String>,
    history: Vec<RunView>,
    older: Option<i64>,
    /// True on an older page: show a link to the newest runs.
    paged: bool,
    /// The routing: the channels of the organization, and who can change it.
    can_route: bool,
    channels: Vec<ChannelChoice>,
    /// The names of the default channels (for a job with no channel).
    default_channels: String,
    /// True when the job selected channels and each of them is off: its
    /// alerts go nowhere.
    channels_all_off: bool,
    /// The text of a notice after a form, if any.
    notice: Option<String>,
}

struct ChannelChoice {
    id: i64,
    name: String,
    provider: String,
    selected: bool,
    is_default: bool,
    enabled: bool,
}

struct RunView {
    number: i64,
    run_id: String,
    state: String,
    state_label: String,
    open: bool,
    started: String,
    started_title: String,
    deadline: String,
    deadline_title: String,
    overdue: bool,
    duration: String,
    host: String,
    tags: String,
    message: String,
    exit_code: String,
    alarms: i32,
}

#[derive(Deserialize)]
struct PageQuery {
    before: Option<i64>,
    /// A notice after a form, such as `channels-invalid`.
    notice: Option<String>,
}

async fn job_page(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    query: Result<Query<PageQuery>, QueryRejection>,
) -> Response {
    let (Ok(Path((_, job_id))), Ok(Query(query))) = (path, query) else {
        return error_page(&access, StatusCode::BAD_REQUEST);
    };
    let data = match jobs::load_page(
        &state.pool,
        access.membership.organization_id,
        job_id,
        query.before,
    )
    .await
    {
        Ok(Some(data)) => data,
        Ok(None) => return error_page(&access, StatusCode::NOT_FOUND),
        Err(error) => return server_error(&access, &error, "cannot read a job"),
    };
    let channels = match channels::list(&state.pool, access.membership.organization_id).await {
        Ok(channels) => channels,
        Err(error) => return server_error(&access, &error, "cannot read the channels"),
    };
    let t = &access.t;
    let mut view = job_view(t, &access, &data, &channels, query.before.is_some());
    // Only known notices: the query cannot put text on the page.
    view.notice = match query.notice.as_deref() {
        Some("channels-invalid") => Some(t.get("job-channels-invalid")),
        _ => None,
    };
    page(&view, t)
}

fn job_view<'a>(
    t: &'a Translator,
    access: &'a OrgAccess,
    data: &JobPage,
    channels: &[Channel],
    paged: bool,
) -> JobTemplate<'a> {
    let job = &data.job;
    let status = if job.paused {
        "paused"
    } else {
        match job.status.as_str() {
            "late" => "late",
            "failed" => "failed",
            "running" => "running",
            "ok" => "ok",
            _ => "new",
        }
    };
    let listed = i64::try_from(data.open_runs.len()).unwrap_or(i64::MAX);
    JobTemplate {
        t,
        version: VERSION,
        user: Some(&access.session.user),
        membership: &access.membership,
        can_manage: access.membership.role.can_manage_jobs(),
        job_id: job.id,
        name: job.name.clone(),
        status,
        status_label: t.get(&format!("job-status-{status}")),
        paused: job.paused,
        // 0: no start gave a duration yet (a success or fail made the job).
        expected: if job.expected_duration_seconds > 0 {
            span(i64::from(job.expected_duration_seconds))
        } else {
            "—".to_string()
        },
        alarm_limit: job.alarm_limit,
        alarm_limits: ALARM_LIMITS.collect(),
        recovery_notice: job.recovery_notice,
        open_runs: data.open_runs.iter().map(|run| run_view(t, run)).collect(),
        more_open: (data.open_count > listed).then(|| {
            t.number(
                "dashboard-more-open",
                &[("count", data.open_count - listed)],
            )
        }),
        history: data.history.iter().map(|run| run_view(t, run)).collect(),
        older: data.older,
        paged,
        can_route: access.membership.role.can_manage_channels(),
        channels: channels
            .iter()
            .map(|channel| ChannelChoice {
                id: channel.id,
                name: channel.name.clone(),
                provider: provider_label(t, &channel.provider),
                selected: data.channel_ids.contains(&channel.id),
                is_default: channel.is_default,
                enabled: channel.enabled,
            })
            .collect(),
        default_channels: channels
            .iter()
            .filter(|channel| channel.is_default && channel.enabled)
            .map(|channel| channel.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        channels_all_off: {
            // A selected channel that is gone (deleted after the job read)
            // does not count.
            let selected: Vec<&Channel> = channels
                .iter()
                .filter(|channel| data.channel_ids.contains(&channel.id))
                .collect();
            !selected.is_empty() && selected.iter().all(|channel| !channel.enabled)
        },
        notice: None,
    }
}

fn run_view(t: &Translator, run: &Run) -> RunView {
    let overdue = run.open && run.due_in < 0;
    let deadline = if !run.open {
        String::new()
    } else if overdue {
        t.with("dashboard-late-by", "time", &span(-run.due_in))
    } else {
        t.with("dashboard-due-in", "time", &span(run.due_in))
    };
    RunView {
        number: run.number,
        run_id: run.run_id.clone(),
        state: run.state.clone(),
        state_label: t.get(&format!("job-status-{}", run.state)),
        open: run.open,
        started: t.with("dashboard-ago", "time", &span(run.started_ago)),
        started_title: t.with("dashboard-start-title", "time", &run.started_utc),
        deadline,
        deadline_title: t.with("dashboard-deadline-title", "time", &run.deadline_utc),
        overdue,
        duration: run.duration.map_or_else(String::new, span),
        host: run.host.clone(),
        tags: run.tags.join(", "),
        message: run.message.clone(),
        exit_code: run
            .exit_code
            .map_or_else(String::new, |code| code.to_string()),
        alarms: run.alarm_count,
    }
}

// ------------------------------------------------------------ Job changes

/// The role check of a job change in the request. The store function checks
/// the role again in its transaction.
fn check_role(access: &OrgAccess) -> Result<(), Response> {
    if access.membership.role.can_manage_jobs() {
        Ok(())
    } else {
        Err(error_page(access, StatusCode::FORBIDDEN))
    }
}

/// The job of a job change from the path, and the role check.
fn change_target(
    access: &OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Result<i64, Response> {
    let Ok(Path((_, job_id))) = path else {
        return Err(error_page(access, StatusCode::BAD_REQUEST));
    };
    check_role(access)?;
    Ok(job_id)
}

async fn pause(
    state: State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    set_paused(state, access, path, true).await
}

async fn resume(
    state: State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    set_paused(state, access, path, false).await
}

async fn set_paused(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    paused: bool,
) -> Response {
    let job_id = match change_target(&access, path) {
        Ok(job_id) => job_id,
        Err(response) => return response,
    };
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match jobs::set_paused(&state.pool, organization_id, actor_id, job_id, paused).await {
        Ok(changed) => {
            if changed {
                tracing::info!(
                    target: "security",
                    event = if paused { "job_paused" } else { "job_resumed" },
                    request_id = crate::request_id::current(),
                    organization_id,
                    actor_id,
                    job_id,
                    "a job was paused or resumed"
                );
            }
            Redirect::to(&job_url(&access, job_id)).into_response()
        }
        Err(job_error) => change_error(&access, &job_error),
    }
}

#[derive(Deserialize)]
struct SettingsForm {
    #[serde(default)]
    alarm_limit: String,
    /// A checkbox: present when checked.
    recovery_notice: Option<String>,
}

async fn save_settings(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    form: Result<Form<SettingsForm>, FormRejection>,
) -> Response {
    let job_id = match change_target(&access, path) {
        Ok(job_id) => job_id,
        Err(response) => return response,
    };
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return error_page(&access, crate::web::form_status(&rejection)),
    };
    // The page offers only valid values: another value is a bad request.
    let Ok(alarm_limit) = form.alarm_limit.trim().parse::<i32>() else {
        return error_page(&access, StatusCode::BAD_REQUEST);
    };
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    let recovery_notice = form.recovery_notice.is_some();
    match jobs::save_settings(
        &state.pool,
        organization_id,
        actor_id,
        job_id,
        alarm_limit,
        recovery_notice,
    )
    .await
    {
        Ok(changed) => {
            if changed {
                tracing::info!(
                    target: "security",
                    event = "job_settings_changed",
                    request_id = crate::request_id::current(),
                    organization_id,
                    actor_id,
                    job_id,
                    alarm_limit,
                    recovery_notice,
                    "the settings of a job changed"
                );
            }
            Redirect::to(&job_url(&access, job_id)).into_response()
        }
        Err(job_error) => change_error(&access, &job_error),
    }
}

async fn delete(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let job_id = match change_target(&access, path) {
        Ok(job_id) => job_id,
        Err(response) => return response,
    };
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match jobs::delete(&state.pool, organization_id, actor_id, job_id).await {
        Ok(()) => {
            tracing::info!(
                target: "security",
                event = "job_deleted",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                job_id,
                "a job was deleted"
            );
            Redirect::to(&format!("/o/{}", access.membership.slug)).into_response()
        }
        Err(job_error) => change_error(&access, &job_error),
    }
}

async fn remove_run(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, job_id, run_number))) = path else {
        return error_page(&access, StatusCode::BAD_REQUEST);
    };
    if let Err(response) = check_role(&access) {
        return response;
    }
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match jobs::remove_run(&state.pool, organization_id, actor_id, job_id, run_number).await {
        Ok(()) => {
            tracing::info!(
                target: "security",
                event = "run_removed",
                request_id = crate::request_id::current(),
                organization_id,
                actor_id,
                job_id,
                run_number,
                "an open run was removed"
            );
            Redirect::to(&job_url(&access, job_id)).into_response()
        }
        // Another user or a success closed the run first: show the page.
        Err(JobError::RunClosed) => Redirect::to(&job_url(&access, job_id)).into_response(),
        Err(job_error) => change_error(&access, &job_error),
    }
}

// ---------------------------------------------------------------- Routing

/// Save the channels of a job. The form sends one `channel` field for each
/// selected channel, so the handler reads the body itself (the `Form`
/// extractor cannot read a repeated field). The body limit of the webapp
/// applies.
async fn save_channels(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let Ok(Path((_, job_id))) = path else {
        return error_page(&access, StatusCode::BAD_REQUEST);
    };
    if !access.membership.role.can_manage_channels() {
        return error_page(&access, StatusCode::FORBIDDEN);
    }
    let body = match body {
        Ok(body) => body,
        Err(rejection) => return error_page(&access, rejection.status()),
    };
    let is_form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|kind| {
            kind.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !is_form {
        return error_page(&access, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let mut channel_ids = Vec::new();
    for (key, value) in url::form_urlencoded::parse(&body) {
        if key == "channel" {
            let Ok(id) = value.parse::<i64>() else {
                return error_page(&access, StatusCode::BAD_REQUEST);
            };
            channel_ids.push(id);
        }
    }
    channel_ids.sort_unstable();
    channel_ids.dedup();
    let organization_id = access.membership.organization_id;
    let actor_id = access.session.user.id;
    match jobs::set_channels(&state.pool, organization_id, actor_id, job_id, &channel_ids).await {
        Ok(changed) => {
            if changed {
                tracing::info!(
                    target: "security",
                    event = "job_channels_changed",
                    request_id = crate::request_id::current(),
                    organization_id,
                    actor_id,
                    job_id,
                    channels = channel_ids.len(),
                    "the channels of a job changed"
                );
            }
            Redirect::to(&job_url(&access, job_id)).into_response()
        }
        // A channel that is gone (deleted after the page loaded), or too
        // many channels: show the job page again with a notice.
        Err(JobError::Invalid(_)) => Redirect::to(&format!(
            "{}?notice=channels-invalid",
            job_url(&access, job_id)
        ))
        .into_response(),
        Err(job_error) => change_error(&access, &job_error),
    }
}

// -------------------------------------------------------------- Alert log

#[derive(Template)]
#[template(path = "alerts.html")]
struct AlertsTemplate<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    alerts: Vec<AlertView>,
    size: String,
}

struct AlertView {
    kind: String,
    kind_class: String,
    created: String,
    created_title: String,
    job_id: Option<i64>,
    job_name: String,
    run_id: String,
    /// The text for an alert with no deliveries: no channel, or the daily
    /// delivery limit.
    no_deliveries: String,
    deliveries: Vec<DeliveryView>,
}

struct DeliveryView {
    channel: String,
    provider: String,
    receiver: String,
    status: String,
    status_label: String,
    attempts: String,
    last_error: String,
}

async fn alert_log(State(state): State<AppState>, access: OrgAccess) -> Response {
    let alerts = match jobs::alert_log(&state.pool, access.membership.organization_id).await {
        Ok(alerts) => alerts,
        Err(error) => return server_error(&access, &error, "cannot read the alert log"),
    };
    let t = &access.t;
    page(
        &AlertsTemplate {
            t,
            version: VERSION,
            user: Some(&access.session.user),
            membership: &access.membership,
            alerts: alerts.iter().map(|alert| alert_view(t, alert)).collect(),
            size: t.number(
                "alerts-size",
                &[
                    ("count", i64::try_from(alerts.len()).unwrap_or(i64::MAX)),
                    ("limit", jobs::ALERT_LOG_SIZE),
                ],
            ),
        },
        t,
    )
}

fn alert_view(t: &Translator, alert: &Alert) -> AlertView {
    let kind = match (alert.kind.as_str(), alert.alarm_number) {
        ("late", Some(number)) => t.number("alerts-kind-late", &[("number", i64::from(number))]),
        ("failed", _) => t.get("alerts-kind-failed"),
        ("recovered", _) => t.get("alerts-kind-recovered"),
        _ => t.get("alerts-kind-test"),
    };
    let kind_class = match alert.kind.as_str() {
        "late" => "late",
        "failed" => "failed",
        "recovered" => "ok",
        _ => "new",
    };
    AlertView {
        kind,
        kind_class: kind_class.to_string(),
        created: t.with("dashboard-ago", "time", &span(alert.created_ago)),
        created_title: t.with("alerts-time-title", "time", &alert.created_utc),
        job_id: alert.job_id,
        job_name: alert.job_name.clone().unwrap_or_default(),
        run_id: alert.run_id.clone().unwrap_or_default(),
        no_deliveries: if alert.delivery_limited {
            t.get("alerts-delivery-limited")
        } else {
            t.get("alerts-no-deliveries")
        },
        deliveries: alert
            .deliveries
            .iter()
            .map(|delivery| DeliveryView {
                channel: delivery.channel_name.clone(),
                provider: delivery.provider.clone(),
                receiver: delivery.receiver.clone(),
                status: delivery.status.clone(),
                status_label: t.get(&format!("delivery-status-{}", delivery.status)),
                attempts: t.number(
                    "alerts-attempts",
                    &[("count", i64::from(delivery.attempts))],
                ),
                last_error: delivery.last_error.clone(),
            })
            .collect(),
    }
}
