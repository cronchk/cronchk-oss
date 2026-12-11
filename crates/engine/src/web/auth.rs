//! Sign-up, log-in, log-out and the profile page.

use askama::Template;
use axum::extract::rejection::{FormRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router, routing::get, routing::post};
use serde::Deserialize;

use crate::VERSION;
use crate::api::{Peer, requester};
use crate::client_ip::limit_key;
use crate::config::Signup;
use crate::i18n::{LANGUAGES, Translator, language};
use crate::metrics::LoginOutcome;
use crate::server::AppState;
use crate::users::{
    self, InputError, PasswordChangeError, ProfileError, SignupError, SignupInput, User,
};
use crate::web::session::{
    CurrentUser, MaybeUser, SessionUser, redirect_with_cookie, removed_cookie, session_cookie,
};
use crate::web::{Lang, error_page, error_page_for, page_with_status};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/signup", get(signup_page).post(signup))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/profile", get(profile_page).post(save_profile))
        .route("/profile/password", post(save_password))
}

/// A language choice for a form.
pub struct LanguageOption {
    pub tag: &'static str,
    pub label: String,
    pub selected: bool,
}

/// The language choices, with `selected` marked.
pub fn language_options(t: &Translator, selected: &str) -> Vec<LanguageOption> {
    LANGUAGES
        .iter()
        .map(|tag| LanguageOption {
            tag,
            label: t.get(&format!("language-{tag}")),
            selected: *tag == selected,
        })
        .collect()
}

/// True when the public URL uses https: then the cookie gets `Secure`.
pub(crate) fn secure(state: &AppState) -> bool {
    url::Url::parse(&state.config.public_url).is_ok_and(|url| url.scheme() == "https")
}

/// The log-in form again after too many attempts (429): the email and the
/// `next` path stay, so that an invitation is not lost.
fn too_many_login(t: &Translator, user: Option<&User>, email: &str, next: &str) -> Response {
    let mut response = render_login_for(
        t,
        user,
        Some("error-too-many-text"),
        email,
        next,
        StatusCode::TOO_MANY_REQUESTS,
    );
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from_static("60"));
    response
}

/// The answer for too many attempts (429, with `Retry-After: 60`). The
/// limits count by client address, by account or by user.
pub(crate) fn too_many(t: &Translator, user: Option<&User>) -> Response {
    too_many_after(t, user, 60)
}

/// The answer for too many attempts, with `Retry-After: seconds` (such as
/// for a limit for each hour).
pub(crate) fn too_many_after(t: &Translator, user: Option<&User>, seconds: u64) -> Response {
    let mut response = error_page_for(t, user, StatusCode::TOO_MANY_REQUESTS);
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(seconds));
    response
}

/// What the sign-up page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SignupView {
    /// The form: `signup = "open"`.
    Form,
    /// A person needs an invitation.
    Closed,
    /// A person needs an invitation, and the install has no user: the
    /// operator must make the first user with `cronchk create-user`.
    NoUser,
}

/// The view of the sign-up page for the sign-up mode of the install.
async fn signup_view(state: &AppState) -> Result<SignupView, sqlx::Error> {
    if state.config.signup == Signup::Open {
        return Ok(SignupView::Form);
    }
    if users::has_users(&state.pool).await? {
        Ok(SignupView::Closed)
    } else {
        Ok(SignupView::NoUser)
    }
}

/// The text key of an input error.
pub(crate) fn input_error_key(error: InputError) -> &'static str {
    match error {
        InputError::Name => "error-input-name",
        InputError::Email => "error-input-email",
        InputError::Password => "error-input-password",
        InputError::Language => "error-input-language",
        InputError::OrganizationName => "error-input-organization",
    }
}

// ---------------------------------------------------------------- Sign-up

#[derive(Template)]
#[template(path = "signup.html")]
struct SignupPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    view: SignupView,
    error: Option<String>,
    name: &'a str,
    email: &'a str,
    organization: &'a str,
    languages: Vec<LanguageOption>,
}

