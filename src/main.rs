mod ai;
mod alerts;
#[cfg(test)]
mod benchmarks;
mod commands;
mod config;
mod converters;
mod handler;
mod letterboxd_feed;
mod locale;
mod logs;
mod mcp;
mod policy;
mod presence;
#[cfg(test)]
mod proptests;
mod settings;
mod store;
mod telemetry;
mod utils;
mod version;
mod web;

use std::sync::Arc;
use tokio::sync::RwLock;

use config::Config;
use handler::Handler;
use serenity::all::{Client, GatewayIntents};
use tracing::error;
use tracing::info;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Command line usage (`botgek --help`).
const USAGE: &str = "\
botgek — Discord link converter + AI bot

Usage:
  botgek            start the bot (.env + settings.json)
  botgek --version  print the version details (version, sha, date, target, tag)
  botgek --healthcheck  poll /api/ready of the running bot (Docker HEALTHCHECK)
  botgek --help     print this text

Configuration: .env (see .env.example), settings.json (bot-wide defaults) and /settings in
Discord (per server).";

/// Interpretation of a command line flag.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CliAction {
    /// Start the bot normally.
    Run,
    /// `--version` / `-V`: print the version details.
    Version,
    /// `--help` / `-h`: print the usage.
    Help,
    /// `--healthcheck`: poll the running bot's readiness endpoint (0 = healthy).
    Healthcheck,
    /// Unknown flag (usage error → exit code 2).
    Unknown(String),
}

/// Interprets the first argument. Pure function, called directly by tests.
fn parse_cli_arg(arg: Option<&str>) -> CliAction {
    match arg {
        None => CliAction::Run,
        Some("--version" | "-V") => CliAction::Version,
        Some("--help" | "-h") => CliAction::Help,
        Some("--healthcheck") => CliAction::Healthcheck,
        Some(other) => CliAction::Unknown(other.to_string()),
    }
}

/// Endpoints used for sending cards/fetching data. DNS + TCP + TLS handshakes are paid once per
/// endpoint; if the pool goes idle, **every conversion** pays again (measured: ~150-250 ms on the
/// Discord POST).
const KEEPALIVE_TARGETS: [(&str, &str); 11] = [
    // X data (FxTwitter API)
    (
        "https://api.fxtwitter.com/i/status/20",
        converters::builtin::USER_AGENT,
    ),
    // X data (vxTwitter API), the fallback
    (
        "https://api.vxtwitter.com/i/status/20",
        converters::builtin::USER_AGENT,
    ),
    // Discord REST: sending cards (uses a client separate from serenity's)
    (
        "https://discord.com/api/v10/gateway",
        converters::builtin::DISCORD_USER_AGENT,
    ),
    // Media CDN: cards carry these links
    (
        "https://pbs.twimg.com/media/",
        converters::builtin::USER_AGENT,
    ),
    // Endpoints on the critical path of the data phase; robots.txt is a few hundred bytes. Measured
    // cost of a cold connection: Reddit OAuth ~100 ms, Instagram ~160 ms, Instagram app API ~500
    // ms, Xbox ~90 ms, Twitch GQL ~150 ms, TikTok ~200 ms.
    (
        "https://oauth.reddit.com/robots.txt",
        converters::builtin::USER_AGENT,
    ),
    (
        "https://www.instagram.com/robots.txt",
        converters::builtin::USER_AGENT,
    ),
    (
        "https://i.instagram.com/robots.txt",
        converters::builtin::USER_AGENT,
    ),
    (
        "https://www.xbox.com/robots.txt",
        converters::builtin::USER_AGENT,
    ),
    ("https://gql.twitch.tv/", converters::builtin::USER_AGENT),
    (
        "https://www.tiktok.com/robots.txt",
        converters::builtin::USER_AGENT,
    ),
    ("https://tnktok.com/", converters::builtin::USER_AGENT),
];

/// How long an idle connection stays in the pool.
///
/// Platforms outside the warmed endpoints ([`KEEPALIVE_TARGETS`]) connect only when used; with the
/// 90 s default, conversions a few minutes apart would pay for DNS + TCP + TLS every time. HTTP/2
/// PINGs keep idle connections alive and detect broken ones; a connection closed by the server is
/// opened again.
const POOL_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Polling interval that keeps the pool warm. Must be **shorter** than [`POOL_IDLE_TIMEOUT`], or
/// connections go idle between polls. Polling more often only sends needless requests to external
/// services.
const KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(240);

/// Sends a warmup request to one endpoint **in the background** (the response does not matter: the
/// point is to complete the DNS + TCP + TLS + HTTP/2 handshake).
async fn warm(client: &reqwest::Client, url: &str, user_agent: &str) {
    let Ok(response) = client
        .get(url)
        .header("user-agent", user_agent)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
    else {
        return;
    };
    // Dropping the Response without consuming the body can reset the HTTP/2 stream and keep the
    // connection from being reused for the next card.
    let _ = response.bytes().await;
}

