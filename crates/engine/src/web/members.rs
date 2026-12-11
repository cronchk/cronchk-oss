//! The members page (members and invitations), the accept page of an
//! invitation and the API keys page.

use askama::Template;
use axum::extract::rejection::{FormRejection, PathRejection};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::VERSION;
use crate::api::{Peer, requester};
use crate::api_keys::{self, ApiKey, KeyError};
use crate::client_ip::limit_key;
use crate::i18n::{LANGUAGES, Translator};
use crate::members::{
    self, AcceptError, InviteError, InvitedSignup, MemberError, PendingInvitation,
};
use crate::orgs::{Membership, Role};
use crate::server::AppState;
use crate::users::User;
use crate::web::auth::{LanguageOption, input_error_key, language_options, secure, too_many};
use crate::web::orgs::OrgAccess;
use crate::web::session::{MaybeUser, redirect_with_cookie, session_cookie};
use crate::web::{Lang, error_page_for, page_with_status};

/// The routes of this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/o/{slug}/members", get(members_page))
        .route("/o/{slug}/members/{user_id}/role", post(change_role))
        .route("/o/{slug}/members/{user_id}/remove", post(remove_member))
        .route("/o/{slug}/leave", post(leave))
        .route("/o/{slug}/invitations", post(invite))
        .route("/o/{slug}/invitations/{id}/revoke", post(revoke_invitation))
        .route("/invite/{token}", get(invitation_page).post(accept))
        .route("/invite/{token}/signup", post(invited_signup))
        .route("/o/{slug}/keys", get(keys_page).post(create_key))
        .route("/o/{slug}/keys/{id}/revoke", post(revoke_key))
}