#[derive(Debug, Default, Deserialize)]
pub struct SignupForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    language: String,
    #[serde(default)]
    organization: String,
}

async fn signup_page(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
) -> Response {
    if session.is_some() {
        return Redirect::to("/").into_response();
    }
    let view = match signup_view(&state).await {
        Ok(view) => view,
        Err(error) => {
            tracing::error!(error = %error, "cannot read the users");
            return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let tag = t.tag();
    render_signup(&t, view, None, &SignupForm::default(), &tag, StatusCode::OK)
}

fn render_signup(
    t: &Translator,
    view: SignupView,
    error: Option<&str>,
    form: &SignupForm,
    language: &str,
    status: StatusCode,
) -> Response {
    page_with_status(
        &SignupPage {
            t,
            version: VERSION,
            user: None,
            view,
            error: error.map(|key| t.get(key)),
            name: &form.name,
            email: &form.email,
            organization: &form.organization,
            languages: language_options(t, language),
        },
        t,
        status,
    )
}

async fn signup(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    peer: Peer,
    headers: HeaderMap,
    form: Result<Form<SignupForm>, FormRejection>,
) -> Response {
    let form = match form {
        Ok(Form(form)) => form,
        // 413 for a body above the limit, else 400.
        Err(rejection) => return error_page(&t, crate::web::form_status(&rejection)),
    };
    // A user with a session does not make a second account here.
    if session.is_some() {
        return Redirect::to("/").into_response();
    }
    let client = requester(&state, peer, &headers);
    if !state.signup_limiter.allow(limit_key(client)) {
        if log_once_a_minute(&state, format!("signup:{}", limit_key(client))) {
            tracing::warn!(
                target: "security",
                event = "signup_limited",
                request_id = crate::request_id::current(),
                client = %client,
                "too many sign-ups from one client address"
            );
        }
        return too_many(&t, session.as_ref().map(|s| &s.user));
    }
    let input = SignupInput {
        name: form.name.clone(),
        email: form.email.clone(),
        password: form.password.clone(),
        language: form.language.clone(),
        organization: form.organization.clone(),
    };
    match users::sign_up(&state.pool, &input, state.config.signup).await {
        Ok(signed_up) => {
            tracing::info!(
                target: "security",
                event = "signup",
                request_id = crate::request_id::current(),
                user_id = signed_up.user.id,
                client = %client,
                "a user signed up"
            );
            redirect_with_cookie("/", session_cookie(&signed_up.token, secure(&state)))
        }
        Err(error) => {
            // Show the form again in the language that the person chose.
            let t = if LANGUAGES.contains(&form.language.as_str()) {
                t.with_language(language(&form.language))
            } else {
                t
            };
            // A closed sign-up shows its text in the page, with no error.
            let (key, status, view) = match error {
                SignupError::Input(input) => (
                    Some(input_error_key(input)),
                    StatusCode::UNPROCESSABLE_ENTITY,
                    SignupView::Form,
                ),
                SignupError::EmailTaken => (
                    Some("error-email-taken"),
                    StatusCode::CONFLICT,
                    SignupView::Form,
                ),
                SignupError::InviteOnly => match users::has_users(&state.pool).await {
                    Ok(true) => (None, StatusCode::FORBIDDEN, SignupView::Closed),
                    Ok(false) => (None, StatusCode::FORBIDDEN, SignupView::NoUser),
                    Err(error) => {
                        tracing::error!(error = %error, "cannot read the users");
                        return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
                    }
                },
                SignupError::Database(error) => {
                    tracing::error!(error = %error, "cannot sign up");
                    return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
                }
                SignupError::Hash(error) => {
                    tracing::error!(error = %error, "cannot hash a password");
                    return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
                }
            };
            let tag = form.language.clone();
            render_signup(&t, view, key, &form, &tag, status)
        }
    }
}

// ---------------------------------------------------------------- Log-in

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    error: Option<String>,
    email: &'a str,
    /// The local path to open after the log-in.
    next: &'a str,
}

/// A safe local path for the redirect after a log-in: one `/` at the start,
/// no `//` and no `\` (which a browser can read as another host), no control
/// characters, at most 512 bytes. Anything else gives `/`. Other characters
/// (such as a space) are percent-encoded, because a header value must be
/// visible ASCII.
pub fn safe_next(next: &str) -> String {
    let safe = next.starts_with('/')
        && !next.starts_with("//")
        && !next.contains('\\')
        && next.len() <= 512
        && !next.chars().any(char::is_control);
    if !safe {
        return "/".to_string();
    }
    let mut encoded = String::with_capacity(next.len());
    for byte in next.bytes() {
        if byte.is_ascii_graphic() {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[derive(Debug, Default, Deserialize)]
pub struct NextQuery {
    #[serde(default)]
    next: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct LoginForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    next: String,
}

async fn login_page(
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    query: Result<Query<NextQuery>, QueryRejection>,
) -> Response {
    let next = query.map(|Query(query)| query.next).unwrap_or_default();
    let next = safe_next(&next);
    if session.is_some() {
        return Redirect::to(&next).into_response();
    }
    render_login(&t, None, "", &next, StatusCode::OK)
}

fn render_login(
    t: &Translator,
    error: Option<&str>,
    email: &str,
    next: &str,
    status: StatusCode,
) -> Response {
    render_login_for(t, None, error, email, next, status)
}

/// The log-in page, with the navigation of a user who has a session.
fn render_login_for(
    t: &Translator,
    user: Option<&User>,
    error: Option<&str>,
    email: &str,
    next: &str,
    status: StatusCode,
) -> Response {
    page_with_status(
        &LoginPage {
            t,
            version: VERSION,
            user,
            error: error.map(|key| t.get(key)),
            email,
            next: &safe_next(next),
        },
        t,
        status,
    )
}

async fn login(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    peer: Peer,
    headers: HeaderMap,
    form: Result<Form<LoginForm>, FormRejection>,
) -> Response {
    let form = match form {
        Ok(Form(form)) => form,
        // 413 for a body above the limit, else 400.
        Err(rejection) => return error_page(&t, crate::web::form_status(&rejection)),
    };
    let client = requester(&state, peer, &headers);
    if !state.login_limiter.allow(limit_key(client)) {
        state.metrics.login_attempt(LoginOutcome::RateLimited);
        if log_once_a_minute(&state, format!("login:{}", limit_key(client))) {
            tracing::warn!(
                target: "security",
                event = "login_limited",
                request_id = crate::request_id::current(),
                reason = "client",
                client = %client,
                "too many log-ins from one client address"
            );
        }
        return too_many_login(
            &t,
            session.as_ref().map(|s| &s.user),
            &form.email,
            &form.next,
        );
    }
    let failed = |t: &Translator| {
        render_login(
            t,
            Some("login-failed"),
            &form.email,
            &form.next,
            StatusCode::UNAUTHORIZED,
        )
    };
    // No account has an email or a password this long. Refuse it before the
    // limiter keeps the email as a key.
    let account = form.email.trim().to_lowercase();
    if account.len() > users::MAX_EMAIL_BYTES || form.password.len() > users::MAX_PASSWORD_BYTES {
        // The limit of the client address applies before this line.
        state.metrics.login_attempt(LoginOutcome::BadCredentials);
        tracing::warn!(
            target: "security",
            event = "login_failed",
            request_id = crate::request_id::current(),
            reason = "too_long",
            client = %client,
            "a log-in failed"
        );
        return failed(&t);
    }
    // Also limit the attempts for each account, so that an attacker with
    // many addresses cannot guess one password without limit.
    let tag = crate::security::account_tag(&account);
    if !state.login_account_limiter.allow(account) {
        state.metrics.login_attempt(LoginOutcome::RateLimited);
        if log_once_a_minute(&state, format!("login-account:{tag}")) {
            tracing::warn!(
                target: "security",
                event = "login_limited",
                request_id = crate::request_id::current(),
                reason = "account",
                account = %tag,
                client = %client,
                "too many log-ins for one account"
            );
        }
        return too_many_login(
            &t,
            session.as_ref().map(|s| &s.user),
            &form.email,
            &form.next,
        );
    }
    let login = match users::authenticate(&state.pool, &form.email, &form.password).await {
        Ok(Some(login)) => login,
        Ok(None) => {
            state.metrics.login_attempt(LoginOutcome::BadCredentials);
            tracing::warn!(
                target: "security",
                event = "login_failed",
                request_id = crate::request_id::current(),
                account = %tag,
                client = %client,
                "a log-in failed"
            );
            return failed(&t);
        }
        Err(error) => {
            tracing::error!(error = %error, "cannot log in");
            return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    match users::create_login_session(&state.pool, &login).await {
        Ok(Some(token)) => {
            // The new session replaces the session of this browser: close the
            // old one now that the new one exists.
            if let Some(old) = &session
                && let Err(error) = users::delete_session(&state.pool, &old.token).await
            {
                tracing::error!(error = %error, "cannot close the old session");
            }
            state.metrics.login_attempt(LoginOutcome::Ok);
            tracing::info!(
                target: "security",
                event = "login_succeeded",
                request_id = crate::request_id::current(),
                user_id = login.user.id,
                client = %client,
                "a user logged in"
            );
            redirect_with_cookie(
                &safe_next(&form.next),
                session_cookie(&token, secure(&state)),
            )
        }
        // The password changed during the log-in.
        Ok(None) => {
            state.metrics.login_attempt(LoginOutcome::BadCredentials);
            failed(&t)
        }
        Err(error) => {
            tracing::error!(error = %error, "cannot open a session");
            error_page(&t, StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn logout(State(state): State<AppState>, MaybeUser(session): MaybeUser) -> Response {
    if let Some(SessionUser { token, user }) = session {
        match users::delete_session(&state.pool, &token).await {
            Ok(()) => {
                tracing::info!(
                    target: "security",
                    event = "session_closed",
                    request_id = crate::request_id::current(),
                    user_id = user.id,
                    "a user logged out"
                )
            }
            Err(error) => tracing::error!(error = %error, "cannot close a session"),
        }
    }
    redirect_with_cookie("/", removed_cookie(secure(&state)))
}

// ---------------------------------------------------------------- Profile

#[derive(Template)]
#[template(path = "profile.html")]
struct ProfilePage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    notice: Option<String>,
    error: Option<String>,
    password_error: Option<String>,
    name: &'a str,
    languages: Vec<LanguageOption>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ProfileQuery {
    saved: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ProfileForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    language: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    current: String,
    #[serde(default)]
    new: String,
}

struct ProfileMessages<'a> {
    notice: Option<&'a str>,
    error: Option<&'a str>,
    password_error: Option<&'a str>,
}

fn render_profile(
    t: &Translator,
    user: &User,
    name: &str,
    language: &str,
    messages: ProfileMessages<'_>,
    status: StatusCode,
) -> Response {
    page_with_status(
        &ProfilePage {
            t,
            version: VERSION,
            user: Some(user),
            notice: messages.notice.map(|key| t.get(key)),
            error: messages.error.map(|key| t.get(key)),
            password_error: messages.password_error.map(|key| t.get(key)),
            name,
            languages: language_options(t, language),
        },
        t,
        status,
    )
}

async fn profile_page(
    Lang(t): Lang,
    CurrentUser(session): CurrentUser,
    query: Result<Query<ProfileQuery>, QueryRejection>,
) -> Response {
    // A query that cannot be read only loses the notice.
    let query = query.map(|Query(query)| query).unwrap_or_default();
    let notice = match query.saved.as_deref() {
        Some("profile") => Some("profile-saved"),
        Some("password") => Some("profile-password-saved"),
        _ => None,
    };
    let user = &session.user;
    render_profile(
        &t,
        user,
        &user.name,
        &user.language,
        ProfileMessages {
            notice,
            error: None,
            password_error: None,
        },
        StatusCode::OK,
    )
}

async fn save_profile(
    State(state): State<AppState>,
    Lang(t): Lang,
    CurrentUser(session): CurrentUser,
    form: Result<Form<ProfileForm>, FormRejection>,
) -> Response {
    let form = match form {
        Ok(Form(form)) => form,
        // 413 for a body above the limit, else 400.
        Err(rejection) => return error_page(&t, crate::web::form_status(&rejection)),
    };
    match users::update_profile(&state.pool, session.user.id, &form.name, &form.language).await {
        Ok(()) => Redirect::to("/profile?saved=profile").into_response(),
        Err(ProfileError::Input(error)) => {
            // Keep the language that the user chose, when it is valid.
            let language = if LANGUAGES.contains(&form.language.as_str()) {
                form.language.as_str()
            } else {
                session.user.language.as_str()
            };
            render_profile(
                &t,
                &session.user,
                &form.name,
                language,
                ProfileMessages {
                    notice: None,
                    error: Some(input_error_key(error)),
                    password_error: None,
                },
                StatusCode::UNPROCESSABLE_ENTITY,
            )
        }
        Err(ProfileError::Database(error)) => {
            tracing::error!(error = %error, "cannot update a profile");
            error_page_for(&t, Some(&session.user), StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn save_password(
    State(state): State<AppState>,
    Lang(t): Lang,
    CurrentUser(session): CurrentUser,
    form: Result<Form<PasswordForm>, FormRejection>,
) -> Response {
    let form = match form {
        Ok(Form(form)) => form,
        // 413 for a body above the limit, else 400.
        Err(rejection) => return error_page(&t, crate::web::form_status(&rejection)),
    };
    // Each try checks the current password with Argon2: limit the tries of
    // each user.
    if !state.password_limiter.allow(session.user.id) {
        if log_once_a_minute(&state, format!("password:{}", session.user.id)) {
            tracing::warn!(
                target: "security",
                event = "password_change_limited",
                request_id = crate::request_id::current(),
                user_id = session.user.id,
                "too many password changes for one user"
            );
        }
        return too_many(&t, Some(&session.user));
    }
    let result =
        users::change_password(&state.pool, session.user.id, &form.current, &form.new).await;
    let key = match result {
        // All sessions are closed; this browser gets the new session.
        Ok(token) => {
            tracing::info!(
                target: "security",
                event = "password_changed",
                request_id = crate::request_id::current(),
                user_id = session.user.id,
                "a user changed the password; all sessions are closed"
            );
            return redirect_with_cookie(
                "/profile?saved=password",
                session_cookie(&token, secure(&state)),
            );
        }
        Err(PasswordChangeError::WrongPassword) => {
            tracing::warn!(
                target: "security",
                event = "password_change_failed",
                request_id = crate::request_id::current(),
                user_id = session.user.id,
                "a password change had a wrong current password"
            );
            "profile-password-wrong"
        }
        Err(PasswordChangeError::Input(error)) => input_error_key(error),
        Err(PasswordChangeError::Database(error)) => {
            tracing::error!(error = %error, "cannot change a password");
            return error_page_for(&t, Some(&session.user), StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(PasswordChangeError::Hash(error)) => {
            tracing::error!(error = %error, "cannot hash a password");
            return error_page_for(&t, Some(&session.user), StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    render_profile(
        &t,
        &session.user,
        &session.user.name,
        &session.user.language,
        ProfileMessages {
            notice: None,
            error: None,
            password_error: Some(key),
        },
        StatusCode::UNPROCESSABLE_ENTITY,
    )
}

/// True when an event of a refused request can go to the log: at most once
/// each minute for each key. The attacker sets the number of refused
/// requests, so these lines need a limit.
fn log_once_a_minute(state: &AppState, key: String) -> bool {
    state.security_log_limiter.allow(key)
}