/// Warms all endpoints, each request in its own task so that a slow one holds nobody up. Errors are
/// ignored (conversions work without warmup too).
fn warm_all(client: &reqwest::Client, reddit_client_id: &str) {
    for (url, user_agent) in KEEPALIVE_TARGETS {
        let client = client.clone();
        tokio::spawn(async move {
            warm(&client, url, user_agent).await;
        });
    }
    // Keeps the Reddit token off the critical path (~230 ms): no request while it is fresh, renewed
    // here when it is about to expire.
    let client = client.clone();
    let reddit_client_id = reddit_client_id.to_string();
    tokio::spawn(async move {
        converters::builtin::reddit::oauth_token(&client, &reddit_client_id).await;
    });
}

/// Warms the endpoints **at startup** so the first conversion does not wait for DNS + TLS, and
/// keeps the pool warm at regular intervals because conversions are infrequent.
fn prewarm_connections(client: &reqwest::Client, reddit_client_id: String) {
    let client = client.clone();
    tokio::spawn(async move {
        warm_all(&client, &reddit_client_id);
        let mut ticker = tokio::time::interval(KEEPALIVE_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // `interval` ticks immediately; the startup warmup is already done.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            warm_all(&client, &reddit_client_id);
        }
    });
}

/// Polls `/api/ready` of the bot in the same container; returns 0 if Discord and SQLite are fine.
///
/// If this environment does not start the HTTP server (broken `WEB_BIND`) there is no endpoint to
/// poll and the container counts as healthy.
async fn healthcheck() -> i32 {
    dotenvy::dotenv().ok();
    let Some(url) = web::ready_url(
        std::env::var("WEB_BIND").ok().as_deref(),
        std::env::var("WEB_PORT").ok().as_deref(),
    ) else {
        return 0;
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(4))
        .build()
    else {
        return 1;
    };
    match client.get(url).send().await {
        Ok(response) if response.status().is_success() => 0,
        Ok(response) => {
            eprintln!("not ready: {}", response.status());
            1
        }
        Err(err) => {
            eprintln!("poll failed: {err}");
            1
        }
    }
}

/// Returns on Ctrl+C or, on Unix, SIGTERM.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        // If registering SIGTERM fails, the process must at least shut down cleanly on Ctrl+C
        match signal(SignalKind::terminate()) {
            Ok(mut sigterm) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = sigterm.recv() => {}
                }
            }
            Err(err) => {
                tracing::warn!(
                    "SIGTERM listener could not be registered: {err:?}; listening for Ctrl+C only"
                );
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            error!("Signal listener could not be started: {err:?}");
            return;
        }
    }
}

