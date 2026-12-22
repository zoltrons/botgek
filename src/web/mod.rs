mod auth;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{Next, from_fn, from_fn_with_state},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::settings::AppSettings;

pub type SharedSettings = Arc<RwLock<AppSettings>>;
type RolesCache = Arc<tokio::sync::Mutex<Option<(std::time::Instant, Vec<DiscordGuildRolesDto>)>>>;
type ChannelsCache =
    Arc<tokio::sync::Mutex<Option<(std::time::Instant, Vec<DiscordGuildChannelsDto>)>>>;

/// What the WebUI needs to describe itself: version, port and the fallback domains from `.env`
/// (used when a WebUI field is empty). The panel reads this from `/api/info` instead of hard-coding
/// port and version.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WebInfo {
    /// Semver base version (e.g. `0.2.0`), kept for backward compatibility.
    pub version: String,
    /// Full version with a `v` prefix (e.g. `v0.2.0+5.g8fc2692`), shown by the panel.
    pub full_version: String,
    /// Full version without the `v` prefix (e.g. `0.2.0+5.g8fc2692`), comparable by tools.
    pub display_version: String,
    /// Exact tag match + clean tree (a release)?
    pub is_release: bool,
    /// Was the working tree dirty at build time?
    pub is_dirty: bool,
    /// Short commit id (may be `unknown`).
    pub git_sha: String,
    /// Nearest tag (`null` without one).
    pub git_tag: Option<String>,
    /// Commits since the tag (`null` without one).
    pub commits_since_tag: Option<u32>,
    /// Build time (UTC, ISO-8601; reproducible with `SOURCE_DATE_EPOCH`).
    pub build_date: String,
    /// Build target triple (e.g. `aarch64-unknown-linux-gnu`).
    pub target: String,
    pub port: u16,
}

impl WebInfo {
    pub fn from_config(config: &Config) -> Self {
        use crate::version;

        Self {
            version: version::SEMVER.to_string(),
            full_version: version::FULL.to_string(),
            display_version: version::DISPLAY.to_string(),
            is_release: version::IS_RELEASE,
            is_dirty: version::IS_DIRTY,
            git_sha: version::GIT_SHA.to_string(),
            git_tag: version::tag().map(str::to_string),
            commits_since_tag: version::commits_since_tag(),
            build_date: version::BUILD_DATE.to_string(),
            target: version::TARGET.to_string(),
            port: config.web_port,
        }
    }
}

