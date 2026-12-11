//! Organization pages: create an organization, and the `OrgAccess`
//! extractor. The organization page (`/o/{slug}`) is the dashboard, in
//! `web/dashboard.rs`.
//!
//! Each page under `/o/{slug}` takes the `OrgAccess` extractor: it needs a
//! session and a membership. A user who is not a member gets the same 404 as
//! for an organization that does not exist.

use askama::Template;
use axum::extract::rejection::FormRejection;
use axum::extract::{FromRequestParts, RawPathParams, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Form, Router};
use serde::Deserialize;

use crate::VERSION;
use crate::i18n::Translator;
use crate::orgs::{self, CreateError, Membership};
use crate::server::AppState;
use crate::users::User;
use crate::web::auth::{LanguageOption, input_error_key, language_options, too_many};
use crate::web::session::{CurrentUser, SessionUser};
use crate::web::{Lang, error_page_for, page, page_with_status};

/// The text for a user who owns the maximum number of organizations.
fn too_many_owned(t: &Translator) -> String {
    t.with(
        "org-too-many",
        "limit",
        &orgs::MAX_OWNED_ORGANIZATIONS.to_string(),
    )
}

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/organizations/new", get(new_page).post(create))
        .route("/o/{slug}", get(crate::web::dashboard::dashboard_page))
}

/// The user, the membership and the language of an organization page.
pub struct OrgAccess {
    pub session: SessionUser,
    pub membership: Membership,
    pub t: Translator,
}

impl FromRequestParts<AppState> for OrgAccess {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let CurrentUser(session) = CurrentUser::from_request_parts(parts, state).await?;
        let Ok(Lang(t)) = Lang::from_request_parts(parts, state).await;
        let not_found =
            |t: &Translator, user: &User| error_page_for(t, Some(user), StatusCode::NOT_FOUND);
        let slug = match RawPathParams::from_request_parts(parts, state).await {
            Ok(params) => params
                .iter()
                .find(|(name, _)| *name == "slug")
                .map(|(_, value)| value.to_string()),
            Err(_) => None,
        };
        let Some(slug) = slug else {
            return Err(not_found(&t, &session.user));
        };
        match orgs::membership(&state.pool, session.user.id, &slug).await {
            Ok(Some(membership)) => Ok(OrgAccess {
                session,
                membership,
                t,
            }),
            Ok(None) => Err(not_found(&t, &session.user)),
            Err(error) => {
                tracing::error!(error = %error, "cannot read a membership");
                Err(error_page_for(
                    &t,
                    Some(&session.user),
                    StatusCode::INTERNAL_SERVER_ERROR,
                ))
            }
        }
    }
}

impl OrgAccess {
    /// The 403 page for an action that the role does not allow.
    pub fn forbidden(&self) -> Response {
        self.error_page(StatusCode::FORBIDDEN)
    }

    /// The 404 page, such as for a channel of another organization.
    pub fn not_found(&self) -> Response {
        self.error_page(StatusCode::NOT_FOUND)
    }

    /// The 400 page, such as for a bad id in a path.
    pub fn bad_request(&self) -> Response {
        self.error_page(StatusCode::BAD_REQUEST)
    }

    /// The error page for a form that cannot be read: 413 for a body above
    /// the limit, else 400.
    pub fn form_error(&self, rejection: &FormRejection) -> Response {
        self.error_page(crate::web::form_status(rejection))
    }

    /// Log an error and give the 500 page.
    pub fn server_error(&self, error: &dyn std::fmt::Display, what: &str) -> Response {
        tracing::error!(error = %error, "{what}");
        self.error_page(StatusCode::INTERNAL_SERVER_ERROR)
    }

    fn error_page(&self, status: StatusCode) -> Response {
        error_page_for(&self.t, Some(&self.session.user), status)
    }
}

// ------------------------------------------------- Create an organization

#[derive(Template)]
#[template(path = "organization_new.html")]
struct NewOrganizationPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    error: Option<String>,
    name: &'a str,
    languages: Vec<LanguageOption>,
}

#[derive(Debug, Default, Deserialize)]
pub struct NewOrganizationForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    language: String,
}

async fn new_page(Lang(t): Lang, CurrentUser(session): CurrentUser) -> Response {
    let language = session.user.language.clone();
    page(
        &NewOrganizationPage {
            t: &t,
            version: VERSION,
            user: Some(&session.user),
            error: None,
            name: "",
            languages: language_options(&t, &language),
        },
        &t,
    )
}

async fn create(
    State(state): State<AppState>,
    Lang(t): Lang,
    CurrentUser(session): CurrentUser,
    form: Result<Form<NewOrganizationForm>, FormRejection>,
) -> Response {
    let user = &session.user;
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => {
            return error_page_for(&t, Some(user), crate::web::form_status(&rejection));
        }
    };
    // Check the input and the owned count first: a form with a mistake, or a
    // user at the maximum, does not use up the rate limit.
    let checked = match orgs::check_input(&form.name, &form.language) {
        Err(error) => Err(t.get(input_error_key(error))),
        Ok(_) => match orgs::owned_count(&state.pool, user.id).await {
            Ok(owned) if owned >= orgs::MAX_OWNED_ORGANIZATIONS => Err(too_many_owned(&t)),
            Ok(_) => Ok(()),
            Err(error) => {
                tracing::error!(error = %error, "cannot count the organizations of a user");
                return error_page_for(&t, Some(user), StatusCode::INTERNAL_SERVER_ERROR);
            }
        },
    };
    let error = match checked {
        Err(message) => Some(message),
        Ok(_) if !state.org_create_limiter.allow(user.id) => {
            return too_many(&t, Some(user));
        }
        Ok(_) => match orgs::create(&state.pool, user.id, &form.name, &form.language).await {
            Ok(slug) => return Redirect::to(&format!("/o/{slug}")).into_response(),
            Err(CreateError::Input(error)) => Some(t.get(input_error_key(error))),
            Err(CreateError::TooMany) => Some(too_many_owned(&t)),
            Err(CreateError::Database(error)) => {
                tracing::error!(error = %error, "cannot create an organization");
                return error_page_for(&t, Some(user), StatusCode::INTERNAL_SERVER_ERROR);
            }
        },
    };
    let language = if crate::i18n::LANGUAGES.contains(&form.language.as_str()) {
        form.language.as_str()
    } else {
        user.language.as_str()
    };
    page_with_status(
        &NewOrganizationPage {
            t: &t,
            version: VERSION,
            user: Some(user),
            error,
            name: &form.name,
            languages: language_options(&t, language),
        },
        &t,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
}
