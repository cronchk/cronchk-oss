//! The IP address of the client of a request.
//!
//! Behind a reverse proxy, the TCP peer is the proxy. The `X-Forwarded-For`
//! header then gives the client, but a client can also write this header. So
//! the header counts only when the peer is in `trusted_proxies`. The client is
//! the right-most address in the header that is not a trusted proxy.

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::HeaderMap;
use ipnet::IpNet;

/// The IP address of the client: the TCP peer, or an address from
/// `X-Forwarded-For` when the peer is a trusted proxy.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted_proxies: &[IpNet]) -> IpAddr {
    // A dual-stack listener gives IPv4 peers as IPv4-mapped IPv6 addresses.
    let peer = peer.to_canonical();
    let trusted = |ip: &IpAddr| trusted_proxies.iter().any(|network| network.contains(ip));
    if !is_trusted(peer, trusted_proxies) {
        return peer;
    }
    let chain: Vec<IpAddr> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|item| parse_forwarded(item.trim()))
        .collect();
    chain
        .iter()
        .rev()
        .find(|ip| !trusted(ip))
        .or_else(|| chain.first())
        .copied()
        .unwrap_or(peer)
}

/// True when the TCP peer is in `trusted_proxies`. An IPv4-mapped IPv6 peer
/// counts as its IPv4 address.
pub fn is_trusted(peer: IpAddr, trusted_proxies: &[IpNet]) -> bool {
    let peer = peer.to_canonical();
    trusted_proxies
        .iter()
        .any(|network| network.contains(&peer))
}

/// Read one `X-Forwarded-For` item: an address, an address with a port
/// (`203.0.113.5:4711`) or an IPv6 address in brackets (`[2001:db8::1]:443`).
fn parse_forwarded(item: &str) -> Option<IpAddr> {
    let ip = if let Ok(ip) = item.parse::<IpAddr>() {
        Some(ip)
    } else if let Ok(address) = item.parse::<SocketAddr>() {
        Some(address.ip())
    } else {
        item.strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .and_then(|inner| inner.parse::<IpAddr>().ok())
    };
    ip.map(|ip| ip.to_canonical())
}

/// The key of a client for a rate limit. An IPv6 client usually has a whole
/// /64 network, so all addresses of a /64 count as one client.
pub fn limit_key(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let mut segments = v6.segments();
            segments[4..].fill(0);
            IpAddr::V6(Ipv6Addr::from(segments))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", value.parse().expect("header value"));
        }
        headers
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("IP address")
    }

    fn networks(items: &[&str]) -> Vec<IpNet> {
        items.iter().map(|n| n.parse().expect("network")).collect()
    }

    #[test]
    fn an_untrusted_peer_is_the_client() {
        let found = client_ip(
            ip("203.0.113.9"),
            &headers(&["198.51.100.1"]),
            &networks(&[]),
        );
        assert_eq!(found, ip("203.0.113.9"));
    }

    #[test]
    fn a_trusted_proxy_gives_the_right_most_untrusted_address() {
        let trusted = networks(&["10.0.0.0/8"]);
        let found = client_ip(
            ip("10.0.0.2"),
            &headers(&["198.51.100.7, 203.0.113.5", "10.0.0.1"]),
            &trusted,
        );
        assert_eq!(found, ip("203.0.113.5"));
    }

    #[test]
    fn a_trusted_proxy_with_no_header_is_the_client() {
        let found = client_ip(
            ip("10.0.0.2"),
            &HeaderMap::new(),
            &networks(&["10.0.0.0/8"]),
        );
        assert_eq!(found, ip("10.0.0.2"));
    }

    #[test]
    fn only_trusted_addresses_give_the_first_one() {
        let trusted = networks(&["10.0.0.0/8"]);
        let found = client_ip(ip("10.0.0.2"), &headers(&["10.1.1.1, 10.2.2.2"]), &trusted);
        assert_eq!(found, ip("10.1.1.1"));
    }

    #[test]
    fn items_with_a_port_or_brackets_are_read() {
        let trusted = networks(&["10.0.0.0/8"]);
        let found = client_ip(ip("10.0.0.2"), &headers(&["203.0.113.5:4711"]), &trusted);
        assert_eq!(found, ip("203.0.113.5"));
        let found = client_ip(ip("10.0.0.2"), &headers(&["[2001:db8::1]:443"]), &trusted);
        assert_eq!(found, ip("2001:db8::1"));
        let found = client_ip(ip("10.0.0.2"), &headers(&["[2001:db8::2]"]), &trusted);
        assert_eq!(found, ip("2001:db8::2"));
    }

    #[test]
    fn ipv4_mapped_addresses_count_as_ipv4() {
        let trusted = networks(&["10.0.0.0/8"]);
        let found = client_ip(ip("::ffff:10.0.0.2"), &headers(&["203.0.113.5"]), &trusted);
        assert_eq!(found, ip("203.0.113.5"));
        assert_eq!(limit_key(ip("::ffff:203.0.113.5")), ip("203.0.113.5"));
        assert_ne!(
            limit_key(ip("::ffff:203.0.113.5")),
            limit_key(ip("::ffff:198.51.100.1"))
        );
    }

    #[test]
    fn ipv6_clients_count_by_their_64_network() {
        assert_eq!(limit_key(ip("2001:db8:1:2:aaaa::1")), ip("2001:db8:1:2::"));
        assert_eq!(limit_key(ip("2001:db8:1:2:bbbb::9")), ip("2001:db8:1:2::"));
        assert_eq!(limit_key(ip("203.0.113.5")), ip("203.0.113.5"));
    }

    #[test]
    fn values_that_are_not_addresses_are_ignored() {
        let trusted = networks(&["10.0.0.0/8"]);
        let found = client_ip(
            ip("10.0.0.2"),
            &headers(&["198.51.100.7, unknown"]),
            &trusted,
        );
        assert_eq!(found, ip("198.51.100.7"));
    }
}