#[derive(Clone)]
pub struct WebState {
    pub settings: SharedSettings,
    pub http: Arc<serenity::all::Http>,
    pub cache: Arc<serenity::all::Cache>,
    pub info: WebInfo,
    pub auth: Arc<auth::Auth>,
    pub save_lock: Arc<tokio::sync::Mutex<()>>,
    pub settings_path: Arc<std::path::PathBuf>,
    pub roles_cache: RolesCache,
    pub channels_cache: ChannelsCache,
    /// Resolved `.env` configuration (for MCP `convert_preview` and the status summary).
    pub config: Arc<Config>,
    /// Shared HTTP client used for conversion previews.
    pub client: reqwest::Client,
    /// MCP Bearer authentication; without `MCP_TOKEN` the endpoint is closed.
    pub mcp: Option<Arc<crate::mcp::Auth>>,
    /// Start of the process/WebUI (MCP `bot_status` uptime).
    pub started: std::time::Instant,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscordRoleDto {
    pub id: String,
    pub name: String,
    pub color: String,
    pub position: u16,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscordGuildRolesDto {
    pub guild_id: String,
    pub guild_name: String,
    pub roles: Vec<DiscordRoleDto>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscordChannelDto {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub parent_id: Option<String>,
    pub nsfw: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiscordGuildChannelsDto {
    pub guild_id: String,
    pub guild_name: String,
    pub channels: Vec<DiscordChannelDto>,
}

/// `WEB_TRUSTED_PROXIES=172.17.0.1, ::1` → address list. Invalid entries are skipped with a
/// warning; with an empty list no proxy is trusted (the header is ignored).
fn parse_trusted_proxies(raw: &str) -> Vec<std::net::IpAddr> {
    raw.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| {
            entry
                .parse()
                .inspect_err(|_| {
                    warn!("Invalid address skipped in WEB_TRUSTED_PROXIES: {entry:?}");
                })
                .ok()
        })
        .collect()
}

pub async fn start_web_server(
    settings: SharedSettings,
    config: &Config,
    http: Arc<serenity::all::Http>,
    cache: Arc<serenity::all::Cache>,
    client: reqwest::Client,
) {
    let port = config.web_port;
    let secure = crate::config::env_bool("WEB_SECURE_COOKIE", false);
    let trusted_proxies = std::env::var("WEB_TRUSTED_PROXIES")
        .ok()
        .map(|raw| parse_trusted_proxies(&raw));
    let auth = match auth::Auth::new(
        std::env::var("ADMIN_TOKEN").unwrap_or_default(),
        secure,
        trusted_proxies,
    ) {
        Ok(auth) => auth,
        Err(reason) => {
            error!("WebUI disabled: {reason}");
            return;
        }
    };
    let mcp = crate::mcp::auth_from_env();
    if mcp.is_some() {
        info!("MCP endpoint open: http://localhost:{port}/mcp (Bearer MCP_TOKEN)");
    } else {
        info!("MCP endpoint closed: MCP_TOKEN is not set");
    }
    let Ok(bind) = std::env::var("WEB_BIND")
        .unwrap_or_else(|_| "127.0.0.1".into())
        .parse::<std::net::IpAddr>()
    else {
        error!("WebUI disabled: invalid WEB_BIND");
        return;
    };
    let state = WebState {
        settings,
        http,
        cache,
        info: WebInfo::from_config(config),
        auth,
        save_lock: Arc::new(tokio::sync::Mutex::new(())),
        settings_path: Arc::new(crate::settings::resolve_settings_path()),
        roles_cache: Arc::new(tokio::sync::Mutex::new(None)),
        channels_cache: Arc::new(tokio::sync::Mutex::new(None)),
        config: Arc::new(config.clone()),
        client,
        mcp,
        started: std::time::Instant::now(),
    };

    let app = build_router(state);

    let addr = SocketAddr::from((bind, port));
    info!("Starting WebUI: http://localhost:{}", port);

    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => {
            // Peer addresses key the login failure limiter (`auth::login`).
            let service = app.into_make_service_with_connect_info::<SocketAddr>();
            if let Err(e) = axum::serve(listener, service).await {
                error!("WebUI server error: {:?}", e);
            }
        }
        Err(e) => {
            error!("WebUI could not bind to port {}: {:?}", port, e);
        }
    }
}

const SETTINGS_BODY_LIMIT: usize = 1024 * 1024;

/// Builds the panel's routes (server and tests use the same structure).
///
/// `/mcp` stays **outside** the panel router: it relies on a Bearer token instead of the session
/// cookie and needs no CSRF header. The shared security headers and body limit apply to both
/// routers.
fn build_router(state: WebState) -> Router {
    let panel = Router::new()
        .route("/", get(index_handler))
        .route("/app.js", get(app_js_handler))
        // The panel sends all settings: a multi-server setup can exceed the general 64 KB limit.
        .route(
            "/api/settings",
            get(get_settings)
                .post(save_settings)
                .layer(DefaultBodyLimit::max(SETTINGS_BODY_LIMIT)),
        )
        .route("/api/info", get(get_info))
        .route("/api/discord/roles", get(get_discord_roles))
        .route("/api/discord/channels", get(get_discord_channels))
        .route("/api/auth/logout", post(auth::logout))
        .route("/api/metrics", get(metrics))
        .route("/api/logs", get(recent_logs))
        .route_layer(from_fn_with_state(state.auth.clone(), auth::require_login))
        .route("/login", get(auth::page))
        .route("/login.js", get(auth::script))
        .route("/app.css", get(app_css_handler))
        .route("/api/auth/login", post(auth::login))
        .route("/api/health", get(health_check))
        // Returns only two booleans; the container HEALTHCHECK (`botgek --healthcheck`) reads it
        // without a login.
        .route("/api/ready", get(readiness))
        .layer(from_fn(auth::csrf))
        .with_state(state.clone());

    Router::new()
        .merge(panel)
        .route(
            "/mcp",
            post(crate::mcp::handle)
                .get(crate::mcp::method_not_allowed)
                .delete(crate::mcp::method_not_allowed),
        )
        .layer(from_fn(add_security_headers))
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

/// ETag derived from the content digest of an embedded static asset (only for these paths).
fn asset_etag(path: &str) -> Option<&'static str> {
    use std::hash::{Hash, Hasher};
    use std::sync::LazyLock;
    fn tag(content: &str) -> String {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        content.hash(&mut hasher);
        format!("\"{:016x}\"", hasher.finish())
    }
    static CSS: LazyLock<String> = LazyLock::new(|| tag(APP_CSS));
    static JS: LazyLock<String> = LazyLock::new(|| tag(APP_JS));
    static LOGIN_JS: LazyLock<String> = LazyLock::new(|| tag(auth::LOGIN_JS));
    match path {
        "/app.css" => Some(CSS.as_str()),
        "/app.js" => Some(JS.as_str()),
        "/login.js" => Some(LOGIN_JS.as_str()),
        _ => None,
    }
}

async fn add_security_headers(req: Request, next: Next) -> Response {
    let etag = asset_etag(req.uri().path());
    let revalidated = etag.is_some_and(|etag| {
        req.headers()
            .get(header::IF_NONE_MATCH)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(',').any(|candidate| candidate.trim() == etag))
    });
    let mut response = next.run(req).await;
    // Authentication (e.g. for `/app.js`) runs first; only a successful response becomes a 304.
    if revalidated && response.status() == StatusCode::OK {
        response = StatusCode::NOT_MODIFIED.into_response();
    }
    let headers = response.headers_mut();
    headers.insert(
        "X-Content-Type-Options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("X-Frame-Options", HeaderValue::from_static("DENY"));
    headers.insert(
        "Referrer-Policy",
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(
        "Permissions-Policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    // The admin panel (role ids, system prompt) must not be cached. Static assets carry no secrets
    // and are revalidated with an ETag: ~170 KB are not downloaded on every visit, and a new
    // version changes the ETag.
    match etag {
        Some(etag) => {
            headers.insert("Cache-Control", HeaderValue::from_static("no-cache"));
            if let Ok(value) = HeaderValue::from_str(etag) {
                headers.insert(header::ETAG, value);
            }
        }
        None => {
            headers.insert("Cache-Control", HeaderValue::from_static("no-store"));
        }
    }
    // The panel serves its own assets (/app.css, /app.js) and uses **no inline event handlers**, so
    // script-src can be 'self' alone and injected text cannot run. 'unsafe-inline' in style-src
    // remains only for dynamic styles set through the CSSOM and for Google Fonts.
    headers.insert(
        "Content-Security-Policy",
        HeaderValue::from_static(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; \
             font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; connect-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
    response
}

/// Readiness address for `botgek --healthcheck`; `None` if this environment does not start the
/// WebUI.
///
/// Same rules as `run`: the token must pass `Auth::new` and `WEB_BIND` must be an IP. When
/// listening on all interfaces (`0.0.0.0`) the loopback address of the same family is polled.
pub fn ready_url(token: &str, bind: Option<&str>, port: Option<&str>) -> Option<String> {
    auth::Auth::new(token.to_string(), false, None).ok()?;
    let bind: std::net::IpAddr = bind.unwrap_or("127.0.0.1").parse().ok()?;
    let host = match bind {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    // Same as `Config::from_env`: an invalid or missing port falls back to 3000.
    let port = port.and_then(|raw| raw.trim().parse().ok()).unwrap_or(3000);
    Some(format!(
        "http://{}/api/ready",
        SocketAddr::from((host, port))
    ))
}

async fn health_check() -> impl IntoResponse {
    (StatusCode::OK, "OK")
}

async fn readiness() -> impl IntoResponse {
    let discord = crate::telemetry::DISCORD_READY.load(std::sync::atomic::Ordering::Relaxed);
    let database = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        crate::store::blocking(crate::store::healthy),
    )
    .await
    .unwrap_or(false);
    (
        if discord && database {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(serde_json::json!({"discord": discord, "persistent_database": database})),
    )
}

async fn metrics() -> impl IntoResponse {
    Json(crate::telemetry::snapshot())
}

/// The panel's "recent events" list: the newest entries of the in-memory ring at `info` and above.
/// Logs can contain post URLs; the endpoint is only for a logged-in admin.
async fn recent_logs() -> impl IntoResponse {
    Json(crate::logs::recent(200, "info"))
}

/// Content revision of the settings (a quoted `ETag`).
///
/// The panel sends it back as `If-Match` when saving; if another tab saved meanwhile the revision
/// has changed and a save from the stale view is rejected. It is derived from the content, so the
/// same settings give the same revision after a restart.
pub(crate) fn settings_revision(settings: &AppSettings) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_vec(settings)
        .unwrap_or_default()
        .hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

fn revision_header(revision: &str) -> [(header::HeaderName, HeaderValue); 1] {
    [(
        header::ETAG,
        HeaderValue::from_str(revision).unwrap_or(HeaderValue::from_static("\"\"")),
    )]
}

async fn get_settings(State(state): State<WebState>) -> impl IntoResponse {
    let s = state.settings.read().await;
    (revision_header(&settings_revision(&s)), Json((*s).clone()))
}

/// Header information of the panel: version, actual WebUI port and domains from `.env`.
async fn get_info(State(state): State<WebState>) -> impl IntoResponse {
    Json(state.info)
}

async fn get_discord_roles(State(state): State<WebState>) -> impl IntoResponse {
    // One refresh at a time; concurrent panels reuse the same short-lived snapshot.
    let mut cached = state.roles_cache.lock().await;
    if let Some((created, roles)) = cached.as_ref()
        && created.elapsed() < std::time::Duration::from_secs(30)
    {
        return Json(roles.clone());
    }
    let mut result: Vec<DiscordGuildRolesDto> = Vec::new();
    let mut uncached_guild_ids = Vec::new();

    // 1. Collect the cached servers and their roles (the CacheRef is dropped in the synchronous
    //    block)
    {
        let guild_ids = state.cache.guilds();
        for guild_id in guild_ids {
            match state.cache.guild(guild_id) {
                Some(guild) => {
                    let mut roles_list: Vec<DiscordRoleDto> = guild
                        .roles
                        .values()
                        .filter(|r| r.name != "@everyone")
                        .map(role_dto)
                        .collect();

                    roles_list.sort_by_key(|a| std::cmp::Reverse(a.position));

                    result.push(DiscordGuildRolesDto {
                        guild_id: guild.id.to_string(),
                        guild_name: guild.name.clone(),
                        roles: roles_list,
                    });
                }
                _ => {
                    uncached_guild_ids.push(guild_id);
                }
            }
        }
    }

    // At most four cache misses at once; a slow guild cannot wait indefinitely.
    for chunk in uncached_guild_ids.chunks(4) {
        let mut jobs = tokio::task::JoinSet::new();
        for &guild_id in chunk {
            let http = state.http.clone();
            jobs.spawn(async move {
                let roles = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    http.get_guild_roles(guild_id),
                )
                .await
                .ok()?
                .ok()?;
                let mut roles: Vec<_> = roles
                    .iter()
                    .filter(|r| r.name != "@everyone")
                    .map(role_dto)
                    .collect();
                roles.sort_by_key(|r| std::cmp::Reverse(r.position));
                Some(DiscordGuildRolesDto {
                    guild_id: guild_id.to_string(),
                    guild_name: format!("Server {guild_id}"),
                    roles,
                })
            });
        }
        while let Some(result_item) = jobs.join_next().await {
            if let Ok(Some(guild)) = result_item {
                result.push(guild);
            }
        }
    }
    result.sort_by(|a, b| a.guild_id.cmp(&b.guild_id));
    *cached = Some((std::time::Instant::now(), result.clone()));
    Json(result)
}

fn channel_dto(channel: &serenity::all::GuildChannel) -> Option<DiscordChannelDto> {
    // Every channel type that takes messages, including the text chat of voice/stage channels and
    // media channels.
    let kind = match channel.kind {
        serenity::all::ChannelType::Text => "text",
        serenity::all::ChannelType::News => "news",
        serenity::all::ChannelType::Forum => "forum",
        serenity::all::ChannelType::Voice => "voice",
        serenity::all::ChannelType::Stage => "stage",
        // serenity 0.12 does not know media channels (16).
        serenity::all::ChannelType::Unknown(16) => "media",
        serenity::all::ChannelType::NewsThread => "news_thread",
        serenity::all::ChannelType::PublicThread => "public_thread",
        serenity::all::ChannelType::PrivateThread => "private_thread",
        _ => return None,
    };
    Some(DiscordChannelDto {
        id: channel.id.to_string(),
        name: channel.name.clone(),
        kind: kind.to_string(),
        parent_id: channel.parent_id.map(|id| id.to_string()),
        nsfw: channel.nsfw,
    })
}

async fn get_discord_channels(State(state): State<WebState>) -> impl IntoResponse {
    let mut cached = state.channels_cache.lock().await;
    if let Some((created, channels)) = cached.as_ref()
        && created.elapsed() < std::time::Duration::from_secs(30)
    {
        return Json(channels.clone());
    }
    let mut result = Vec::new();
    for guild_id in state.cache.guilds() {
        let Some(guild) = state.cache.guild(guild_id) else {
            continue;
        };
        let mut channels: Vec<_> = guild.channels.values().filter_map(channel_dto).collect();
        channels.extend(guild.threads.iter().filter_map(channel_dto));
        channels.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
        result.push(DiscordGuildChannelsDto {
            guild_id: guild.id.to_string(),
            guild_name: guild.name.clone(),
            channels,
        });
    }
    result.sort_by(|a, b| a.guild_id.cmp(&b.guild_id));
    *cached = Some((std::time::Instant::now(), result.clone()));
    Json(result)
}

fn role_dto(role: &serenity::all::Role) -> DiscordRoleDto {
    DiscordRoleDto {
        id: role.id.to_string(),
        name: role.name.clone(),
        color: if role.colour.0 == 0 {
            "#94a3b8".into()
        } else {
            format!("#{:06x}", role.colour.0)
        },
        position: role.position,
    }
}

/// Why saving failed.
#[derive(Debug)]
pub(crate) enum SaveFailure {
    /// The expected revision differs from the current one: the settings changed after this view was
    /// loaded.
    Conflict,
    /// The new settings could not be built (e.g. an MCP patch that does not fit the schema).
    Invalid(String),
    Write(String),
}

/// The single path for saving settings from the panel and MCP. Under the lock it compares the
/// revision (if two tabs save at once only the first passes), builds the new settings from the
/// current ones with `build`, normalizes them, writes them to disk and publishes them in memory.
///
/// The schema version never comes from outside; the server's value is **kept**. Otherwise it would
/// drop to 0 and the server settings migration would run on every start, silently turning pinned
/// sections back into inherited ones. The work runs in an owned task: disk and memory stay in sync
/// even if the caller disconnects.
pub(crate) async fn commit_settings(
    state: WebState,
    expected_revision: Option<String>,
    build: impl FnOnce(&AppSettings) -> Result<AppSettings, String> + Send + 'static,
) -> Result<AppSettings, SaveFailure> {
    tokio::spawn(async move {
        let _writer = state.save_lock.lock_owned().await;
        let mut next = {
            let current = state.settings.read().await;
            if expected_revision.as_deref().is_some_and(|expected| {
                expected.trim().trim_matches('"') != settings_revision(&current).trim_matches('"')
            }) {
                return Err(SaveFailure::Conflict);
            }
            let mut next = build(&current).map_err(SaveFailure::Invalid)?;
            next.schema_version = current.schema_version;
            next
        };
        // Filters, engine ranges, channel/server ids and AI text limits, all in one place.
        next.sanitize();
        let persisted = next.clone();
        let settings_path = state.settings_path.clone();
        tokio::task::spawn_blocking(move || persisted.save_to(&settings_path))
            .await
            .map_err(|e| SaveFailure::Write(e.to_string()))?
            .map_err(|e| SaveFailure::Write(e.to_string()))?;
        *state.settings.write().await = next.clone();
        Ok(next)
    })
    .await
    .unwrap_or_else(|e| Err(SaveFailure::Write(e.to_string())))
}

async fn save_settings(
    State(state): State<WebState>,
    headers: axum::http::HeaderMap,
    Json(new_settings): Json<AppSettings>,
) -> Response {
    // The body replaces all settings: a save that does not say which version it is based on is
    // rejected.
    let Some(expected_revision) = headers
        .get(header::IF_MATCH)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
    else {
        return (
            StatusCode::PRECONDITION_REQUIRED,
            Json(serde_json::json!({"success": false, "error": "If-Match header required"})),
        )
            .into_response();
    };
    let update = commit_settings(state, Some(expected_revision), move |_| Ok(new_settings)).await;
    match update {
        Ok(settings) => (
            StatusCode::OK,
            revision_header(&settings_revision(&settings)),
            Json(serde_json::json!({"success": true, "settings": settings})),
        )
            .into_response(),
        Err(SaveFailure::Conflict) => (
            StatusCode::PRECONDITION_FAILED,
            Json(serde_json::json!({
                "success": false,
                "conflict": true,
                "error": "The settings were changed in another tab"
            })),
        )
            .into_response(),
        Err(failure) => {
            error!("Settings transaction failed: {failure:?}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    serde_json::json!({"success": false, "error": "The settings could not be saved; check the server log"}),
                ),
            )
                .into_response()
        }
    }
}

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

/// Embedded assets of the panel, compiled into the binary: `src/web/ui` is not needed at runtime,
/// while the view layer lives in real HTML/CSS/JS files.
const INDEX_HTML: &str = include_str!("ui/index.html");
const APP_CSS: &str = include_str!("ui/app.css");
const APP_JS: &str = include_str!("ui/app.js");

/// The panel's stylesheet (embedded). Cache headers and the ETag come from the middleware.
async fn app_css_handler() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], APP_CSS)
}

/// The panel's client logic (embedded). Without inline event handlers the CSP can stay at
/// `script-src 'self'`.
async fn app_js_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        APP_JS,
    )
}

