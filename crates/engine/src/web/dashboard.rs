//! The dashboard of an organization (`/o/{slug}`): the job counts for each
//! status, then one row for each job. The page script reloads the
//! dashboard part every `REFRESH_SECONDS`.

use askama::Template;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;

use crate::VERSION;
use crate::dashboard::{self, Dashboard, JobRow, OpenRun};
use crate::i18n::Translator;
use crate::orgs::Membership;
use crate::server::AppState;
use crate::users::User;
use crate::web::orgs::OrgAccess;
use crate::web::{error_page_for, page};

/// The time between two refreshes of the dashboard.
pub const REFRESH_SECONDS: u32 = 10;

#[derive(Template)]
#[template(path = "organization.html")]
struct DashboardPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    role: String,
    refresh_seconds: u32,
    refresh_hint: String,
    counts: Vec<CountView>,
    total: String,
    jobs: Vec<JobView>,
    /// The text for jobs that the table does not show, if there are some.
    hidden: Option<String>,
    /// The URL of the ping API (`api_url`), for the page with no jobs.
    ping_url: String,
}

struct CountView {
    status: &'static str,
    label: String,
    count: i64,
}

struct JobView {
    id: i64,
    name: String,
    status: &'static str,
    status_label: String,
    last_start: String,
    last_start_title: String,
    open_runs: Vec<OpenRunView>,
    more_open: Option<String>,
    last_duration: String,
    recent: Vec<RunCell>,
    recent_label: String,
}

struct OpenRunView {
    run_id: String,
    /// `due` before the deadline, `overdue` after it.
    class: &'static str,
    text: String,
    title: String,
}

struct RunCell {
    state: String,
    label: String,
}

/// The dashboard page.
pub async fn dashboard_page(State(state): State<AppState>, access: OrgAccess) -> Response {
    let data = match dashboard::load(&state.pool, access.membership.organization_id).await {
        Ok(data) => data,
        Err(error) => {
            tracing::error!(error = %error, "cannot read the dashboard");
            return error_page_for(
                &access.t,
                Some(&access.session.user),
                StatusCode::INTERNAL_SERVER_ERROR,
            );
        }
    };
    let t = &access.t;
    let ping_url = format!("{}{}", state.config.api_url, crate::api::PING_ROUTE);
    page(&view(t, &access, &data, ping_url), t)
}

fn view<'a>(
    t: &'a Translator,
    access: &'a OrgAccess,
    data: &Dashboard,
    ping_url: String,
) -> DashboardPage<'a> {
    let counts = data
        .counts
        .iter()
        .map(|(status, count)| CountView {
            status: status.as_str(),
            label: t.get(&format!("job-status-{}", status.as_str())),
            count: *count,
        })
        .collect();
    let shown = i64::try_from(data.jobs.len()).unwrap_or(i64::MAX);
    let hidden = (data.total > shown).then(|| {
        t.number(
            "dashboard-hidden",
            &[("shown", shown), ("total", data.total)],
        )
    });
    DashboardPage {
        t,
        version: VERSION,
        user: Some(&access.session.user),
        membership: &access.membership,
        role: t.get(&format!("role-{}", access.membership.role.as_str())),
        refresh_seconds: REFRESH_SECONDS,
        refresh_hint: t.number(
            "dashboard-refresh-hint",
            &[("seconds", i64::from(REFRESH_SECONDS))],
        ),
        counts,
        total: t.number("dashboard-total", &[("count", data.total)]),
        jobs: data.jobs.iter().map(|job| job_view(t, job)).collect(),
        hidden,
        ping_url,
    }
}

fn job_view(t: &Translator, job: &JobRow) -> JobView {
    let (last_start, last_start_title) = match &job.last_start {
        Some((ago, utc)) => (
            t.with("dashboard-ago", "time", &span(*ago)),
            t.with("dashboard-start-title", "time", utc),
        ),
        None => ("—".to_string(), String::new()),
    };
    let shown = i64::try_from(job.open_runs.len()).unwrap_or(i64::MAX);
    let more_open = (job.open_count > shown)
        .then(|| t.number("dashboard-more-open", &[("count", job.open_count - shown)]));
    let recent_count = i64::try_from(job.recent.len()).unwrap_or(i64::MAX);
    JobView {
        id: job.id,
        name: job.name.clone(),
        status: job.status.as_str(),
        status_label: t.get(&format!("job-status-{}", job.status.as_str())),
        last_start,
        last_start_title,
        open_runs: job
            .open_runs
            .iter()
            .map(|run| open_run_view(t, run))
            .collect(),
        more_open,
        last_duration: job.last_duration.map_or_else(|| "—".to_string(), span),
        recent: job
            .recent
            .iter()
            .map(|state| RunCell {
                state: state.clone(),
                label: t.get(&format!("job-status-{state}")),
            })
            .collect(),
        recent_label: t.number("dashboard-recent-label", &[("count", recent_count)]),
    }
}

fn open_run_view(t: &Translator, run: &OpenRun) -> OpenRunView {
    let (class, text) = if run.due_in >= 0 {
        ("due", t.with("dashboard-due-in", "time", &span(run.due_in)))
    } else {
        (
            "overdue",
            t.with("dashboard-late-by", "time", &span(-run.due_in)),
        )
    };
    OpenRunView {
        run_id: run.run_id.clone(),
        class,
        text,
        title: t.with("dashboard-deadline-title", "time", &run.deadline_utc),
    }
}

/// A short text for a number of seconds, such as `45 s`, `12 min`,
/// `3 h 5 min` or `2 d 4 h`. The units are the same in each language of
/// the webapp.
pub fn span(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86_400);
    let with_rest = |big: i64, big_unit: &str, rest: i64, rest_unit: &str| {
        if rest == 0 {
            format!("{big} {big_unit}")
        } else {
            format!("{big} {big_unit} {rest} {rest_unit}")
        }
    };
    if seconds < 60 {
        format!("{seconds} s")
    } else if seconds < 3600 {
        with_rest(minutes, "min", seconds % 60, "s")
    } else if seconds < 86_400 {
        with_rest(hours, "h", minutes % 60, "min")
    } else {
        with_rest(days, "d", hours % 24, "h")
    }
}

#[cfg(test)]
mod tests {
    use super::span;

    #[test]
    fn spans() {
        for (seconds, text) in [
            (-5, "0 s"),
            (0, "0 s"),
            (59, "59 s"),
            (60, "1 min"),
            (61, "1 min 1 s"),
            (3599, "59 min 59 s"),
            (3600, "1 h"),
            (3660, "1 h 1 min"),
            (86_399, "23 h 59 min"),
            (86_400, "1 d"),
            (90_000, "1 d 1 h"),
        ] {
            assert_eq!(span(seconds), text, "{seconds}");
        }
    }
}
