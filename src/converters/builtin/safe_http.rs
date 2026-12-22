//! Fetch untrusted preview URLs without trusting DNS or redirect targets.
use reqwest::{Url, redirect::Policy};
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::LazyLock,
    time::Duration,
};

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || a == 0
        || a >= 240
        || (a == 100 && (64..=127).contains(&b))
        // Only 192.0.0.0/24 is reserved here; 192.0.77.0/24 is a public
        // Tumblr/WordPress VIP range and must not be rejected as if it were
        // the whole 192.0.0.0/16.
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && (b == 18 || b == 19))
        || ip.is_documentation())
}

/// Is the address public (global unicast)? The only source of the preview boundary: both the
/// request path here and the media check in [`super::preview`] use this rule.
pub(super) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            let s = ip.segments();
            // Global unicast only; reject transition and documentation networks as well.
            s[0] & 0xe000 == 0x2000
                && s[0] != 0x2002
                && !(s[0] == 0x2001 && (s[1] < 0x0200 || s[1] == 0x0db8))
                && !(s[0] == 0x3fff && s[1] < 0x1000)
        }
    }
}

/// Only HTTP(S) addresses on standard ports without credentials are allowed.
pub(super) fn allowed_endpoint(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.port_or_known_default(), Some(80 | 443))
}

fn validate_url(url: &Url) -> Result<(), String> {
    if !allowed_endpoint(url) {
        return Err("preview URL is not an allowed public HTTP endpoint".into());
    }
    Ok(())
}

/// Resolves `host`; rejects an empty result, more than 16 addresses or any address that is not
/// public. The returned addresses are for pinning the connection: a second DNS lookup would allow
/// rebinding.
pub(super) async fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let addresses: Vec<SocketAddr> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|_| "preview DNS failed")?
        .take(17)
        .collect();
    if addresses.is_empty() || addresses.len() > 16 || addresses.iter().any(|a| !public_ip(a.ip()))
    {
        return Err("preview target is not public".into());
    }
    Ok(addresses)
}

/// How long a pinned client can be reused (same as the idle time of the connection pool).
const PINNED_CLIENT_TTL: Duration = Duration::from_secs(90);
/// Maximum pinned clients held at once.
const PINNED_CLIENT_LIMIT: u64 = 32;

type PinnedKey = (String, Vec<SocketAddr>);

/// Clients pinned to validated addresses (`moka::sync::Cache`).
static PINNED_CLIENTS: LazyLock<moka::sync::Cache<PinnedKey, reqwest::Client>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(PINNED_CLIENT_LIMIT)
            .time_to_live(PINNED_CLIENT_TTL)
            .build()
    });

fn pinned_key(host: &str, addresses: &[SocketAddr]) -> PinnedKey {
    let mut addresses = addresses.to_vec();
    addresses.sort_unstable();
    addresses.dedup();
    (host.to_ascii_lowercase(), addresses)
}

fn pinned_client(host: &str, addresses: &[SocketAddr]) -> Result<reqwest::Client, String> {
    let key = pinned_key(host, addresses);
    if let Some(client) = PINNED_CLIENTS.get(&key) {
        return Ok(client);
    }
    let client = reqwest::Client::builder()
        .tls_backend_rustls()
        .no_proxy()
        .redirect(Policy::none())
        .resolve_to_addrs(host, addresses)
        .pool_idle_timeout(PINNED_CLIENT_TTL)
        .tcp_nodelay(true)
        .build()
        .map_err(|_| "preview client failed")?;
    PINNED_CLIENTS.insert(key, client.clone());
    Ok(client)
}

pub async fn preview(raw: &str) -> Result<(String, String), String> {
    let (url, response) = public_get(raw, Duration::from_secs(2), super::USER_AGENT).await?;
    let bytes = crate::utils::read_limited_bytes(response, super::MAX_BODY_BYTES)
        .await
        .map_err(|_| "preview body failed")?;
    String::from_utf8(bytes)
        .map(|text| (url.to_string(), text))
        .map_err(|_| "preview is not UTF-8".into())
}

/// Sends a GET to an untrusted address: every hop is validated, DNS must return only public IPs and
/// the connection is pinned to exactly those. At most three redirects are followed by hand. Returns
/// a successful (2xx) response with the final address; the body has not been read.
pub async fn public_get(
    raw: &str,
    timeout: Duration,
    user_agent: &str,
) -> Result<(Url, reqwest::Response), String> {
    public_get_with(raw, timeout, user_agent, &[]).await
}

