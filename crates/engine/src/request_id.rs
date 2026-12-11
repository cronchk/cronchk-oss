//! The request id: one id for each HTTP request. The `request` span, the
//! security events and the `X-Request-Id` response header have it, so that an
//! operator can find the log lines of one request.
//!
//! A reverse proxy can give the id in `X-Request-Id`. The engine keeps it
//! only when the TCP peer is in `trusted_proxies` and the value is safe (1 to
//! 64 characters from `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`). Else the engine
//! makes a new id: 16 hex characters.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use ipnet::IpNet;
use tracing::field::DisplayValue;

/// The request and response header of the id.
pub const HEADER: HeaderName = HeaderName::from_static("x-request-id");

/// The longest id that the engine keeps from a proxy.
const MAX_CHARS: usize = 64;

/// The id of one request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestId(Arc<str>);

impl RequestId {
    /// A new random id: 16 hex characters.
    pub fn random() -> RequestId {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("the operating system gives random bytes");
        let id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        RequestId(id.into())
    }

    /// The id of a request: the `X-Request-Id` header of a trusted proxy
    /// when it is safe, else a new random id. `peer` is the TCP peer (`None`
    /// in tests that call the router with no peer).
    pub fn for_request(
        peer: Option<IpAddr>,
        headers: &HeaderMap,
        trusted_proxies: &[IpNet],
    ) -> RequestId {
        if peer.is_some_and(|peer| crate::client_ip::is_trusted(peer, trusted_proxies)) {
            // Exactly one header value. Two values are not clear.
            let mut values = headers.get_all(&HEADER).iter();
            if let (Some(value), None) = (values.next(), values.next())
                && let Ok(value) = value.to_str()
                && is_safe(value)
            {
                return RequestId(value.into());
            }
        }
        RequestId::random()
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// True for an id that the engine can keep: 1 to 64 characters from
/// `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`. Such an id is safe in a log line and
/// in a header.
pub fn is_safe(value: &str) -> bool {
    (1..=MAX_CHARS).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

tokio::task_local! {
    /// The id of the request that the current task serves.
    static CURRENT: RequestId;
}

/// The id of the request that the current task serves, as a log field. Each
/// security event of a request has it: `request_id = request_id::current()`.
/// Outside a request, the event has no `request_id` field.
///
/// The `request` span also has the id, but a filter such as
/// `warn,security=info` turns that span off. The field keeps the id in the
/// security events also then.
pub fn current() -> Option<DisplayValue<RequestId>> {
    CURRENT
        .try_with(|id| tracing::field::display(id.clone()))
        .ok()
}

/// The middleware that gives each request its id: in the request
/// extensions (the `request` span reads it there), for `current`, and in
/// the `X-Request-Id` response header.
pub async fn assign(
    State(trusted_proxies): State<Arc<[IpNet]>>,
    mut request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip());
    let id = RequestId::for_request(peer, request.headers(), &trusted_proxies);
    request.extensions_mut().insert(id.clone());
    let mut response = CURRENT.scope(id.clone(), next.run(request)).await;
    // A safe id is always a valid header value.
    if let Ok(value) = HeaderValue::from_str(id.as_str()) {
        response.headers_mut().insert(HEADER, value);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn networks(items: &[&str]) -> Vec<IpNet> {
        items.iter().map(|n| n.parse().expect("network")).collect()
    }

    fn headers(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(&HEADER, value.parse().expect("header value"));
        }
        headers
    }

    fn ip(text: &str) -> Option<IpAddr> {
        Some(text.parse().expect("IP address"))
    }

    #[test]
    fn a_random_id_has_16_hex_characters() {
        let id = RequestId::random();
        assert_eq!(id.as_str().len(), 16);
        assert!(id.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(id, RequestId::random());
    }

    #[test]
    fn safe_values() {
        for value in ["a", "abc-123_x.y", &"a".repeat(64)] {
            assert!(is_safe(value), "{value}");
        }
        for value in ["", "a b", "a/b", "a\"b", "é", "a\tb", &"a".repeat(65)] {
            assert!(!is_safe(value), "{value}");
        }
    }

    #[test]
    fn only_a_trusted_proxy_gives_the_id() {
        let trusted = networks(&["10.0.0.0/8"]);
        let one = headers(&["proxy-id-1"]);
        assert_eq!(
            RequestId::for_request(ip("10.0.0.2"), &one, &trusted).as_str(),
            "proxy-id-1"
        );
        // An IPv4 peer on a dual-stack listener.
        assert_eq!(
            RequestId::for_request(ip("::ffff:10.0.0.2"), &one, &trusted).as_str(),
            "proxy-id-1"
        );
        for (peer, trusted) in [
            (ip("203.0.113.5"), &trusted),
            (None, &trusted),
            (ip("10.0.0.2"), &Vec::new()),
        ] {
            assert_ne!(
                RequestId::for_request(peer, &one, trusted).as_str(),
                "proxy-id-1"
            );
        }
    }

    #[test]
    fn a_bad_or_double_value_gives_a_new_id() {
        let trusted = networks(&["10.0.0.0/8"]);
        for values in [vec!["has space"], vec![""], vec!["first", "second"]] {
            let id = RequestId::for_request(ip("10.0.0.2"), &headers(&values), &trusted);
            assert_eq!(id.as_str().len(), 16, "{values:?}");
            assert!(!values.contains(&id.as_str()), "{values:?}");
        }
    }

    #[tokio::test]
    async fn current_gives_the_id_of_the_scope() {
        assert!(current().is_none());
        let id = RequestId::random();
        let seen = CURRENT
            .scope(id.clone(), async { current().map(|id| id.to_string()) })
            .await;
        assert_eq!(seen.as_deref(), Some(id.as_str()));
    }
}