/// A time for a page: `2026-12-10 14:05 UTC`.
pub fn show_time(time: &DateTime<Utc>) -> String {
    time.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// The 403 page for an action that the role does not allow.
fn forbidden(access: &OrgAccess) -> Response {
    error_page_for(&access.t, Some(&access.session.user), StatusCode::FORBIDDEN)
}

fn server_error(access: &OrgAccess, error: &dyn std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %error, "{what}");
    error_page_for(
        &access.t,
        Some(&access.session.user),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
}

/// The error page for a form that cannot be read: 413 for a body above the
/// limit, else 400.
fn form_error(access: &OrgAccess, rejection: &FormRejection) -> Response {
    error_page_for(
        &access.t,
        Some(&access.session.user),
        crate::web::form_status(rejection),
    )
}

fn bad_request(access: &OrgAccess) -> Response {
    error_page_for(
        &access.t,
        Some(&access.session.user),
        StatusCode::BAD_REQUEST,
    )
}

// ------------------------------------------------------------- Members page

/// A member row of the page.
struct MemberRow {
    user_id: i64,
    name: String,
    email: String,
    role: Role,
    role_label: String,
    joined: String,
    is_me: bool,
}

/// An invitation row of the page.
struct InvitationRow {
    id: i64,
    email: String,
    role_label: String,
    expires: String,
}

#[derive(Template)]
#[template(path = "members.html")]
struct MembersPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    members: Vec<MemberRow>,
    invitations: Vec<InvitationRow>,
    can_invite: bool,
    can_manage: bool,
    roles: Vec<(&'static str, String)>,
    invite_roles: Vec<(&'static str, String)>,
    notice: Option<String>,
    error: Option<String>,
    /// The link of a new invitation (shown one time).
    invitation_link: Option<String>,
}

/// The messages of the members page.
#[derive(Default)]
struct PageMessages {
    notice: Option<String>,
    error: Option<String>,
    invitation_link: Option<String>,
}

fn role_label(t: &Translator, role: Role) -> String {
    t.get(&format!("role-{}", role.as_str()))
}

async fn render_members(
    state: &AppState,
    access: &OrgAccess,
    messages: PageMessages,
    status: StatusCode,
) -> Response {
    let t = &access.t;
    let organization_id = access.membership.organization_id;
    let role = access.membership.role;
    let members = match members::list(&state.pool, organization_id).await {
        Ok(members) => members,
        Err(error) => return server_error(access, &error, "cannot read the members"),
    };
    let invitations: Vec<PendingInvitation> = if role.can_invite() {
        match members::pending_invitations(&state.pool, organization_id).await {
            Ok(invitations) => invitations,
            Err(error) => return server_error(access, &error, "cannot read the invitations"),
        }
    } else {
        Vec::new()
    };
    let me = access.session.user.id;
    page_with_status(
        &MembersPage {
            t,
            version: VERSION,
            user: Some(&access.session.user),
            membership: &access.membership,
            members: members
                .into_iter()
                .map(|member| MemberRow {
                    user_id: member.user_id,
                    role_label: role_label(t, member.role),
                    joined: show_time(&member.joined_at),
                    is_me: member.user_id == me,
                    name: member.name,
                    email: member.email,
                    role: member.role,
                })
                .collect(),
            invitations: invitations
                .into_iter()
                .map(|invitation| InvitationRow {
                    id: invitation.id,
                    email: invitation.email,
                    role_label: role_label(t, invitation.role),
                    expires: show_time(&invitation.expires_at),
                })
                .collect(),
            can_invite: role.can_invite(),
            can_manage: role.can_manage_members(),
            roles: [Role::Owner, Role::Admin, Role::Member]
                .into_iter()
                .map(|role| (role.as_str(), role_label(t, role)))
                .collect(),
            invite_roles: [Role::Member, Role::Admin]
                .into_iter()
                .map(|role| (role.as_str(), role_label(t, role)))
                .collect(),
            notice: messages.notice,
            error: messages.error,
            invitation_link: messages.invitation_link,
        },
        t,
        status,
    )
}

async fn members_page(State(state): State<AppState>, access: OrgAccess) -> Response {
    render_members(&state, &access, PageMessages::default(), StatusCode::OK).await
}

/// The text key of a member error.
fn member_error_key(error: &MemberError) -> &'static str {
    match error {
        MemberError::LastOwner => "members-last-owner",
        MemberError::Forbidden => "error-forbidden-text",
        MemberError::TooManyOwned => "members-too-many-owned",
        MemberError::NotMember => "members-not-member",
        MemberError::BadRole => "members-bad-role",
        MemberError::Database(_) => "error-internal-text",
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct RoleForm {
    #[serde(default)]
    role: String,
}

async fn change_role(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
    form: Result<Form<RoleForm>, FormRejection>,
) -> Response {
    let Ok(Path((_, user_id))) = path else {
        return bad_request(&access);
    };
    if !access.membership.role.can_manage_members() {
        return forbidden(&access);
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return form_error(&access, &rejection),
    };
    let result = members::change_role(
        &state.pool,
        access.membership.organization_id,
        access.session.user.id,
        user_id,
        &form.role,
    )
    .await;
    // Log only a real change (the same role again changes nothing).
    if let Ok(true) = result {
        tracing::info!(
            target: "security",
            event = "role_changed",
            request_id = crate::request_id::current(),
            organization_id = access.membership.organization_id,
            actor_id = access.session.user.id,
            user_id,
            role = %form.role,
            "a member role changed"
        );
    }
    member_result(&state, &access, result.map(|_| ())).await
}

async fn remove_member(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, user_id))) = path else {
        return bad_request(&access);
    };
    if !access.membership.role.can_manage_members() {
        return forbidden(&access);
    }
    let result = members::remove(
        &state.pool,
        access.membership.organization_id,
        access.session.user.id,
        user_id,
    )
    .await;
    if result.is_ok() {
        tracing::info!(target: "security", event = "member_removed", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, actor_id = access.session.user.id, user_id, "a member was removed");
    }
    // A user who removes themselves is not a member any more.
    if result.is_ok() && user_id == access.session.user.id {
        return Redirect::to("/").into_response();
    }
    member_result(&state, &access, result).await
}