/// Same as [`public_get`], but sends extra headers on every hop (e.g. TikTok's cookie and Referer).
pub async fn public_get_with(
    raw: &str,
    timeout: Duration,
    user_agent: &str,
    headers: &[(&str, String)],
) -> Result<(Url, reqwest::Response), String> {
    let mut url = Url::parse(raw).map_err(|_| "invalid preview URL")?;
    let first_site = url.host_str().map(site).unwrap_or_default().to_string();
    let initial_https = url.scheme() == "https";
    for _ in 0..=3 {
        validate_url(&url)?;
        let host = url.host_str().ok_or("preview host missing")?;
        let port = url.port_or_known_default().ok_or("preview port missing")?;
        let addresses = resolve_public(host, port).await?;
        // Pin exactly the addresses checked above: a second DNS lookup would allow rebinding.
        let client = pinned_client(host, &addresses)?;
        let mut request = client
            .get(url.clone())
            .timeout(timeout)
            .header("user-agent", user_agent);
        // A cookie is sent only to the site of the first address and never after an HTTPS→HTTP
        // downgrade.
        let send_cookie = site(host).eq_ignore_ascii_case(&first_site)
            && (!initial_https || url.scheme() == "https");
        for (name, value) in headers {
            if send_cookie || !name.eq_ignore_ascii_case("cookie") {
                request = request.header(*name, value);
            }
        }
        let response = request.send().await.map_err(|_| "preview request failed")?;
        if response.status().is_redirection() {
            let target = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or("preview redirect missing")?;
            url = url.join(target).map_err(|_| "invalid preview redirect")?;
            continue;
        }
        if !response.status().is_success() {
            return Err("preview response rejected".into());
        }
        return Ok((url, response));
    }
    Err("too many preview redirects".into())
}

/// Registrable domain of a host by the Public Suffix List (`v16-webapp.tiktok.com` → `tiktok.com`,
/// `a.example.co.uk` → `example.co.uk`). IP addresses and names without a known suffix are returned
/// unchanged.
fn site(host: &str) -> &str {
    let host = host.trim_end_matches('.');
    if host.parse::<std::net::IpAddr>().is_ok() || host.starts_with('[') {
        return host;
    }
    psl::domain_str(host).unwrap_or(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cookie_site_is_the_last_two_labels() {
        assert_eq!(site("v16-webapp-prime.tiktok.com"), "tiktok.com");
        assert_eq!(site("www.tiktok.com."), "tiktok.com");
        assert_eq!(site("tiktok.com"), "tiktok.com");
        assert_eq!(site("localhost"), "localhost");
        assert_ne!(site("cdn.tiktokcdn.com"), site("www.tiktok.com"));
        assert_eq!(site("a.example.co.uk"), "example.co.uk");
        assert_ne!(site("a.example.co.uk"), site("b.other.co.uk"));
        assert_eq!(site("1.2.3.4"), "1.2.3.4");
    }

    #[test]
    fn private_reserved_and_transition_addresses_are_denied() {
        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.0.2.1",
            "192.0.0.1",
            "198.18.0.1",
            "240.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "2002:7f00:1::",
            "2001:db8::1",
        ] {
            assert!(!public_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["1.1.1.1", "8.8.8.8", "192.0.77.40", "2606:4700:4700::1111"] {
            assert!(public_ip(ip.parse().unwrap()));
        }
        for url in [
            "file:///etc/passwd",
            "http://user:pass@example.com/",
            "http://example.com:8080/",
        ] {
            assert!(validate_url(&Url::parse(url).unwrap()).is_err());
        }
    }
    #[test]
    fn pinned_clients_are_reused_only_for_the_same_verified_addresses() {
        let host = "pinned-reuse.example";
        let first: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let second: SocketAddr = "8.8.8.8:443".parse().unwrap();
        let cached =
            |addresses: &[SocketAddr]| PINNED_CLIENTS.contains_key(&pinned_key(host, addresses));

        pinned_client(host, &[second, first]).unwrap();
        // Order does not matter: the same set uses the same client.
        assert!(cached(&[first, second]));
        // A different (newly resolved) set never uses the old client.
        assert!(!cached(&[first]));
        pinned_client(host, &[first]).unwrap();
        assert!(cached(&[first]));
    }

    #[tokio::test]
    async fn loopback_is_rejected_before_connecting() {
        assert!(
            preview("http://127.0.0.1/")
                .await
                .unwrap_err()
                .contains("not public")
        );
    }
}
