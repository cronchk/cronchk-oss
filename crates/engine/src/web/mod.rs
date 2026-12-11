//! The webapp: pages, static files, the language of each request and the
//! security headers.

use askama::Template;
use axum::Router;
use axum::extract::{FromRequestParts, Path, Request};
use axum::http::header::{
    ACCEPT_LANGUAGE, CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, ETAG, IF_NONE_MATCH,
    REFERRER_POLICY, RETRY_AFTER, VARY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use rust_embed::Embed;

use crate::VERSION;
use crate::i18n::{Translator, language, negotiate};
use crate::server::AppState;
use crate::users::{self, User};

pub mod auth;
pub mod channels;
pub mod confirmations;
pub mod dashboard;
pub mod jobs;
pub mod members;
pub mod orgs;
pub mod session;
pub mod settings;

use session::{MaybeUser, SessionUser};

/// The Content-Security-Policy of each answer: only files from this server,
/// no inline scripts and no inline styles.
pub const CONTENT_SECURITY_POLICY_VALUE: &str = "default-src 'self'; base-uri 'none'; \
     form-action 'self'; frame-ancestors 'none'; object-src 'none'";

/// The status for a form that cannot be read: 413 for a body above the
/// limit, 415 for another content type, else 400 (also for a missing field,
/// which axum gives as 422).
pub fn form_status(rejection: &axum::extract::rejection::FormRejection) -> StatusCode {
    match rejection.status() {
        status @ (StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNSUPPORTED_MEDIA_TYPE) => status,
        _ => StatusCode::BAD_REQUEST,
    }
}

/// The most bytes in a webapp request body.
pub const MAX_FORM_BYTES: usize = 16 * 1024;

/// The static files (CSS, JavaScript, icons), inside the binary.
#[derive(Embed)]
#[folder = "static/"]
struct StaticFiles;

/// The webapp routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .merge(auth::routes())
        .merge(orgs::routes())
        .merge(members::routes())
        .merge(jobs::routes())
        .merge(channels::routes())
        .merge(confirmations::routes())
        .merge(settings::routes())
        .route("/", get(home))
        .route("/static/{*path}", get(static_file))
        .method_not_allowed_fallback(method_not_allowed)
        // The webapp forms are small. A larger body is refused before it is
        // read (security F15).
        .layer(axum::extract::DefaultBodyLimit::max(MAX_FORM_BYTES))
}

/// The answer for a wrong method on a webapp route.
async fn method_not_allowed(Lang(t): Lang, MaybeUser(session): MaybeUser) -> Response {
    error_page_for(
        &t,
        session.as_ref().map(|s| &s.user),
        StatusCode::METHOD_NOT_ALLOWED,
    )
}

/// The language of a request: the language of the user, or with no user,
/// from the `Accept-Language` header. The translator also has the legal
/// links of the install, for the footer of the page.
pub struct Lang(pub Translator);

/// The translator of a request, with no legal links.
fn request_translator(parts: &Parts) -> Translator {
    let language = match parts.extensions.get::<SessionUser>() {
        Some(session) => language(&session.user.language),
        None => negotiate(
            parts
                .headers
                .get(ACCEPT_LANGUAGE)
                .and_then(|value| value.to_str().ok()),
        ),
    };
    Translator::new(language)
}

impl FromRequestParts<AppState> for Lang {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(Lang(
            request_translator(parts).with_legal(state.legal_links.clone()),
        ))
    }
}

/// For the error handler of a layer, which has no state: the page then has
/// no legal links.
impl FromRequestParts<()> for Lang {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &()) -> Result<Self, Self::Rejection> {
        Ok(Lang(request_translator(parts)))
    }
}

/// Render a page. A template error gives the 500 page.
pub fn page(template: &impl Template, t: &Translator) -> Response {
    page_with_status(template, t, StatusCode::OK)
}