#[cfg(test)]
mod tests {

    #[test]
    fn ready_url_follows_webui_startup_rules() {
        let token = "x".repeat(32);
        assert_eq!(
            ready_url(&token, None, None).as_deref(),
            Some("http://127.0.0.1:3000/api/ready")
        );
        assert_eq!(
            ready_url(&token, Some("0.0.0.0"), Some(" 8080 ")).as_deref(),
            Some("http://127.0.0.1:8080/api/ready")
        );
        assert_eq!(
            ready_url(&token, Some("::"), Some("wrong")).as_deref(),
            Some("http://[::1]:3000/api/ready")
        );
        assert_eq!(
            ready_url(&token, Some("192.168.1.5"), None).as_deref(),
            Some("http://192.168.1.5:3000/api/ready")
        );
        // Without a WebUI there is no endpoint to poll.
        assert_eq!(ready_url("", None, None), None);
        assert_eq!(ready_url("short", None, None), None);
        assert_eq!(ready_url(&token, Some("broken"), None), None);
    }
    use super::*;

    fn config() -> Config {
        Config {
            discord_token: "test-token".to_string(),
            delete_original: true,
            groq_api_key: None,
            gemini_api_key: None,
            reddit_client_id: "test-id".to_string(),
            instagram_sessionid: None,
            web_port: 8123,
            dev_guild_id: None,
            owner_id: None,
        }
    }

