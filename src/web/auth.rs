//! Environment-backed administrator login. The master token never leaves this module.
use axum::{
    Extension, Json,
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use std::fmt::Write as _;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const SESSION_TTL: Duration = Duration::from_secs(8 * 3600);
const COOKIE: &str = "botgek_session";
const MAX_SESSIONS: usize = 64;
const MAX_TOKEN_LEN: usize = crate::utils::MAX_SECRET_LEN;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const FAILURES_PER_WINDOW: u32 = 20;
/// Bounds the per-address failure table so many sources cannot grow it without limit.
const MAX_TRACKED_ADDRESSES: usize = 1024;

pub struct Auth {
    token: String,
    secure: bool,
    sessions: Mutex<HashMap<String, Instant>>,
    /// Failed logins per client address: only failures count, so neither successful logins nor another address can lock the administrator out.
    failures: Mutex<HashMap<IpAddr, (Instant, u32)>>,
    /// `WEB_TRUSTED_PROXIES`: `X-Forwarded-For`'a yalnızca bu adreslerden güvenilir. `None`
    /// (tanımsız) eski davranıştır: her yerel/özel bağlantının başlığına güvenilir.
    trusted_proxies: Option<Vec<IpAddr>>,
}

impl Auth {
    pub fn new(
        token: String,
        secure: bool,
        trusted_proxies: Option<Vec<IpAddr>>,
    ) -> Result<Arc<Self>, &'static str> {
        if !(32..=MAX_TOKEN_LEN).contains(&token.len()) || token.trim() != token {
            return Err(
                "ADMIN_TOKEN must contain 32–512 characters without surrounding whitespace",
            );
        }
        Ok(Arc::new(Self {
            token,
            secure,
            sessions: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            trusted_proxies,
        }))
    }

    async fn valid(&self, headers: &HeaderMap) -> bool {
        let Some(session) = session_cookie(headers) else {
            return false;
        };
        let mut sessions = self.sessions.lock().await;
        sessions.retain(|_, created| created.elapsed() < SESSION_TTL);
        sessions.contains_key(session)
    }

    /// Compares in time independent of both the content and the length of the secret.
    fn token_matches(&self, candidate: &str) -> bool {
        crate::utils::secret_matches(&self.token, candidate)
    }

    async fn locked_out(&self, ip: IpAddr) -> bool {
        let ip = rate_key(ip);
        let mut failures = self.failures.lock().await;
        failures.retain(|_, (started, _)| started.elapsed() < FAILURE_WINDOW);
        failures
            .get(&ip)
            .is_some_and(|(_, count)| *count >= FAILURES_PER_WINDOW)
    }

    async fn record_failure(&self, ip: IpAddr) {
        let ip = rate_key(ip);
        let mut failures = self.failures.lock().await;
        if failures.len() >= MAX_TRACKED_ADDRESSES && !failures.contains_key(&ip) {
            failures.retain(|_, (started, _)| started.elapsed() < FAILURE_WINDOW);
            if failures.len() >= MAX_TRACKED_ADDRESSES {
                // Aktif kilitleri (count >= FAILURES_PER_WINDOW) asla düşürme; yalnızca kilitlenmemiş
                // en eski girdiyi çıkar. Tüm tablo aktif kilitlerle doluysa tablo sınırlı kalır.
                if let Some(oldest) = failures
                    .iter()
                    .filter(|(_, (_, count))| *count < FAILURES_PER_WINDOW)
                    .min_by_key(|(_, (started, _))| *started)
                    .map(|(k, _)| *k)
                {
                    failures.remove(&oldest);
                } else {
                    return;
                }
            }
        }
        let entry = failures.entry(ip).or_insert((Instant::now(), 0));
        entry.1 = entry.1.saturating_add(1);
    }

    fn cookie(&self, value: &str, age: u64) -> String {
        format!(
            "{COOKIE}={value}; HttpOnly; SameSite=Strict; Path=/; Max-Age={age}{}",
            if self.secure { "; Secure" } else { "" }
        )
    }
}

/// Deneme sayacının anahtarı. Tek bir IPv6 istemcisi genellikle koca bir /64 bloğuna sahiptir;
/// tam adresle saymak, her denemede adres değiştirerek kilidi atlatmaya izin veriyordu.
/// IPv4 ile eşlenmiş IPv6 adresleri (`::ffff:a.b.c.d`) de IPv4 adresi olarak sayılır.
fn rate_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX))),
        },
    }
}