/// Render a page with a status (such as 422 for a form with an error).
pub fn page_with_status(template: &impl Template, t: &Translator, status: StatusCode) -> Response {
    match template.render() {
        Ok(html) => html_response(status, html),
        Err(error) => {
            tracing::error!(error = %error, "cannot render a page");
            error_page(t, StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// An HTML answer. The language depends on `Accept-Language` (and later on
/// the user), and pages can show user data, so no cache keeps it.
fn html_response(status: StatusCode, html: String) -> Response {
    let mut response = (status, Html(html)).into_response();
    let headers = response.headers_mut();
    headers.insert(VARY, HeaderValue::from_static("Accept-Language, Cookie"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// An organization in a list.
pub struct OrganizationItem {
    pub slug: String,
    pub name: String,
    pub role: String,
}

#[derive(Template)]
#[template(path = "home.html")]
struct HomePage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    organizations: Vec<OrganizationItem>,
}

async fn home(
    axum::extract::State(state): axum::extract::State<AppState>,
    Lang(t): Lang,
    MaybeUser(session): MaybeUser,
) -> Response {
    let user = session.as_ref().map(|session| &session.user);
    let organizations = match user {
        Some(user) => match users::organizations(&state.pool, user.id).await {
            Ok(rows) => rows
                .into_iter()
                .map(|(_, slug, name, role)| OrganizationItem { slug, name, role })
                .collect(),
            Err(error) => {
                tracing::error!(error = %error, "cannot read the organizations of a user");
                return error_page(&t, StatusCode::INTERNAL_SERVER_ERROR);
            }
        },
        None => Vec::new(),
    };
    page(
        &HomePage {
            t: &t,
            version: VERSION,
            user,
            organizations,
        },
        &t,
    )
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage<'a> {
    t: &'a Translator,
    version: &'a str,
    user: Option<&'a User>,
    code: u16,
    title: String,
    text: String,
}

/// The error page for a status, with the anonymous navigation.
pub fn error_page(t: &Translator, status: StatusCode) -> Response {
    error_page_for(t, None, status)
}

/// The error page for a status: 403, 404, 405, 429, 503, or the 500 text for
/// any other status. With a user, the page shows the user navigation.
pub fn error_page_for(t: &Translator, user: Option<&User>, status: StatusCode) -> Response {
    let (title, text) = match status {
        StatusCode::NOT_FOUND => ("error-not-found-title", "error-not-found-text"),
        StatusCode::SERVICE_UNAVAILABLE => ("error-busy-title", "error-busy-text"),
        StatusCode::METHOD_NOT_ALLOWED => ("error-method-title", "error-method-text"),
        StatusCode::FORBIDDEN => ("error-forbidden-title", "error-forbidden-text"),
        StatusCode::BAD_REQUEST
        | StatusCode::PAYLOAD_TOO_LARGE
        | StatusCode::UNSUPPORTED_MEDIA_TYPE => {
            ("error-bad-request-title", "error-bad-request-text")
        }
        StatusCode::TOO_MANY_REQUESTS => ("error-too-many-title", "error-too-many-text"),
        _ => ("error-internal-title", "error-internal-text"),
    };
    let template = ErrorPage {
        t,
        version: VERSION,
        user,
        code: status.as_u16(),
        title: t.get(title),
        text: t.get(text),
    };
    let mut response = match template.render() {
        Ok(html) => html_response(status, html),
        Err(error) => {
            tracing::error!(error = %error, "cannot render the error page");
            (status, "error").into_response()
        }
    };
    if status == StatusCode::SERVICE_UNAVAILABLE {
        // The same hint as the JSON answer of the API.
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

/// The answer for a path with no route (outside `/api/`).
pub async fn not_found(Lang(t): Lang, MaybeUser(session): MaybeUser) -> Response {
    error_page_for(&t, session.as_ref().map(|s| &s.user), StatusCode::NOT_FOUND)
}

/// A static file, with an ETag. A request with the same ETag gets 304.
async fn static_file(Path(path): Path<String>, headers: HeaderMap, Lang(t): Lang) -> Response {
    let Some(file) = StaticFiles::get(&path) else {
        return error_page(&t, StatusCode::NOT_FOUND);
    };
    let etag = format!("\"{}\"", hex(&file.metadata.sha256_hash()));
    let mut response = if headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| etag_matches(value, &etag))
    {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        // The files are in the binary: send them with no copy.
        let body = match file.data {
            std::borrow::Cow::Borrowed(bytes) => {
                axum::body::Body::from(axum::body::Bytes::from_static(bytes))
            }
            std::borrow::Cow::Owned(bytes) => axum::body::Body::from(bytes),
        };
        let mut response = body.into_response();
        if let Ok(value) = HeaderValue::from_str(file.metadata.mimetype()) {
            response.headers_mut().insert(CONTENT_TYPE, value);
        }
        response
    };
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&etag) {
        headers.insert(ETAG, value);
    }
    // The pages add the engine version to the URL, so an upgrade loads the
    // new files. In one version, the browser asks again after 5 minutes; the
    // ETag then gives 304.
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

/// The weak comparison of RFC 9110: `If-None-Match` can be `*` or a list of
/// tags, and a tag can have the `W/` prefix.
fn etag_matches(if_none_match: &str, etag: &str) -> bool {
    if_none_match.split(',').any(|tag| {
        let tag = tag.trim();
        tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The security headers that depend on the config.
#[derive(Clone, Copy, Debug)]
pub struct HeaderPolicy {
    /// Send `Strict-Transport-Security` (the public URL uses https).
    pub hsts: bool,
}

impl HeaderPolicy {
    pub fn from_public_url(public_url: &str) -> HeaderPolicy {
        HeaderPolicy {
            hsts: url::Url::parse(public_url).is_ok_and(|url| url.scheme() == "https"),
        }
    }
}

/// Add the security headers to each answer.
pub async fn security_headers(
    axum::extract::State(policy): axum::extract::State<HeaderPolicy>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if policy.hsts {
        // One year. The browser then uses https only for this host.
        headers.insert(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY_VALUE),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    response
}

#[cfg(test)]
mod tests {
    use super::etag_matches;

    #[test]
    fn etags() {
        let etag = "\"abc\"";
        assert!(etag_matches("\"abc\"", etag));
        assert!(etag_matches("W/\"abc\"", etag));
        assert!(etag_matches("\"x\", W/\"abc\"", etag));
        assert!(etag_matches("*", etag));
        assert!(!etag_matches("\"abd\"", etag));
        assert!(!etag_matches("", etag));
    }
}
