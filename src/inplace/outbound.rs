//! Requests the server makes to an address a user gave it: calendar
//! subscriptions fetch a feed, push notifications post to the phone's push
//! proxy. Either would otherwise let any account reach the server's own
//! network, so such clients resolve names through [`PublicOnly`] and refuse
//! a literal address that is not public ([`host_permitted`]).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Whether an address is on the public internet.
pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || a >= 224 // multicast, reserved, broadcast
        || (a == 100 && (64..128).contains(&b)) // carrier-grade NAT
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    let embedded = |hi: u16, lo: u16| {
        let ([a, b], [c, d]) = (hi.to_be_bytes(), lo.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    match s {
        // IPv4 in IPv6 clothes: mapped, NAT64, 6to4.
        [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => embedded(hi, lo),
        [0x2002, hi, lo, ..] => embedded(hi, lo),
        // Documentation, and Teredo and other special blocks in 2001::/23.
        [0x2001, b, ..] if b < 0x200 || b == 0xdb8 => false,
        // Only 2000::/3 is global unicast.
        _ => s[0] & 0xe000 == 0x2000,
    }
}

/// Resolves names, and forgets addresses that are not public. Checking here
/// rather than before the request leaves no gap in which a name could be
/// pointed elsewhere.
struct PublicOnly {
    allow_local: bool,
}

impl Resolve for PublicOnly {
    fn resolve(&self, name: Name) -> Resolving {
        let allow_local = self.allow_local;
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let allowed: Vec<SocketAddr> =
                found.filter(|a| allow_local || is_public(a.ip())).collect();
            if allowed.is_empty() {
                return Err("no public address".into());
            }
            Ok(Box::new(allowed.into_iter()) as Addrs)
        })
    }
}

/// An address given as a number never reaches the resolver, so the URL's
/// host is checked as well. The scheme is the caller's business.
pub(super) fn host_permitted(url: &Url, allow_local: bool) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => allow_local || is_public(ip.into()),
        Some(url::Host::Ipv6(ip)) => allow_local || is_public(ip.into()),
        Some(url::Host::Domain(_)) => true,
        None => false,
    }
}

/// A client builder that reaches public addresses only (unless
/// `allow_local`). Redirects are the caller's to restrict.
pub(super) fn public_only(allow_local: bool) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        // A proxy would resolve names itself, past the check.
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnly { allow_local }))
}

/// Nextcloud's `allow_local_remote_servers`, for every server-to-server
/// call the layer makes on a user's or a peer's behalf (Paperless,
/// federation).
pub(super) fn allow_local_remote_servers() -> bool {
    static ALLOWED: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| {
        std::env::var("ENOIKO_NEXTCLOUD_ALLOW_LOCAL_REMOTE_SERVERS")
            .is_ok_and(|v| v == "true" || v == "1")
    });
    *ALLOWED
}

/// The client for those calls: public addresses only (unless allowed), no
/// redirects (one could lead to an address the check never saw), and
/// Nextcloud's user agent.
pub(super) static REMOTE_SERVERS: std::sync::LazyLock<reqwest::Client> =
    std::sync::LazyLock::new(|| {
        public_only(allow_local_remote_servers())
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Nextcloud-Server-Crawler/35.0.4")
            .connect_timeout(std::time::Duration::from_secs(10))
            // Between two signs of life; a large document or file may take
            // its time as a whole.
            .read_timeout(std::time::Duration::from_secs(120))
            .build()
            .unwrap_or_default()
    });

#[cfg(test)]
mod tests {
    use super::*;

    // A push proxy named by a literal private address would make the
    // server post into its own network; the resolver never sees such a
    // host, so this check is the only one standing.
    #[test]
    fn literal_private_hosts_are_refused() {
        for bad in [
            "https://10.0.0.1/",
            "https://[::1]/",
            "https://169.254.169.254/x",
        ] {
            assert!(!host_permitted(&Url::parse(bad).unwrap(), false), "{bad}");
            assert!(host_permitted(&Url::parse(bad).unwrap(), true), "{bad}");
        }
        assert!(host_permitted(
            &Url::parse("https://push.example/").unwrap(),
            false
        ));
        assert!(host_permitted(
            &Url::parse("https://1.1.1.1/").unwrap(),
            false
        ));
    }
}