/// Başarısız girişin sayılacağı adres. Ters proxy arkasında tüm ziyaretçiler proxy'nin adresiyle
/// gelir ve tek saldırgan yöneticiyi kilitleyebilirdi. Yerel/özel bir bağlantıda bu yüzden
/// `X-Forwarded-For`'un son girdisi (proxy'nin gördüğü adres) esas alınır; dışarıdan gelen
/// bağlantının başlığına güvenilmez. `WEB_TRUSTED_PROXIES` tanımlıysa yalnızca listedeki
/// proxy'lerin başlığına güvenilir; tanımsızken yerel ağdaki bir istemci başlığı sahteleyip sınırı
/// aşabilir (geriye uyumluluk için böyle bırakıldı).
fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: Option<&[IpAddr]>) -> IpAddr {
    let peer_canonical = peer.to_canonical();
    let trusted = match trusted {
        Some(list) => list.iter().any(|ip| ip.to_canonical() == peer_canonical),
        None => match peer_canonical {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
            IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
        },
    };
    if !trusted {
        return peer;
    }
    headers
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(peer)
}

fn session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name == COOKIE && value.len() == 64).then_some(value)
        })
}

/// No CORS is enabled. A non-simple header makes cross-origin mutations fail preflight.
pub async fn csrf(req: Request, next: Next) -> Response {
    if !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    ) && req
        .headers()
        .get("x-botgek-request")
        .and_then(|v| v.to_str().ok())
        != Some("1")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(req).await
}

pub async fn require_login(State(auth): State<Arc<Auth>>, req: Request, next: Next) -> Response {
    if !auth.valid(req.headers()).await {
        return if req.uri().path() == "/" {
            Redirect::to("/login").into_response()
        } else {
            StatusCode::UNAUTHORIZED.into_response()
        };
    }
    next.run(req).await
}

#[derive(Deserialize)]
pub struct Login {
    token: String,
}