#[tokio::main]
async fn main() {
    // CLI: version/usage flags are handled **before** the bot configuration, so `botgek --version`
    // works without a .env (systemd/CI/Docker diagnostics).
    match parse_cli_arg(std::env::args().nth(1).as_deref()) {
        CliAction::Run => {}
        CliAction::Version => {
            println!("botgek {}", version::summary());
            return;
        }
        CliAction::Help => {
            println!("{USAGE}");
            return;
        }
        CliAction::Healthcheck => std::process::exit(healthcheck().await),
        CliAction::Unknown(flag) => {
            eprintln!("unknown argument: {flag}\n");
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }

    // Load the .env file
    dotenvy::dotenv().ok();

    // Logging: terminal output + a bounded in-memory ring for MCP (`logs`), which never
    // writes to disk.
    let default_filter = "botgek=info,serenity=warn";
    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));

    tracing_subscriber::registry()
        .with(env_filter)
        .with(tracing_subscriber::fmt::layer())
        .with(logs::CaptureLayer)
        .init();

    info!("Starting Botgek...");
    telemetry::mark_started();
    // The version is embedded from the git tags at build time (`build.rs`): binary, commit and
    // target in one line.
    info!("Version: {}", version::summary());

    // Read the configuration
    let config = match Config::from_env() {
        Ok(c) => c,
        Err(err) => {
            error!("{}", err);
            std::process::exit(1);
        }
    };

    // Persistent record store (SQLite): card records, the Apps → Sil permission the AI guard and server settings.
    if let Err(reason) = store::init() {
        error!("Persistent record store not ready: {reason}");
        std::process::exit(1);
    }

    // Load the dynamic settings (settings.json + server records in the database)
    let loaded = match settings::AppSettings::load() {
        Ok(settings) => settings,
        Err(reason) => {
            error!("{reason}");
            std::process::exit(1);
        }
    };
    let settings = Arc::new(RwLock::new(loaded));

    // HTTP/2 + connection pool: parallel requests share one connection without repeated TLS
    // handshakes.
    let http_client = reqwest::Client::builder()
        .tls_backend_rustls()
        .timeout(std::time::Duration::from_secs(30))
        .connect_timeout(std::time::Duration::from_secs(8))
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(8)
        // Keep the Discord connection alive while idle, so no new TLS/HTTP2 handshake delays the
        // send phase.
        .http2_keep_alive_interval(std::time::Duration::from_secs(30))
        .http2_keep_alive_timeout(std::time::Duration::from_secs(10))
        .http2_keep_alive_while_idle(true)
        .http2_adaptive_window(true)
        .tcp_nodelay(true)
        // hyper's default is 16 KiB: response headers of YouTube pages can reach ~17 KiB
        // (2026-12-01) and the request failed with `PROTOCOL_ERROR`.
        .http2_max_header_list_size(64 * 1024)
        .build();
    // A fallback client without a timeout would let every stuck request hang forever.
    let http_client = match http_client {
        Ok(client) => client,
        Err(err) => {
            error!("HTTP client could not be created: {err}");
            std::process::exit(1);
        }
    };

    // Connections are warmed so the first conversion does not wait for DNS + TLS.
    prewarm_connections(&http_client, config.reddit_client_id.clone());

    // Gateway intents of the bot
    // NOTE: "MESSAGE CONTENT INTENT" must be enabled in the Discord Developer Portal!
    let intents = GatewayIntents::GUILDS
        | GatewayIntents::GUILD_MESSAGES
        // The sharer deletes a card with a ❌ reaction.
        | GatewayIntents::GUILD_MESSAGE_REACTIONS
        | GatewayIntents::MESSAGE_CONTENT
        // Server emojis in AI replies: emojis added/removed later must reach the cache.
        | GatewayIntents::GUILD_EMOJIS_AND_STICKERS
        | GatewayIntents::DIRECT_MESSAGES;

    // MCP `convert_preview` uses the same HTTP client as the bot (no second TLS stack).
    let web_client = http_client.clone();
    let feed_client = http_client.clone();
    let handler = Handler {
        config: config.clone(),
        settings: settings.clone(),
        http_client,
    };

    let mut client = match Client::builder(&config.discord_token, intents)
        .event_handler(handler)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            error!("Serenity client could not be created: {:?}", err);
            std::process::exit(1);
        }
    };

    // Letterboxd follow feed: sends over REST; the client's cache gives the servers' languages.
    letterboxd_feed::spawn(
        feed_client,
        config.discord_token.clone(),
        settings.clone(),
        client.cache.clone(),
    );

    presence::spawn(client.shard_manager.clone(), client.cache.clone());

    // Start the internal HTTP server in the background (health endpoints and MCP)
    let web_settings = settings.clone();
    let web_config = config.clone();
    let web_http = client.http.clone();
    let web_cache = client.cache.clone();
    tokio::spawn(async move {
        web::start_web_server(web_settings, &web_config, web_http, web_cache, web_client).await;
    });

    // Graceful shutdown signals (CTRL+C and Unix SIGTERM)
    let shard_manager = client.shard_manager.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        info!("Shutdown signal received. Stopping the shard manager...");
        shard_manager.shutdown_all().await;
    });

    let result = client.start_autosharded().await;
    if tokio::time::timeout(std::time::Duration::from_secs(20), converters::drain())
        .await
        .is_err()
    {
        tracing::warn!("Conversions did not finish within 20 seconds at shutdown");
    }
    if let Err(err) = result {
        error!("Critical error while the bot was running: {:?}", err);
        // Non-zero exit: triggers the systemd/Docker restart policy.
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The warmup interval must be **shorter** than the pool's idle timeout, or connections close
    /// between polls.
    #[test]
    fn keepalive_interval_is_shorter_than_the_idle_pool_timeout() {
        assert!(KEEPALIVE_INTERVAL < POOL_IDLE_TIMEOUT);
        // The token must be renewed between two warmup rounds, before it expires.
        assert!(KEEPALIVE_INTERVAL < converters::builtin::reddit::TOKEN_REFRESH_MARGIN);
        assert!(
            KEEPALIVE_TARGETS
                .iter()
                .any(|(url, _)| url.contains("discord.com/api"))
        );
        assert!(
            KEEPALIVE_TARGETS
                .iter()
                .any(|(url, _)| url.contains("vxtwitter"))
        );
    }

    /// CLI flags: without one the bot runs; version/usage flags exit.
    #[test]
    fn cli_flags_are_parsed() {
        assert_eq!(parse_cli_arg(None), CliAction::Run);
        assert_eq!(parse_cli_arg(Some("--version")), CliAction::Version);
        assert_eq!(parse_cli_arg(Some("-V")), CliAction::Version);
        assert_eq!(parse_cli_arg(Some("--help")), CliAction::Help);
        assert_eq!(parse_cli_arg(Some("-h")), CliAction::Help);
        assert_eq!(parse_cli_arg(Some("--healthcheck")), CliAction::Healthcheck);
        assert_eq!(
            parse_cli_arg(Some("--yanlis")),
            CliAction::Unknown("--yanlis".to_string())
        );
    }

    /// The usage text must document the flags and configuration sources.
    #[test]
    fn usage_text_documents_flags() {
        assert!(USAGE.contains("--version"));
        assert!(USAGE.contains("--help"));
        assert!(USAGE.contains(".env"));
    }
}