/// After a member change: back to the members page, or the page with the
/// error.
async fn member_result(
    state: &AppState,
    access: &OrgAccess,
    result: Result<(), MemberError>,
) -> Response {
    match result {
        Ok(()) => Redirect::to(&format!("/o/{}/members", access.membership.slug)).into_response(),
        Err(MemberError::Forbidden) => forbidden(access),
        Err(MemberError::Database(error)) => server_error(access, &error, "cannot change a member"),
        Err(error) => {
            let messages = PageMessages {
                error: Some(access.t.get(member_error_key(&error))),
                ..PageMessages::default()
            };
            render_members(state, access, messages, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

async fn leave(State(state): State<AppState>, access: OrgAccess) -> Response {
    match members::remove(
        &state.pool,
        access.membership.organization_id,
        access.session.user.id,
        access.session.user.id,
    )
    .await
    {
        Ok(()) => {
            tracing::info!(target: "security", event = "member_left", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, user_id = access.session.user.id, "a member left");
            Redirect::to("/").into_response()
        }
        Err(MemberError::Database(error)) => server_error(&access, &error, "cannot leave"),
        Err(error) => {
            let messages = PageMessages {
                error: Some(access.t.get(member_error_key(&error))),
                ..PageMessages::default()
            };
            render_members(&state, &access, messages, StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

// --------------------------------------------------------------- Invitations

#[derive(Debug, Default, Deserialize)]
pub struct InviteForm {
    #[serde(default)]
    email: String,
    #[serde(default)]
    role: String,
}

async fn invite(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<InviteForm>, FormRejection>,
) -> Response {
    if !access.membership.role.can_invite() {
        return forbidden(&access);
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return form_error(&access, &rejection),
    };
    let result = members::invite(
        &state.pool,
        access.membership.organization_id,
        access.session.user.id,
        &form.email,
        &form.role,
    )
    .await;
    let messages = match result {
        // Show the link one time: the database keeps only its hash.
        Ok(token) => {
            tracing::info!(target: "security", event = "invitation_created", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, actor_id = access.session.user.id, role = %form.role, "an invitation was made");
            PageMessages {
                notice: Some(access.t.get("members-invited")),
                invitation_link: Some(format!(
                    "{}/invite/{token}",
                    state.config.public_url.trim_end_matches('/')
                )),
                ..PageMessages::default()
            }
        }
        Err(InviteError::Database(error)) => return server_error(&access, &error, "cannot invite"),
        Err(InviteError::Forbidden) => return forbidden(&access),
        Err(error) => {
            let key = match error {
                InviteError::Input(error) => input_error_key(error),
                InviteError::BadRole => "members-bad-role",
                InviteError::AlreadyMember => "members-already-member",
                InviteError::TooMany => "members-too-many-invitations",
                InviteError::Database(_) | InviteError::Forbidden => "error-internal-text",
            };
            let messages = PageMessages {
                error: Some(access.t.get(key)),
                ..PageMessages::default()
            };
            return render_members(&state, &access, messages, StatusCode::UNPROCESSABLE_ENTITY)
                .await;
        }
    };
    render_members(&state, &access, messages, StatusCode::OK).await
}

async fn revoke_invitation(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, id))) = path else {
        return bad_request(&access);
    };
    if !access.membership.role.can_invite() {
        return forbidden(&access);
    }
    match members::revoke_invitation(&state.pool, access.membership.organization_id, id).await {
        Ok(revoked) => {
            if revoked {
                tracing::info!(target: "security", event = "invitation_revoked", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, actor_id = access.session.user.id, invitation_id = id, "an invitation was revoked");
            }
            Redirect::to(&format!("/o/{}/members", access.membership.slug)).into_response()
        }
        Err(error) => server_error(&access, &error, "cannot revoke an invitation"),
    }
}

// ---------------------------------------------------------------- Accept page

/// What the accept page shows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AcceptView {
    /// A user with the right email: a button to join.
    Join,
    /// A user with another email.
    OtherEmail,
    /// No session, and the email has an account: log in first.
    LogIn,
    /// No session, and no account: the sign-up form.
    SignUp,
}

#[derive(Template)]
#[template(path = "invite.html")]
struct InvitationPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    token: &'a str,
    organization: &'a str,
    email: &'a str,
    role_label: String,
    view: AcceptView,
    error: Option<String>,
    name: &'a str,
    languages: Vec<LanguageOption>,
}

impl InvitationPage<'_> {
    fn is_join(&self) -> bool {
        self.view == AcceptView::Join
    }
    fn is_other_email(&self) -> bool {
        self.view == AcceptView::OtherEmail
    }
    fn is_log_in(&self) -> bool {
        self.view == AcceptView::LogIn
    }
    fn is_sign_up(&self) -> bool {
        self.view == AcceptView::SignUp
    }
}

async fn invitation_page(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    Path(token): Path<String>,
) -> Response {
    if !members::is_token_format(&token) {
        return error_page_for(&t, session.as_ref().map(|s| &s.user), StatusCode::NOT_FOUND);
    }
    render_invitation(
        &state,
        &t,
        session.as_ref().map(|s| &s.user),
        &token,
        None,
        "",
        StatusCode::OK,
    )
    .await
}

async fn render_invitation(
    state: &AppState,
    t: &Translator,
    user: Option<&User>,
    token: &str,
    error: Option<&str>,
    name: &str,
    status: StatusCode,
) -> Response {
    let invitation = match members::find_invitation(&state.pool, token).await {
        Ok(Some(invitation)) => invitation,
        Ok(None) => return error_page_for(t, user, StatusCode::NOT_FOUND),
        Err(error) => {
            tracing::error!(error = %error, "cannot read an invitation");
            return error_page_for(t, user, StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    let view = match user {
        Some(user) if user.email == invitation.email => AcceptView::Join,
        Some(_) => AcceptView::OtherEmail,
        None => {
            let exists = sqlx::query_scalar!(
                "SELECT EXISTS (SELECT 1 FROM users WHERE email = $1) AS \"exists!\"",
                invitation.email
            )
            .fetch_one(&state.pool)
            .await;
            match exists {
                Ok(true) => AcceptView::LogIn,
                Ok(false) => AcceptView::SignUp,
                Err(error) => {
                    tracing::error!(error = %error, "cannot read the users");
                    return error_page_for(t, user, StatusCode::INTERNAL_SERVER_ERROR);
                }
            }
        }
    };
    let tag = t.tag();
    page_with_status(
        &InvitationPage {
            t,
            version: VERSION,
            user,
            token,
            organization: &invitation.organization_name,
            email: &invitation.email,
            role_label: role_label(t, invitation.role),
            view,
            error: error.map(|key| t.get(key)),
            name,
            languages: language_options(t, &tag),
        },
        t,
        status,
    )
}

async fn accept(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    Path(token): Path<String>,
) -> Response {
    // The token goes into a redirect header: check its form first.
    if !members::is_token_format(&token) {
        return error_page_for(&t, session.as_ref().map(|s| &s.user), StatusCode::NOT_FOUND);
    }
    let Some(session) = session else {
        // The invitation page shows the log-in or the sign-up, as needed.
        return Redirect::to(&format!("/invite/{token}")).into_response();
    };
    match members::accept(&state.pool, &token, &session.user).await {
        Ok(accepted) => {
            tracing::info!(
                target: "security",
                event = "invitation_accepted",
                request_id = crate::request_id::current(),
                user_id = session.user.id,
                organization_id = accepted.organization_id,
                "an invitation was accepted"
            );
            Redirect::to(&format!("/o/{}", accepted.slug)).into_response()
        }
        Err(AcceptError::NotValid) => {
            error_page_for(&t, Some(&session.user), StatusCode::NOT_FOUND)
        }
        Err(AcceptError::OtherEmail) => {
            render_invitation(
                &state,
                &t,
                Some(&session.user),
                &token,
                None,
                "",
                StatusCode::FORBIDDEN,
            )
            .await
        }
        Err(AcceptError::AlreadyMember) => {
            render_invitation(
                &state,
                &t,
                Some(&session.user),
                &token,
                Some("invite-already-member"),
                "",
                StatusCode::CONFLICT,
            )
            .await
        }
        Err(error) => {
            tracing::error!(error = %error, "cannot accept an invitation");
            error_page_for(&t, Some(&session.user), StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct InvitedSignupForm {
    #[serde(default)]
    name: String,
    #[serde(default)]
    password: String,
    #[serde(default)]
    language: String,
}

async fn invited_signup(
    State(state): State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
    peer: Peer,
    headers: HeaderMap,
    Path(token): Path<String>,
    form: Result<Form<InvitedSignupForm>, FormRejection>,
) -> Response {
    if !members::is_token_format(&token) {
        return error_page_for(&t, session.as_ref().map(|s| &s.user), StatusCode::NOT_FOUND);
    }
    if session.is_some() {
        return Redirect::to(&format!("/invite/{token}")).into_response();
    }
    // The same limit as the sign-up: each try can start Argon2 work.
    let client = requester(&state, peer, &headers);
    if !state.signup_limiter.allow(limit_key(client)) {
        if state
            .security_log_limiter
            .allow(format!("signup:{}", limit_key(client)))
        {
            tracing::warn!(
                target: "security",
                event = "signup_limited",
                request_id = crate::request_id::current(),
                client = %client,
                "too many sign-ups from one client address"
            );
        }
        return too_many(&t, None);
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return error_page_for(&t, None, crate::web::form_status(&rejection)),
    };
    let input = InvitedSignup {
        name: form.name.clone(),
        password: form.password.clone(),
        language: form.language.clone(),
    };
    match members::sign_up_invited(&state.pool, &token, &input).await {
        Ok(signed_up) => {
            tracing::info!(
                target: "security",
                event = "invitation_signup",
                request_id = crate::request_id::current(),
                user_id = signed_up.user_id,
                organization_id = signed_up.organization_id,
                client = %client,
                "a user signed up from an invitation"
            );
            redirect_with_cookie(
                &format!("/o/{}", signed_up.slug),
                session_cookie(&signed_up.token, secure(&state)),
            )
        }
        Err(AcceptError::NotValid) => error_page_for(&t, None, StatusCode::NOT_FOUND),
        Err(AcceptError::Input(error)) => {
            let t = if LANGUAGES.contains(&form.language.as_str()) {
                t.with_language(crate::i18n::language(&form.language))
            } else {
                t
            };
            render_invitation(
                &state,
                &t,
                None,
                &token,
                Some(input_error_key(error)),
                &form.name,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(AcceptError::EmailTaken | AcceptError::OtherEmail) => {
            render_invitation(
                &state,
                &t,
                None,
                &token,
                Some("invite-email-taken"),
                "",
                StatusCode::CONFLICT,
            )
            .await
        }
        Err(error) => {
            tracing::error!(error = %error, "cannot sign up with an invitation");
            error_page_for(&t, None, StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

// ----------------------------------------------------------------- API keys

/// A key row of the page.
struct KeyRow {
    id: i64,
    name: String,
    prefix: String,
    created: String,
    last_used: Option<String>,
    revoked: Option<String>,
}

#[derive(Template)]
#[template(path = "keys.html")]
struct KeysPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    membership: &'a Membership,
    keys: Vec<KeyRow>,
    /// A new key (shown one time).
    new_key: Option<String>,
    error: Option<String>,
    name: &'a str,
    /// The `api_url` of the install: the server URL of `cronchk.sh init`.
    api_url: &'a str,
    /// The URL of the ping API, for the jobs.
    ping_url: String,
}

async fn render_keys(
    state: &AppState,
    access: &OrgAccess,
    new_key: Option<String>,
    error: Option<&str>,
    name: &str,
    status: StatusCode,
) -> Response {
    let keys: Vec<ApiKey> =
        match api_keys::list(&state.pool, access.membership.organization_id).await {
            Ok(keys) => keys,
            Err(error) => return server_error(access, &error, "cannot read the API keys"),
        };
    page_with_status(
        &KeysPage {
            t: &access.t,
            version: VERSION,
            user: Some(&access.session.user),
            membership: &access.membership,
            keys: keys
                .into_iter()
                .map(|key| KeyRow {
                    id: key.id,
                    created: show_time(&key.created_at),
                    last_used: key.last_used_at.as_ref().map(show_time),
                    revoked: key.revoked_at.as_ref().map(show_time),
                    name: key.name,
                    prefix: key.prefix,
                })
                .collect(),
            new_key,
            error: error.map(|key| access.t.get(key)),
            name,
            api_url: &state.config.api_url,
            ping_url: format!("{}{}", state.config.api_url, crate::api::PING_ROUTE),
        },
        &access.t,
        status,
    )
}

async fn keys_page(State(state): State<AppState>, access: OrgAccess) -> Response {
    if !access.membership.role.can_manage_keys() {
        return forbidden(&access);
    }
    render_keys(&state, &access, None, None, "", StatusCode::OK).await
}

#[derive(Debug, Default, Deserialize)]
pub struct KeyForm {
    #[serde(default)]
    name: String,
}

async fn create_key(
    State(state): State<AppState>,
    access: OrgAccess,
    form: Result<Form<KeyForm>, FormRejection>,
) -> Response {
    if !access.membership.role.can_manage_keys() {
        return forbidden(&access);
    }
    let form = match form {
        Ok(Form(form)) => form,
        Err(rejection) => return form_error(&access, &rejection),
    };
    match api_keys::create(
        &state.pool,
        access.membership.organization_id,
        access.session.user.id,
        &form.name,
    )
    .await
    {
        // The key goes only in this answer: not in a redirect, not in a log.
        Ok(key) => {
            tracing::info!(target: "security", event = "api_key_created", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, actor_id = access.session.user.id, "an API key was made");
            render_keys(&state, &access, Some(key), None, "", StatusCode::OK).await
        }
        Err(KeyError::Name) => {
            render_keys(
                &state,
                &access,
                None,
                Some("keys-bad-name"),
                &form.name,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(KeyError::TooMany) => {
            render_keys(
                &state,
                &access,
                None,
                Some("keys-too-many"),
                &form.name,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(KeyError::Forbidden) => forbidden(&access),
        Err(KeyError::Database(error)) => server_error(&access, &error, "cannot create an API key"),
    }
}

async fn revoke_key(
    State(state): State<AppState>,
    access: OrgAccess,
    path: Result<Path<(String, i64)>, PathRejection>,
) -> Response {
    let Ok(Path((_, id))) = path else {
        return bad_request(&access);
    };
    if !access.membership.role.can_manage_keys() {
        return forbidden(&access);
    }
    match api_keys::revoke(
        &state.pool,
        &state.key_cache,
        access.membership.organization_id,
        id,
    )
    .await
    {
        Ok(revoked) => {
            if revoked {
                tracing::info!(target: "security", event = "api_key_revoked", request_id = crate::request_id::current(), organization_id = access.membership.organization_id, actor_id = access.session.user.id, key_id = id, "an API key was revoked");
            }
            Redirect::to(&format!("/o/{}/keys", access.membership.slug)).into_response()
        }
        Err(error) => server_error(&access, &error, "cannot revoke an API key"),
    }
}
