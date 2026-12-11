//! Sessions in the webapp: the session cookie, the user of a request, and
//! the refusal of cross-origin form posts.

use axum::extract::{FromRequestParts, Request, State};
use axum::http::header::{COOKIE, ORIGIN, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

use crate::api::is_api_path;
use crate::server::AppState;
use crate::users::{self, SESSION_DAYS, User};
use crate::web::{Lang, error_page_for};

/// The name of the session cookie.
pub const COOKIE_NAME: &str = "cronchk_session";

/// The user of a request with a session that has not ended.
#[derive(Clone, Debug)]
pub struct SessionUser {
    pub user: User,
    /// The session token from the cookie.
    pub token: String,
}

/// Load the user of the session cookie into the request (one database
/// query for each request with a cookie).
pub async fn load_session(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    // The API, the static files and the health endpoints do not use
    // sessions. A health endpoint must not need the database for a cookie.
    if is_api_path(path) || path.starts_with("/static/") || crate::health::is_health_path(path) {
        return next.run(request).await;
    }
    if let Some(token) = cookie_token(request.headers()) {
        match users::session_user(&state.pool, &token).await {
            Ok(Some(user)) => {
                request.extensions_mut().insert(SessionUser { user, token });
            }
            Ok(None) => {}
            Err(error) => {
                // Do not treat the request as anonymous: a form would be
                // lost with a redirect to the log-in page. Ask to try again.
                tracing::error!(error = %error, "cannot read a session");
                let (mut parts, _) = request.into_parts();
                let Ok(Lang(t)) = Lang::from_request_parts(&mut parts, &state).await;
                return crate::web::error_page(&t, StatusCode::SERVICE_UNAVAILABLE);
            }
        }
    }
    next.run(request).await
}

/// The session token in the `Cookie` header.
pub fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE_NAME)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// The `Set-Cookie` value for a new session. `secure` adds the `Secure`
/// flag (for an https public URL).
pub fn session_cookie(token: &str, secure: bool) -> HeaderValue {
    let max_age = i64::from(SESSION_DAYS) * 86_400;
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// The `Set-Cookie` value that removes the session cookie.
pub fn removed_cookie(secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(""))
}

/// A redirect (303) that also sets a cookie.
pub fn redirect_with_cookie(to: &str, cookie: HeaderValue) -> Response {
    let mut response = Redirect::to(to).into_response();
    response.headers_mut().insert(SET_COOKIE, cookie);
    response
}

/// The user of a request that needs a session. With no session, the
/// answer is a redirect to the log-in page.
pub struct CurrentUser(pub SessionUser);

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<SessionUser>()
            .cloned()
            .map(CurrentUser)
            .ok_or_else(|| Redirect::to("/login").into_response())
    }
}

/// The user of a request, if it has a session.
pub struct MaybeUser(pub Option<SessionUser>);

impl<S: Send + Sync> FromRequestParts<S> for MaybeUser {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(MaybeUser(parts.extensions.get::<SessionUser>().cloned()))
    }
}

/// Refuse a webapp form post (any method other than GET, HEAD and
/// OPTIONS) from another site. `Sec-Fetch-Site` must be `same-origin`. With
/// no `Sec-Fetch-Site`, an `Origin` header must be the origin of the public
/// URL. A request with neither header (an old browser or a script) passes:
/// the session cookie has `SameSite=Lax`, so a browser does not send it on a
/// cross-site post.
pub async fn same_origin_posts(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method();
    let safe = method == Method::GET || method == Method::HEAD || method == Method::OPTIONS;
    let path = request.uri().path();
    // The health endpoints answer a wrong method with plain text.
    if safe || is_api_path(path) || crate::health::is_health_path(path) {
        return next.run(request).await;
    }
    if !same_origin(request.headers(), &state.config.public_url) {
        let (mut parts, _) = request.into_parts();
        let Ok(Lang(t)) = Lang::from_request_parts(&mut parts, &state).await;
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|axum::extract::ConnectInfo(peer)| peer.ip());
        let client = peer.map(|peer| {
            crate::client_ip::client_ip(peer, &parts.headers, &state.config.trusted_proxies)
        });
        // The path is not logged: an invitation path holds a token. At most
        // one line each minute for each client address.
        let key = client.map_or_else(
            || "-".to_owned(),
            |client| crate::client_ip::limit_key(client).to_string(),
        );
        let client = client.map_or_else(|| "-".to_owned(), |client| client.to_string());
        if state
            .security_log_limiter
            .allow(format!("cross-origin:{key}"))
        {
            tracing::warn!(
                target: "security",
                event = "cross_origin_refused",
                request_id = crate::request_id::current(),
                method = %parts.method,
                client = %client,
                "a cross-origin form post was refused"
            );
        }
        let user = parts
            .extensions
            .get::<SessionUser>()
            .map(|s| s.user.clone());
        return error_page_for(&t, user.as_ref(), StatusCode::FORBIDDEN);
    }
    next.run(request).await
}

/// True when the request comes from a page of this site.
fn same_origin(headers: &HeaderMap, public_url: &str) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site.as_bytes() == b"same-origin";
    }
    match headers.get(ORIGIN) {
        None => true,
        Some(origin) => {
            let expected = url::Url::parse(public_url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_default();
            origin.as_bytes() == expected.as_bytes()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_static(value));
        }
        map
    }

    #[test]
    fn origins() {
        let url = "https://cronchk.example.com";
        assert!(same_origin(
            &headers(&[("sec-fetch-site", "same-origin")]),
            url
        ));
        assert!(!same_origin(
            &headers(&[("sec-fetch-site", "cross-site")]),
            url
        ));
        assert!(!same_origin(
            &headers(&[("sec-fetch-site", "same-site")]),
            url
        ));
        assert!(!same_origin(&headers(&[("sec-fetch-site", "none")]), url));
        assert!(same_origin(
            &headers(&[("origin", "https://cronchk.example.com")]),
            url
        ));
        assert!(!same_origin(
            &headers(&[("origin", "https://evil.example")]),
            url
        ));
        assert!(!same_origin(&headers(&[("origin", "null")]), url));
        assert!(same_origin(&headers(&[]), url));
    }

    #[test]
    fn cookies() {
        let map = headers(&[("cookie", "a=1; cronchk_session=abc ; b=2")]);
        assert_eq!(cookie_token(&map).as_deref(), Some("abc"));
        assert_eq!(
            cookie_token(&headers(&[("cookie", "cronchk_session=")])),
            None
        );
        assert_eq!(cookie_token(&headers(&[])), None);
        let cookie = session_cookie("tok", true);
        let cookie = cookie.to_str().expect("ascii");
        assert!(
            cookie.contains("HttpOnly")
                && cookie.contains("SameSite=Lax")
                && cookie.ends_with("Secure")
        );
    }
}
