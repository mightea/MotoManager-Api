//! Client-IP key for the credential endpoints' rate limiter.
//!
//! `tower_governor`'s `SmartIpKeyExtractor` takes the *leftmost*
//! `X-Forwarded-For` entry, which the client writes itself: a fresh fake value
//! on every request gave every password guess its own bucket. Here the header is
//! only believed when the request comes from a private/loopback peer (the
//! reverse proxy), and then only its *rightmost* entry — the address that proxy
//! itself saw and appended. A client that reaches the API directly is keyed on
//! its socket address and cannot spoof anything.

use axum::extract::ConnectInfo;
use http::Request;
use std::net::{IpAddr, SocketAddr};
use tower_governor::{key_extractor::KeyExtractor, GovernorError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProxyAwareIpKeyExtractor;

fn is_proxy_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_proxy_peer(IpAddr::V4(v4));
            }
            v6.is_loopback() || v6.is_unique_local() || v6.is_unicast_link_local()
        }
    }
}

/// The last address in the request's `X-Forwarded-For` header(s).
fn rightmost_forwarded_for<T>(req: &Request<T>) -> Option<IpAddr> {
    req.headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .filter_map(|s| s.trim().parse::<IpAddr>().ok())
        .next_back()
}

pub fn client_ip<T>(req: &Request<T>) -> Option<IpAddr> {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip());
    match peer {
        Some(ip) if !is_proxy_peer(ip) => Some(ip),
        // Behind the proxy (or in-process tests without a socket).
        _ => rightmost_forwarded_for(req).or(peer),
    }
}

impl KeyExtractor for ProxyAwareIpKeyExtractor {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<Self::Key, GovernorError> {
        client_ip(req).ok_or(GovernorError::UnableToExtractKey)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(peer: &str, xff: &[&str]) -> Request<()> {
        let mut b = Request::builder();
        for v in xff {
            b = b.header("x-forwarded-for", *v);
        }
        let mut r = b.body(()).unwrap();
        r.extensions_mut().insert(ConnectInfo(
            format!("{peer}:1234").parse::<SocketAddr>().unwrap(),
        ));
        r
    }

    #[test]
    fn direct_public_client_cannot_spoof() {
        let r = req("203.0.113.9", &["1.2.3.4"]);
        assert_eq!(client_ip(&r), Some("203.0.113.9".parse().unwrap()));
    }

    #[test]
    fn behind_proxy_uses_the_entry_the_proxy_appended() {
        // Client sent "1.2.3.4"; the proxy appended the real address.
        let r = req("10.0.0.5", &["1.2.3.4, 198.51.100.7"]);
        assert_eq!(client_ip(&r), Some("198.51.100.7".parse().unwrap()));
        let r = req("127.0.0.1", &["1.2.3.4", "198.51.100.7"]);
        assert_eq!(client_ip(&r), Some("198.51.100.7".parse().unwrap()));
    }

    #[test]
    fn proxy_without_header_falls_back_to_peer() {
        let r = req("10.0.0.5", &[]);
        assert_eq!(client_ip(&r), Some("10.0.0.5".parse().unwrap()));
    }
}
