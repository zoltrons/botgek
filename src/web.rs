//! Internal HTTP server: health endpoints and the operator's MCP endpoint (`/mcp`). Server settings
//! are edited in Discord (`commands::settings`); there is no web panel.

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use std::net::SocketAddr;
use std::sync::Arc;
use tracing::{error, info};

use crate::config::Config;
use crate::settings::SharedSettings;

#[derive(Clone)]
pub struct WebState {
    pub settings: SharedSettings,
    pub http: Arc<serenity::all::Http>,
    pub cache: Arc<serenity::all::Cache>,
    pub settings_path: Arc<std::path::PathBuf>,
    /// Resolved `.env` configuration (for MCP `convert_preview` and the status summary).
    pub config: Arc<Config>,
    /// Shared HTTP client used for conversion previews.
    pub client: reqwest::Client,
    /// MCP Bearer authentication; without `MCP_TOKEN` the endpoint is closed.
    pub mcp: Option<Arc<crate::mcp::Auth>>,
    /// Start of the process (MCP `bot_status` uptime).
    pub started: std::time::Instant,
}

pub async fn start_web_server(
    settings: SharedSettings,
    config: &Config,
    http: Arc<serenity::all::Http>,
    cache: Arc<serenity::all::Cache>,
    client: reqwest::Client,
) {
    let port = config.web_port;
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
        error!("HTTP server disabled: invalid WEB_BIND");
        return;
    };
    let app = build_router(WebState {
        settings,
        http,
        cache,
        settings_path: Arc::new(crate::settings::resolve_settings_path()),
        config: Arc::new(config.clone()),
        client,
        mcp,
        started: std::time::Instant::now(),
    });

    match tokio::net::TcpListener::bind(SocketAddr::from((bind, port))).await {
        Ok(listener) => {
            if let Err(e) = axum::serve(listener, app).await {
                error!("HTTP server error: {:?}", e);
            }
        }
        Err(e) => {
            error!("HTTP server could not bind to port {}: {:?}", port, e);
        }
    }
}

/// Routes of the server (production and tests use the same structure).
fn build_router(state: WebState) -> Router {
    Router::new()
        .route("/api/health", get(health_check))
        // Returns only two booleans; the container HEALTHCHECK (`botgek --healthcheck`) reads it.
        .route("/api/ready", get(readiness))
        .route(
            "/mcp",
            post(crate::mcp::handle)
                .get(crate::mcp::method_not_allowed)
                .delete(crate::mcp::method_not_allowed),
        )
        .layer(DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

/// Readiness address for `botgek --healthcheck`; `None` if this environment does not start the
/// server (`WEB_BIND` is not an IP). When listening on all interfaces (`0.0.0.0`) the loopback
/// address of the same family is polled.
pub fn ready_url(bind: Option<&str>, port: Option<&str>) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::AppSettings;
    use tokio::sync::RwLock;

    #[test]
    fn ready_url_follows_server_startup_rules() {
        let url = |bind, port| ready_url(bind, port);
        assert_eq!(
            url(None, None).as_deref(),
            Some("http://127.0.0.1:3000/api/ready")
        );
        assert_eq!(
            url(Some("0.0.0.0"), Some(" 8080 ")).as_deref(),
            Some("http://127.0.0.1:8080/api/ready")
        );
        assert_eq!(
            url(Some("::"), Some("wrong")).as_deref(),
            Some("http://[::1]:3000/api/ready")
        );
        assert_eq!(url(Some("broken"), None), None);
    }

    fn config() -> Config {
        Config {
            discord_token: "test-token".to_string(),
            delete_original: true,
            groq_api_key: None,
            gemini_api_key: None,
            reddit_client_id: "test-id".to_string(),
            instagram_sessionid: None,
            x_auth_token: None,
            web_port: 8123,
            dev_guild_id: None,
            owner_id: None,
        }
    }

    /// `/mcp` needs a Bearer token and answers both the 2026-07-28 (`server/discover`/`tools/*`) and the old `initialize` flow.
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
            settings_path: Arc::new(settings_path),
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