pub async fn login(
    State(state): State<super::WebState>,
    // axum 0.8: `ConnectInfo` isteğe bağlı çıkarılamaz; sunucunun eklediği istek uzantısından okunur (testlerde yoktur).
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Response {
    let auth = &state.auth;
    let peer = peer.map_or(
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        |Extension(ConnectInfo(addr))| addr.ip(),
    );
    let ip = client_ip(peer, &headers, auth.trusted_proxies.as_deref());
    if auth.locked_out(ip).await {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if !auth.token_matches(&input.token) {
        auth.record_failure(ip).await;
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut random = [0u8; 32];
    if getrandom::fill(&mut random).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let session = random.iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let mut sessions = auth.sessions.lock().await;
    sessions.retain(|_, created| created.elapsed() < SESSION_TTL);
    if let Some(previous) = session_cookie(&headers) {
        sessions.remove(previous);
    }
    // A full table evicts the oldest session instead of refusing the administrator.
    if sessions.len() >= MAX_SESSIONS
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, created)| **created)
            .map(|(id, _)| id.clone())
    {
        sessions.remove(&oldest);
    }
    sessions.insert(session.clone(), Instant::now());
    (
        [(
            header::SET_COOKIE,
            auth.cookie(&session, SESSION_TTL.as_secs()),
        )],
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

pub async fn logout(State(state): State<super::WebState>, headers: HeaderMap) -> Response {
    if let Some(session) = session_cookie(&headers) {
        state.auth.sessions.lock().await.remove(session);
    }
    (
        [(header::SET_COOKIE, state.auth.cookie("", 0))],
        StatusCode::NO_CONTENT,
    )
        .into_response()
}

pub async fn page() -> Html<&'static str> {
    Html(include_str!("ui/login.html"))
}
pub const LOGIN_JS: &str = include_str!("ui/login.js");

pub async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        LOGIN_JS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn sessions_expire_and_missing_credentials_fail_closed() {
        assert!(Auth::new(String::new(), false, None).is_err());
        let auth = Auth::new("a".repeat(32), true, None).unwrap();
        assert!(!auth.valid(&HeaderMap::new()).await);
        let session = "b".repeat(64);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("{COOKIE}={session}").parse().unwrap(),
        );
        auth.sessions
            .lock()
            .await
            .insert(session.clone(), Instant::now());
        assert!(auth.valid(&headers).await);
        auth.sessions
            .lock()
            .await
            .insert(session, Instant::now().checked_sub(SESSION_TTL).unwrap());
        assert!(!auth.valid(&headers).await);
        let cookie = auth.cookie("test", 1);
        assert!(
            cookie.contains("HttpOnly")
                && cookie.contains("SameSite=Strict")
                && cookie.contains("Secure")
        );
    }

    #[test]
    fn token_comparison_requires_exact_match() {
        let token = "a".repeat(32);
        let auth = Auth::new(token.clone(), false, None).unwrap();
        assert!(auth.token_matches(&token));
        assert!(!auth.token_matches(&"a".repeat(31)));
        assert!(!auth.token_matches(&"a".repeat(33)));
        assert!(!auth.token_matches(&format!("{}b", "a".repeat(31))));
        assert!(!auth.token_matches(&"a".repeat(MAX_TOKEN_LEN * 2)));
        assert!(!auth.token_matches(""));
    }

    /// Yalnızca başarısız denemeler sayılır ve kilit adres başınadır.
    #[tokio::test]
    async fn failures_lock_out_only_the_offending_address() {
        let auth = Auth::new("a".repeat(32), false, None).unwrap();
        let attacker: IpAddr = "203.0.113.7".parse().unwrap();
        let admin: IpAddr = "127.0.0.1".parse().unwrap();
        for _ in 0..FAILURES_PER_WINDOW {
            assert!(!auth.locked_out(attacker).await);
            auth.record_failure(attacker).await;
        }
        assert!(auth.locked_out(attacker).await);
        assert!(!auth.locked_out(admin).await);
    }

    /// Proxy başlığına yalnızca yerel bağlantıda güvenilir; son girdi esas alınır.
    #[test]
    fn forwarded_address_is_trusted_only_from_local_peers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "1.1.1.1, 203.0.113.7".parse().unwrap());
        let client: IpAddr = "203.0.113.7".parse().unwrap();
        for local in [
            "127.0.0.1",
            "172.18.0.1",
            "::1",
            "::ffff:10.0.0.2",
            "fd00::1",
        ] {
            assert_eq!(
                client_ip(local.parse().unwrap(), &headers, None),
                client,
                "{local}"
            );
        }
        let public: IpAddr = "8.8.8.8".parse().unwrap();
        assert_eq!(client_ip(public, &headers, None), public);

        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(client_ip(proxy, &HeaderMap::new(), None), proxy);
        let mut broken = HeaderMap::new();
        broken.insert("x-forwarded-for", "bozuk".parse().unwrap());
        assert_eq!(client_ip(proxy, &broken, None), proxy);

        // Liste tanımlıysa yalnızca listedeki proxy'ye güvenilir; diğer yerel istemci sahteleyemez.
        let trusted = ["172.17.0.1".parse().unwrap()];
        assert_eq!(
            client_ip(
                "::ffff:172.17.0.1".parse().unwrap(),
                &headers,
                Some(&trusted)
            ),
            client
        );
        let lan: IpAddr = "192.168.1.9".parse().unwrap();
        assert_eq!(client_ip(lan, &headers, Some(&trusted)), lan);
        assert_eq!(client_ip(lan, &headers, Some(&[])), lan);
    }

    /// Aynı /64 içindeki adres değişimi kilidi atlatamaz; komşu /64 etkilenmez.
    #[tokio::test]
    async fn ipv6_failures_are_counted_per_prefix() {
        let auth = Auth::new("a".repeat(32), false, None).unwrap();
        for host in 0..FAILURES_PER_WINDOW {
            let ip: IpAddr = format!("2001:db8:1:2::{:x}", host + 1).parse().unwrap();
            auth.record_failure(ip).await;
        }
        assert!(
            auth.locked_out("2001:db8:1:2:ffff::1".parse().unwrap())
                .await
        );
        assert!(!auth.locked_out("2001:db8:1:3::1".parse().unwrap()).await);
        assert_eq!(
            rate_key("::ffff:203.0.113.7".parse().unwrap()),
            "203.0.113.7".parse::<IpAddr>().unwrap()
        );
    }

    #[tokio::test]
    async fn failure_table_saturation_does_not_fail_open_or_evict_live_lockouts() {
        let auth = Auth::new("a".repeat(32), false, None).unwrap();
        let locked_first: IpAddr = "198.51.100.1".parse().unwrap();
        for _ in 0..FAILURES_PER_WINDOW {
            auth.record_failure(locked_first).await;
        }
        assert!(auth.locked_out(locked_first).await);

        for i in 0..MAX_TRACKED_ADDRESSES {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(
                10,
                ((i >> 16) & 0xff) as u8,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ));
            auth.record_failure(ip).await;
        }
        let attacker: IpAddr = "203.0.113.99".parse().unwrap();
        for _ in 0..FAILURES_PER_WINDOW {
            auth.record_failure(attacker).await;
        }
        assert!(auth.locked_out(attacker).await);
        assert!(auth.locked_out(locked_first).await);
    }

    #[test]
    fn session_cookie_reads_across_multiple_cookie_headers() {
        let token = "a".repeat(64);
        let mut headers = HeaderMap::new();
        headers.append(header::COOKIE, "other=1".parse().unwrap());
        headers.append(header::COOKIE, format!("{COOKIE}={token}").parse().unwrap());
        assert_eq!(session_cookie(&headers), Some(token.as_str()));
    }
}