    /// The panel's header information comes from the real configuration: no fixed "PORT: 3000".
    #[test]
    fn info_payload_carries_version_and_port() {
        let info = WebInfo::from_config(&config());

        assert_eq!(info.port, 8123);
        assert_eq!(info.version, crate::version::SEMVER);
        // The version fields must match the values embedded at build time, so the panel and
        // `/api/info` show exactly which binary is running.
        assert_eq!(info.full_version, crate::version::FULL);
        assert_eq!(info.display_version, crate::version::DISPLAY);
        assert_eq!(info.is_release, crate::version::IS_RELEASE);
        assert_eq!(info.git_sha, crate::version::GIT_SHA);
        assert_eq!(info.git_tag.as_deref(), crate::version::tag());
        assert_eq!(info.commits_since_tag, crate::version::commits_since_tag());
        assert_eq!(info.build_date, crate::version::BUILD_DATE);
        assert_eq!(info.target, crate::version::TARGET);
        assert!(
            info.full_version.starts_with('v'),
            "panel format: {}",
            info.full_version
        );
    }

    /// **Asset contract:** the view layer lives in separate files (`ui/index.html` / `ui/app.css` /
    /// `ui/app.js`), so the link between panel and settings model is a contract the compiler cannot
    /// see. This test catches broken links: a client using an id missing from the HTML, a class
    /// without a style, a settings field without a panel control, or an API request without a
    /// server route.
    #[test]
    fn panel_assets_agree_on_ids_classes_controls_and_routes() {
        use std::collections::BTreeSet;

        /// Collects the pattern's first group as a set.
        fn capture(haystack: &str, pattern: &str) -> BTreeSet<String> {
            regex::Regex::new(pattern)
                .expect("the pattern must be valid")
                .captures_iter(haystack)
                .map(|captures| captures[1].to_string())
                .collect()
        }

        let page_ids = capture(INDEX_HTML, r#"id="([^"]+)""#);
        assert!(page_ids.len() > 50, "panel fields seem to be missing");

        // 1) The client uses only ids that exist on the page.
        let looked_up = capture(APP_JS, r"\$\('([^']+)'\)");
        assert!(
            !looked_up.is_empty(),
            "the client logic must look up fields"
        );
        let missing_ids: Vec<&String> = looked_up.difference(&page_ids).collect();
        assert!(
            missing_ids.is_empty(),
            "ids missing from the panel: {missing_ids:?}"
        );

        // 2) Every class the client toggles has a style.
        let toggled = capture(APP_JS, r"classList\.(?:add|remove|toggle)\(\s*'([\w-]+)'");
        let styled = capture(APP_CSS, r"\.([A-Za-z][\w-]*)");
        let unstyled: Vec<&String> = toggled.difference(&styled).collect();
        assert!(unstyled.is_empty(), "classes without a style: {unstyled:?}");

        // 3) Panel keys match the real settings schema **both ways**: a missing key is a setting
        // that cannot be edited,
        //    an extra one a value that silently disappears.
        let engine = serde_json::to_value(crate::settings::EngineSettings::default())
            .expect("the engine settings must serialize");
        let engine = engine
            .as_object()
            .expect("the engine settings must be an object");

        let booleans = |value: &serde_json::Value| value.is_boolean();
        let expected_switches: BTreeSet<String> = engine
            .iter()
            .filter(|(_, value)| booleans(value))
            .map(|(key, _)| key.clone())
            .collect();
        assert_eq!(
            capture(INDEX_HTML, r#"data-engine-switch="([a-z_]+)""#),
            expected_switches,
            "every boolean engine setting must have a panel switch"
        );

        let expected_ranges: BTreeSet<String> = engine
            .iter()
            .filter(|(_, value)| value.is_number())
            .map(|(key, _)| key.clone())
            .collect();
        assert_eq!(
            capture(INDEX_HTML, r#"data-engine-range="([a-z_]+)""#),
            expected_ranges,
            "numeric engine settings must have a slider in the panel"
        );

        let expected_emojis: BTreeSet<String> = engine["emojis"]
            .as_object()
            .expect("the emoji set must be an object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            capture(INDEX_HTML, r#"data-emoji-key="([a-z_]+)""#),
            expected_emojis,
            "every field of the emoji set must have a box"
        );

        let modules = serde_json::to_value(crate::settings::AppSettings::default().modules)
            .expect("the modules must serialize");
        let module_keys: BTreeSet<String> = modules
            .as_object()
            .expect("the modules must be an object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            capture(INDEX_HTML, r#"data-module-key="([a-z_]+)""#),
            module_keys,
            "every module must have a panel switch"
        );

        // 4) The client calls only API paths defined on the server (see `build_router`).
        let routed: BTreeSet<String> = [
            "/api/settings",
            "/api/info",
            "/api/discord/roles",
            "/api/discord/channels",
            "/api/health",
            "/api/auth/logout",
            "/api/ready",
            "/api/metrics",
            "/api/logs",
        ]
        .iter()
        .map(|path| (*path).to_string())
        .collect();
        let called = capture(APP_JS, r"'(/api/[a-z/]*[a-z])'");
        assert!(!called.is_empty(), "the panel must call API endpoints");
        let unrouted: Vec<&String> = called.difference(&routed).collect();

        // 5) **Single resolution logic:** the panel must resolve server settings per section,
        // sparsely (same semantics
        //    as `AppSettings::layered` in Rust), and send only pinned sections. Otherwise a server
        //    record would become
        //    a full copy again.
        for marker in [
            "function resolveSettings",
            "function buildGuildsPayload",
            "function resetBlockToGlobal",
        ] {
            assert!(
                APP_JS.contains(marker),
                "no trace of sparse per-section resolution in the panel: {marker}"
            );
        }
        assert!(
            unrouted.is_empty(),
            "API paths without a route: {unrouted:?}"
        );
    }

    /// The panel HTML must be **balanced** and **nested as expected**.
    ///
    /// With a single unclosed `<div>`, the browser's error correction puts ALL following sections
    /// into the wrong container. That once broke the "media" section: leftover `<div class="tile
    /// tile--static">` + `<div class="tile-body">` wrappers squeezed the rest of the grid into
    /// narrow columns.
    #[test]
    fn panel_markup_is_balanced_and_nested_as_expected() {
        // Comments are stripped so that `<...>` sequences inside them are not taken for tags.
        let mut html = INDEX_HTML.to_string();
        while let (Some(start), Some(end)) = (html.find("<!--"), html.find("-->")) {
            if end < start {
                break;
            }
            html.replace_range(start..end + 3, "");
        }

        const VOID: [&str; 14] = [
            "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
            "source", "track", "wbr",
        ];
        let tag = regex::Regex::new(r"<(/?)([a-zA-Z][a-zA-Z0-9-]*)([^>]*)>")
            .expect("the pattern is valid");

        // Stack of (tag name, raw opening tag); the raw tag is kept for the class check.
        let mut stack: Vec<(String, String)> = Vec::new();
        // Ancestors of the grids: trapped inside a `tile`, their fields get squeezed into narrow
        // columns.
        let mut gridd_ancestors: Vec<(String, Vec<String>)> = Vec::new();
        const GRIDS: [&str; 3] = ["tile-grid", "range-grid", "emoji-grid"];

        for captures in tag.captures_iter(&html) {
            let closing = &captures[1] == "/";
            let name = captures[2].to_lowercase();
            let raw = captures[0].to_string();
            let rest = captures[3].trim();

            for grid in GRIDS {
                if raw.contains(&format!("class=\"{grid}\"")) {
                    gridd_ancestors.push((
                        grid.to_string(),
                        stack.iter().map(|(_, raw)| raw.clone()).collect(),
                    ));
                }
            }

            // Void elements and self-closing tags do not go on the stack.
            if VOID.contains(&name.as_str()) || rest.ends_with('/') {
                continue;
            }

            if closing {
                let (opened, _) = stack
                    .pop()
                    .unwrap_or_else(|| panic!("extra closing tag: </{name}>"));
                assert_eq!(
                    opened, name,
                    "wrong closing tag: expected <{opened}>, got </{name}>"
                );
            } else {
                stack.push((name, raw));
            }
        }

        assert!(stack.is_empty(), "unclosed tags: {stack:?}");
        assert!(
            !html.contains("tile--static"),
            "the removed wrapper class must not return: it caused the imbalance"
        );

        // A grid must not be a child of another `tile` (its content would land in the row flex of a
        // `tile--static`).
        for grid in GRIDS {
            assert!(
                gridd_ancestors.iter().any(|(name, _)| name == grid),
                "`{grid}` not found in the panel"
            );
        }
        for (grid, ancestors) in &gridd_ancestors {
            assert!(
                !ancestors.iter().any(|tag| tag.contains("tile")),
                "`{grid}` is trapped inside a `tile`: {ancestors:?}"
            );
        }
    }

    /// The CSP allows only `script-src 'self'`, so the panel must have no **inline** code or event
    /// handlers; otherwise the hardening would silently break it.
    #[test]
    fn panel_has_no_inline_scripts_or_handlers() {
        assert_eq!(
            INDEX_HTML.matches("<script").count(),
            1,
            "the client logic must be loaded from a single external file"
        );
        assert!(
            INDEX_HTML.contains(r#"<script src="/app.js""#),
            "the script tag must point at the external file"
        );

        for attribute in [
            "onclick=",
            "onchange=",
            "oninput=",
            "onsubmit=",
            "onkeyup=",
            "onkeydown=",
            "onblur=",
            "onfocus=",
            "onload=",
            "onerror=",
            "onmouseover=",
            "ondragstart=",
        ] {
            assert!(
                !INDEX_HTML.contains(attribute),
                "an inline event handler is incompatible with the CSP: {attribute}"
            );
        }
        assert!(
            !INDEX_HTML.contains("style=\""),
            "no inline styles (assignment through the CSSOM is fine)"
        );
        assert!(
            !APP_JS.contains("new Function(") && !APP_JS.contains("eval("),
            "the CSP blocks eval/Function"
        );
    }

    /// Checks the panel, its embedded assets and the API endpoints with real HTTP requests.
    #[tokio::test]
    async fn web_api_serves_the_panel_and_info_payload() {
        let settings_path = std::env::temp_dir().join(format!(
            "botgek-web-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = WebState {
            settings: Arc::new(RwLock::new(AppSettings::default())),
            http: Arc::new(serenity::all::Http::new("test-token")),
            cache: Arc::new(serenity::all::Cache::new()),
            info: WebInfo::from_config(&config()),
            auth: auth::Auth::new("test-administrator-token-32-characters".into(), false, None)
                .unwrap(),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            settings_path: Arc::new(settings_path.clone()),
            roles_cache: Arc::new(tokio::sync::Mutex::new(None)),
            channels_cache: Arc::new(tokio::sync::Mutex::new(None)),
            config: Arc::new(config()),
            client: reqwest::Client::new(),
            mcp: Some(crate::mcp::Auth::new("test-mcp-token-32-characters-long".into()).unwrap()),
            started: std::time::Instant::now(),
        };

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener");
        let addr = listener.local_addr().expect("adres");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(state)).await;
        });

        let base = format!("http://{addr}");
        let anonymous = reqwest::Client::new();
        assert_eq!(
            anonymous
                .get(format!("{base}/api/settings"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            anonymous
                .post(format!("{base}/api/auth/login"))
                .json(&serde_json::json!({"token":"incorrect"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            anonymous
                .post(format!("{base}/api/auth/login"))
                .header("x-botgek-request", "1")
                .json(&serde_json::json!({"token":"incorrect"}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let login = reqwest::Client::new()
            .post(format!("{base}/api/auth/login"))
            .header("x-botgek-request", "1")
            .json(&serde_json::json!({"token": "test-administrator-token-32-characters"}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::NO_CONTENT);
        let cookie = login.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::COOKIE, cookie.parse().unwrap());
        let client = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .unwrap();

        check_panel_assets_and_info(&client, &base).await;
        check_health_and_security_headers(&client, &base).await;
        check_settings_limits_and_logs(&client, &base, &settings_path).await;
        check_concurrent_settings_and_logout(&client, &base, &settings_path).await;
        server.abort();
    }

    async fn check_panel_assets_and_info(client: &reqwest::Client, base: &str) {
        // 1) The panel (HTML) is served: dynamic fields and embedded asset links.
        let page = client
            .get(format!("{base}/"))
            .send()
            .await
            .expect("panel request")
            .text()
            .await
            .expect("panel body");
        assert!(
            page.contains("id=\"app-version\""),
            "the version field must be in the panel"
        );
        assert!(
            page.contains("id=\"system-status\""),
            "the status field must be in the panel"
        );
        assert!(
            page.contains("/app.css"),
            "the panel must request its stylesheet"
        );
        assert!(
            page.contains("/app.js"),
            "the panel must request its client logic"
        );
        assert!(
            !page.contains("server-inheritance-notice"),
            "the removed dead element must not be in the panel"
        );
        // The panel has no inline event handlers or styles, which is why the hardened CSP
        // (script-src 'self') is enough.
        assert!(
            !page.contains("onclick="),
            "an inline event handler is incompatible with the CSP"
        );
        assert!(!page.contains("style=\""), "no inline styles");

        // 2) Stylesheet: correct content type + layer order contract.
        let css_response = client
            .get(format!("{base}/app.css"))
            .send()
            .await
            .expect("css request");
        assert_eq!(css_response.status(), reqwest::StatusCode::OK);
        assert!(
            css_response.headers()[reqwest::header::CONTENT_TYPE]
                .to_str()
                .expect("css content type")
                .starts_with("text/css"),
            "css must be served with the correct content type"
        );
        let css = css_response.text().await.expect("css body");
        // Regression: the dropdown ended up behind the next panel. Panels must have no
        // backdrop-filter (it creates a stacking context) and the dropdown layer must be above the
        // command bar.
        assert!(
            !css.contains("backdrop-filter:"),
            "backdrop-filter put the dropdown behind the next panel"
        );
        assert!(
            css.contains("--z-dropdown: 200"),
            "the dropdown layer must be defined"
        );
        assert!(
            css.contains("z-index: var(--z-dropdown)"),
            "the dropdown must be above the command bar"
        );

        // 3) The client logic is served: calls /api/info and writes the dynamic fields.
        let js_response = client
            .get(format!("{base}/app.js"))
            .send()
            .await
            .expect("js request");
        assert_eq!(js_response.status(), reqwest::StatusCode::OK);
        let js = js_response.text().await.expect("js body");
        assert!(js.contains("fetchInfo()"), "the panel must call /api/info");
        assert!(
            js.contains("'app-version'"),
            "the version field must be filled"
        );
        assert!(
            js.contains("'system-status'"),
            "the status field must be filled"
        );

        // 4) /api/info returns the real version and port.
        let info: serde_json::Value = client
            .get(format!("{base}/api/info"))
            .send()
            .await
            .expect("info request")
            .json()
            .await
            .expect("info body");
        assert_eq!(info["port"], 8123);
        assert_eq!(info["version"], crate::version::SEMVER);
        assert_eq!(info["full_version"], crate::version::FULL);
        assert_eq!(info["is_release"], crate::version::IS_RELEASE);
        assert_eq!(info["git_sha"], crate::version::GIT_SHA);
        assert_eq!(info["build_date"], crate::version::BUILD_DATE);
        assert_eq!(info["target"], crate::version::TARGET);

        // 5) /api/settings does not return the old `role_filter` field (role_filters is the only
        // truth).
        let settings: serde_json::Value = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .expect("settings request")
            .json()
            .await
            .expect("settings body");
        assert!(
            settings.get("role_filter").is_none(),
            "the old duplicate field must not appear in the API"
        );
        assert_eq!(settings["modules"]["ai_chat"], true);
    }

    async fn check_health_and_security_headers(client: &reqwest::Client, base: &str) {
        // 6) The security headers apply to assets too; the hardened CSP allows no inline scripts
        // (the panel loads
        //    /app.js for that reason).
        let health = client
            .get(format!("{base}/api/health"))
            .send()
            .await
            .expect("health request");
        assert_eq!(health.status(), reqwest::StatusCode::OK);
        assert_eq!(health.text().await.expect("health body"), "OK");
        // Readiness is readable without a login (HEALTHCHECK); Discord is not connected in the test
        // environment.
        let ready = reqwest::Client::new()
            .get(format!("{base}/api/ready"))
            .send()
            .await
            .expect("readiness request");
        assert_eq!(ready.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);

        for (path, content_type) in [
            ("/", "text/html"),
            ("/app.css", "text/css"),
            ("/app.js", "text/javascript"),
        ] {
            let response = client
                .get(format!("{base}{path}"))
                .send()
                .await
                .expect("asset request");
            assert_eq!(response.status(), reqwest::StatusCode::OK, "{path}");
            let headers = response.headers().clone();

            let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
            assert!(
                header("content-type").is_some_and(|value| value.starts_with(content_type)),
                "{path} content type: {:?}",
                header("content-type")
            );
            if path == "/" {
                assert_eq!(
                    header("cache-control"),
                    Some("no-store"),
                    "{path} must not be cached"
                );
            } else {
                // Static asset: revalidated, returns 304 for the same ETag.
                assert_eq!(header("cache-control"), Some("no-cache"), "{path}");
                let etag = header("etag").expect("there must be an ETag").to_string();
                let again = client
                    .get(format!("{base}{path}"))
                    .header("if-none-match", &etag)
                    .send()
                    .await
                    .expect("revalidation");
                assert_eq!(again.status(), reqwest::StatusCode::NOT_MODIFIED, "{path}");
            }
            assert_eq!(header("x-content-type-options"), Some("nosniff"), "{path}");
            assert_eq!(header("x-frame-options"), Some("DENY"), "{path}");
            assert_eq!(
                header("referrer-policy"),
                Some("strict-origin-when-cross-origin"),
                "{path}"
            );

            let csp = header("content-security-policy").expect("there must be a CSP header");
            assert!(csp.contains("script-src 'self'"), "{path} CSP: {csp}");
            assert!(
                !csp.contains("script-src 'unsafe-inline'"),
                "{path} must not allow inline scripts: {csp}"
            );
        }
    }

    /// Current revision of the settings (for `If-Match`).
    async fn revision(client: &reqwest::Client, base: &str) -> String {
        let loaded = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .unwrap();
        loaded.headers()["etag"].to_str().unwrap().to_string()
    }

    async fn check_settings_limits_and_logs(
        client: &reqwest::Client,
        base: &str,
        settings_path: &std::path::Path,
    ) {
        assert_eq!(
            client
                .post(format!("{base}/api/settings"))
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        // A save without a revision (a panel that never loaded the settings) would reset everything
        // to defaults.
        let blind = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .json(&serde_json::json!({}));
        assert_eq!(
            blind.send().await.unwrap().status(),
            StatusCode::PRECONDITION_REQUIRED
        );
        // A settings body over the general 64 KB limit is accepted; one over the settings limit is
        // rejected.
        for (padding, status) in [
            (100 * 1024, StatusCode::OK),
            (SETTINGS_BODY_LIMIT, StatusCode::PAYLOAD_TOO_LARGE),
        ] {
            let response = client
                .post(format!("{base}/api/settings"))
                .header("x-botgek-request", "1")
                .header("if-match", revision(client, base).await)
                .header("content-type", "application/json")
                .body(format!("{{}}{}", " ".repeat(padding)))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), status);
        }
        let saved = client.post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", revision(client, base).await)
            .json(&serde_json::json!({"schema_version":999,"role_filters":{"spotify":{"mode":"allowlist","roles":[" 42 ", "bad", "42"]}}}))
            .send().await.unwrap();
        assert_eq!(saved.status(), StatusCode::OK);
        let saved: serde_json::Value = saved.json().await.unwrap();
        assert_eq!(
            saved["settings"]["schema_version"],
            crate::settings::SETTINGS_SCHEMA_VERSION
        );
        assert_eq!(
            saved["settings"]["role_filters"]["spotify"]["roles"],
            serde_json::json!(["42"])
        );
        let disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(settings_path).unwrap()).unwrap();
        assert_eq!(disk, saved["settings"]);
        assert_eq!(
            client
                .get(format!("{base}/api/settings"))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap(),
            disk
        );
        assert_eq!(
            client
                .get(format!("{base}/api/ready"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            client
                .get(format!("{base}/api/metrics"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        // Recent events: an array for a logged-in client; rejected without a login.
        let logs = client.get(format!("{base}/api/logs")).send().await.unwrap();
        assert_eq!(logs.status(), StatusCode::OK);
        assert!(logs.json::<serde_json::Value>().await.unwrap().is_array());
        assert_eq!(
            reqwest::Client::new()
                .get(format!("{base}/api/logs"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    async fn check_concurrent_settings_and_logout(
        client: &reqwest::Client,
        base: &str,
        settings_path: &std::path::Path,
    ) {
        let loaded = revision(client, base).await;
        let first = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", &loaded)
            .json(&serde_json::json!({"modules":{"twitter":false}}));
        let second = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", &loaded)
            .json(&serde_json::json!({"modules":{"twitter":true}}));
        let (first, second) = tokio::join!(first.send(), second.send());
        let mut statuses = [first.unwrap().status(), second.unwrap().status()];
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            [StatusCode::OK, StatusCode::PRECONDITION_FAILED],
            "only one save may pass for the same revision"
        );
        let published: serde_json::Value = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let persisted: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(settings_path).unwrap()).unwrap();
        assert_eq!(
            published, persisted,
            "concurrent writes publish the same state to memory and disk"
        );

        // Two tabs load the same revision; the first save passes, the second one from the stale
        // view gets 412 and does not overwrite the first.
        let loaded = revision(client, base).await;
        let tab_a = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", &loaded)
            .json(&serde_json::json!({"modules":{"reddit":false}}))
            .send()
            .await
            .unwrap();
        assert_eq!(tab_a.status(), StatusCode::OK);
        let new_revision = tab_a
            .headers()
            .get("etag")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(new_revision, loaded, "a save must change the revision");
        let tab_b = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", &loaded)
            .json(&serde_json::json!({"modules":{"tiktok":false}}))
            .send()
            .await
            .unwrap();
        assert_eq!(tab_b.status(), StatusCode::PRECONDITION_FAILED);
        let current: serde_json::Value = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            current["modules"]["reddit"], false,
            "the first tab's save must be kept"
        );
        assert_eq!(
            current["modules"]["tiktok"], true,
            "the stale tab's save must not be applied"
        );
        let published = current;
        std::fs::remove_file(settings_path).unwrap();
        std::fs::create_dir(settings_path).unwrap();
        let failed = client
            .post(format!("{base}/api/settings"))
            .header("x-botgek-request", "1")
            .header("if-match", &new_revision)
            .json(&serde_json::json!({"ai":{"model":"must-not-publish"}}))
            .send()
            .await
            .unwrap();
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            client
                .get(format!("{base}/api/settings"))
                .send()
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap(),
            published
        );
        std::fs::remove_dir(settings_path).unwrap();
        assert_eq!(
            client
                .post(format!("{base}/api/auth/logout"))
                .header("x-botgek-request", "1")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            client
                .get(format!("{base}/api/settings"))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    /// `/mcp` is independent of the panel session: it needs a Bearer token and answers both the
    /// 2026-07-28 (`server/discover`/`tools/*`) and the old `initialize` flow.
    #[tokio::test]
    async fn mcp_endpoint_authenticates_and_serves_tools() {
        const TOKEN: &str = "test-mcp-token-32-characters-long";
        let settings_path = std::env::temp_dir().join(format!(
            "botgek-mcp-test-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path_for_disk = settings_path.clone();
        let state = WebState {
            settings: Arc::new(RwLock::new(AppSettings::default())),
            http: Arc::new(serenity::all::Http::new("test-token")),
            cache: Arc::new(serenity::all::Cache::new()),
            info: WebInfo::from_config(&config()),
            auth: auth::Auth::new("test-administrator-token-32-characters".into(), false, None)
                .unwrap(),
            save_lock: Arc::new(tokio::sync::Mutex::new(())),
            settings_path: Arc::new(settings_path),
            roles_cache: Arc::new(tokio::sync::Mutex::new(None)),
            channels_cache: Arc::new(tokio::sync::Mutex::new(None)),
            config: Arc::new(config()),
            client: reqwest::Client::new(),
            mcp: Some(crate::mcp::Auth::new(TOKEN.into()).unwrap()),
            started: std::time::Instant::now(),
        };

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("test listener");
        let addr = listener.local_addr().expect("adres");
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, build_router(state)).await;
        });
        let base = format!("http://{addr}");
        let http = reqwest::Client::new();

        let unauthorized = http
            .post(format!("{base}/mcp"))
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .expect("unauthorized request");
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);

        let listed = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header("mcp-protocol-version", "2026-07-28")
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/list",
                "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}
            }))
            .send()
            .await
            .expect("tool list");
        assert_eq!(listed.status(), StatusCode::OK);
        let listed: serde_json::Value = listed.json().await.expect("JSON body");
        assert_eq!(listed["result"]["resultType"], "complete");
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(names.contains(&"convert_preview"), "{names:?}");
        assert!(names.contains(&"settings_patch"), "{names:?}");

        let status = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": "bot_status", "arguments": {}}
            }))
            .send()
            .await
            .expect("tool call");
        assert_eq!(status.status(), StatusCode::OK);
        let status: serde_json::Value = status.json().await.expect("JSON body");
        assert_eq!(status["result"]["isError"], false);
        let text = status["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        assert!(text.contains("\"semver\""), "{text}");
        assert!(text.contains(crate::version::SEMVER), "{text}");
        // The database summary is collected in `store::blocking`; if the worker failed the field
        // would be `null`.
        assert!(text.contains("\"max_records\""), "{text}");

        check_mcp_protocol(&http, &base, TOKEN).await;
        // Settings can be changed through MCP: same normalization and disk write.
        let patched = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "settings_patch",
                    "arguments": {"patch": {"modules": {"tiktok": false}}}
                }
            }))
            .send()
            .await
            .expect("settings patch");
        let patched: serde_json::Value = patched.json().await.expect("JSON body");
        assert_eq!(patched["result"]["isError"], false, "{patched}");
        let disk =
            std::fs::read_to_string(&path_for_disk).expect("the settings file must be written");
        let disk: serde_json::Value = serde_json::from_str(&disk).expect("valid JSON");
        assert_eq!(disk["modules"]["tiktok"], false);
        let _ = std::fs::remove_file(&path_for_disk);

        let legacy = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "initialize",
                "params": {"protocolVersion": "2024-11-05"}
            }))
            .send()
            .await
            .expect("old handshake");
        let legacy: serde_json::Value = legacy.json().await.expect("JSON body");
        assert_eq!(legacy["result"]["protocolVersion"], "2024-11-05");

        server.abort();
    }

    async fn check_mcp_protocol(http: &reqwest::Client, base: &str, token: &str) {
        // `logging/setLevel` is a request: it gets a JSON-RPC result, not an empty 202.
        let set_level = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "logging/setLevel",
                "params": {"level": "debug"}
            }))
            .send()
            .await
            .expect("log level");
        assert_eq!(set_level.status(), StatusCode::OK);
        let set_level: serde_json::Value = set_level.json().await.expect("JSON body");
        assert_eq!(set_level["id"], 5);
        assert!(set_level["result"].is_object(), "{set_level}");

        // An unknown tool is a protocol error (-32602), not a tool result.
        let unknown = http
            .post(format!("{base}/mcp"))
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {"name": "olmayan_arac", "arguments": {}}
            }))
            .send()
            .await
            .expect("unknown tool");
        let unknown: serde_json::Value = unknown.json().await.expect("JSON body");
        assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    }
}
