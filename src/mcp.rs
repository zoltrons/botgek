//! MCP server on the bot's internal HTTP address (`/mcp`).
//!
//! Gives access, from **within the same process**, to everything needed to develop and diagnose the
//! bot: version and readiness, metrics, recent logs, settings, Discord cache, card database and
//! link previews without sending to Discord. An SSH tunnel/reverse proxy to
//! that port is all it needs.
//!
//! Transport: MCP Streamable HTTP (a single `POST` endpoint, `application/json` responses). Both
//! 2026-07-28 (`server/discover`, sessionless) and the old `initialize` flow are supported.
//!
//! Authentication: `Authorization: Bearer <MCP_TOKEN>`. Without a token the endpoint is closed
//! (503). The token is compared in constant time and never echoed in
//! responses.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::converters::builtin::{self, BuiltinPost};
use crate::converters::parser;
use crate::store;
use crate::web::WebState;

/// Modern (sessionless) MCP revision.
const MODERN_VERSION: &str = "2026-07-28";
/// Accepted old revisions (`initialize` flow).
const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Cache lifetime returned in `server/discover` / `tools/*` responses.
const CACHE_TTL_MS: u64 = 600_000;

const INSTRUCTIONS: &str = "Botgek runtime debug server for the Discord link converter. \
Use bot_status and bot_logs first to orient yourself, bot_metrics for counters, \
settings_get/settings_patch for runtime settings, discord_overview for cached guilds, \
db_stats/db_query for the read-only card store, and convert_preview to fetch and inspect \
a link without posting to Discord. Mutations affect the running bot immediately.";

/// The MCP Bearer token. Kept only in this struct, which has no `Debug`/`Serialize`.
pub struct Auth {
    token: String,
}

impl Auth {
    pub fn new(token: String) -> Result<Arc<Self>, &'static str> {
        if !crate::utils::valid_secret(&token) {
            return Err(
                "MCP_TOKEN must have 32 to 512 characters and no leading/trailing whitespace",
            );
        }
        Ok(Arc::new(Self { token }))
    }

    /// Constant-time comparison, independent of length and content.
    fn verify(&self, candidate: &str) -> bool {
        crate::utils::secret_matches(&self.token, candidate)
    }
}

/// Builds the authentication from the `MCP_TOKEN` environment variable.
///
/// `None` if unset (endpoint closed). A set but invalid token logs a warning and the endpoint stays
/// closed, so a weak secret never opens it by accident.
pub fn auth_from_env() -> Option<Arc<Auth>> {
    let raw = std::env::var("MCP_TOKEN").ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    match Auth::new(raw) {
        Ok(auth) => Some(auth),
        Err(reason) => {
            warn!("MCP endpoint disabled: {reason}");
            None
        }
    }
}

/// The MCP endpoint (POST). Other methods are rejected with [`method_not_allowed`].
pub async fn handle(State(state): State<WebState>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }
    if !origin_allowed(&headers) {
        return json_error_response(
            StatusCode::FORBIDDEN,
            Value::Null,
            -32600,
            "Origin could not be verified (DNS rebinding protection)",
        );
    }

    let payload: Value = match serde_json::from_slice(&body) {
        Ok(payload) => payload,
        Err(error) => {
            return json_error_response(
                StatusCode::BAD_REQUEST,
                Value::Null,
                -32700,
                &format!("JSON parsing failed: {error}"),
            );
        }
    };
    let Some(object) = payload.as_object() else {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            Value::Null,
            -32600,
            "Send a single JSON-RPC object",
        );
    };

    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return json_error_response(StatusCode::BAD_REQUEST, id, -32600, "method field missing");
    };
    let params = object.get("params").cloned().unwrap_or(Value::Null);

    // The version header and the `_meta` field in the body must not contradict each other
    // (2026-07-28 contract).
    let version_header = headers
        .get("mcp-protocol-version")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body_version = params
        .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
        .and_then(Value::as_str)
        .map(str::to_string);
    if let (Some(header_value), Some(body_value)) = (&version_header, &body_version)
        && header_value != body_value
    {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32600,
            "The MCP-Protocol-Version header does not match protocolVersion in the body",
        );
    }
    if let Some(version) = version_header.as_deref()
        && version != MODERN_VERSION
        && !LEGACY_VERSIONS.contains(&version)
    {
        return json_error_response(
            StatusCode::BAD_REQUEST,
            id,
            -32001,
            &format!("Unsupported MCP version: {version}"),
        );
    }
    let modern = version_header.as_deref() == Some(MODERN_VERSION)
        || body_version.as_deref() == Some(MODERN_VERSION);

    // Notifications get no response.
    if method.starts_with("notifications/") || object.get("id").is_none() {
        return StatusCode::ACCEPTED.into_response();
    }

    match method {
        "server/discover" => rpc_result(id, discover_result(), modern),
        "initialize" => rpc_result(id, initialize_result(&params), modern),
        // `logging/setLevel` is a request (it has an `id`): a 202 without a result would keep the
        // client waiting until its timeout. The log level is chosen with the `bot_logs` tool, so
        // this is accepted and ignored.
        "ping" | "logging/setLevel" => rpc_result(id, json!({}), modern),
        "tools/list" => rpc_result(id, tools_list_result(), modern),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            // Per the specification an unknown tool is a protocol error (-32602), not a tool
            // result.
            if !tool_definitions()
                .iter()
                .any(|tool| tool["name"].as_str() == Some(name))
            {
                return json_error_response(
                    StatusCode::OK,
                    id,
                    -32602,
                    &format!("Unknown tool: {name}"),
                );
            }
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let result = call_tool(&state, name, &arguments).await;
            rpc_result(id, tool_result(result), modern)
        }
        other => json_error_response(
            if modern {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            },
            id,
            -32601,
            &format!("Unknown MCP method: {other}"),
        ),
    }
}

/// Methods other than POST on `/mcp` (this server has no GET SSE stream).
pub async fn method_not_allowed(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if let Some(response) = authorize(&state, &headers) {
        return response;
    }
    let mut response = (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({
            "jsonrpc": "2.0",
            "id": null,
            "error": {"code": -32600, "message": "Only POST is supported"}
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::ALLOW, HeaderValue::from_static("POST"));
    response
}

/// An Origin, if present, must equal the request's own Host; without one (local client) the request
/// is accepted.
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(host))
}

fn authorize(state: &WebState, headers: &HeaderMap) -> Option<Response> {
    let Some(auth) = state.mcp.as_ref() else {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32002, "message": "MCP endpoint closed: MCP_TOKEN is not configured"}
            })),
        )
            .into_response());
    };
    let candidate = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim);
    if candidate.is_some_and(|token| auth.verify(token)) {
        return None;
    }
    Some(
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer realm=\"botgek-mcp\"")],
            Json(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": {"code": -32001, "message": "Unauthorized: a valid Bearer token is required"}
            })),
        )
            .into_response(),
    )
}

fn rpc_result(id: Value, mut result: Value, modern: bool) -> Response {
    if modern && let Some(object) = result.as_object_mut() {
        object
            .entry("resultType")
            .or_insert_with(|| Value::String("complete".to_string()));
    }
    let mut body = json!({"jsonrpc": "2.0"});
    body["id"] = id;
    body["result"] = result;
    Json(body).into_response()
}

fn json_error_response(status: StatusCode, id: Value, code: i64, message: &str) -> Response {
    let mut body = json!({"jsonrpc": "2.0", "error": {"code": code, "message": message}});
    body["id"] = id;
    (status, Json(body)).into_response()
}

fn discover_result() -> Value {
    json!({
        "supportedVersions": [MODERN_VERSION],
        "capabilities": {"tools": {"listChanged": false}},
        "_meta": {
            "io.modelcontextprotocol/serverInfo": {
                "name": "botgek",
                "version": crate::version::SEMVER,
                "title": "Botgek runtime debug server"
            }
        },
        "instructions": INSTRUCTIONS,
        "ttlMs": CACHE_TTL_MS,
        "cacheScope": "private"
    })
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("2025-06-18");
    let version = if LEGACY_VERSIONS.contains(&requested) {
        requested
    } else {
        "2025-06-18"
    };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": "botgek",
            "version": crate::version::SEMVER,
            "title": "Botgek runtime debug server"
        },
        "instructions": INSTRUCTIONS
    })
}

fn tools_list_result() -> Value {
    json!({"tools": tool_definitions()})
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "bot_status",
            "title": "Bot status",
            "description": "Version, uptime, Discord readiness, database/settings state and a configuration summary without secrets.",
            "inputSchema": {"type": "object", "additionalProperties": false}
        }),
        json!({
            "name": "bot_metrics",
            "title": "Bot metrics",
            "description": "In-process telemetry: conversion queue, success/error per platform and latency buckets.",
            "inputSchema": {"type": "object", "additionalProperties": false}
        }),
        json!({
            "name": "bot_diagnostics",
            "title": "Detailed diagnostics",
            "description": "Detailed telemetry: Discord REST route/status/429/retry, conversion phases, upstream HTTP hosts, caches, SQLite operations, gateway and process/resource metrics.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "section": {
                        "type": "string",
                        "enum": DIAGNOSTIC_SECTIONS,
                        "default": "all"
                    }
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "bot_logs",
            "title": "Recent logs",
            "description": "Returns the latest tracing logs in memory (newest first, limited to the process lifetime).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "minimum": 1, "maximum": 512, "default": 120},
                    "min_level": {"type": "string", "enum": ["trace", "debug", "info", "warn", "error"], "default": "info"}
                },
                "additionalProperties": false
            }
        }),
        json!({
            "name": "settings_get",
            "title": "Get settings",
            "description": "Returns the active settings (bot-wide defaults and the records of all servers) and their content revision.",
            "inputSchema": {"type": "object", "additionalProperties": false}
        }),
        json!({
            "name": "settings_patch",
            "title": "Patch settings",
            "description": "Applies a JSON merge patch to the settings, saves them with the same normalization and updates memory. The change affects the bot immediately.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "patch": {"type": "object", "description": "JSON object to merge; null removes a field."},
                    "expected_revision": {"type": "string", "description": "If given, the write is rejected unless the current revision matches."}
                },
                "required": ["patch"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "discord_overview",
            "title": "Discord overview",
            "description": "Returns the servers, channels and roles in the Serenity cache (no request to Discord).",
            "inputSchema": {"type": "object", "additionalProperties": false}
        }),
        json!({
            "name": "db_stats",
            "title": "Database stats",
            "description": "State of the card record database: path, number of records and file size.",
            "inputSchema": {"type": "object", "additionalProperties": false}
        }),
        json!({
            "name": "db_query",
            "title": "Read-only SQL",
            "description": "Runs a single read-only SELECT/WITH on the card record database.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "sql": {"type": "string", "description": "A single read-only SQLite query."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 50}
                },
                "required": ["sql"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "discord_test_card",
            "title": "Send test card",
            "description": "Sends a real Components V2 card to a channel of the given test server and, by default, deletes it right away. For testing Discord REST, media and phase telemetry.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Supported link to convert."},
                    "channel_id": {"type": "string", "description": "Id of the channel that receives the test card."},
                    "guild_id": {"type": "string", "description": "Id of the server the channel must belong to (prevents sending to the wrong server)."},
                    "delete": {"type": "boolean", "default": true, "description": "Delete the test message after sending."},
                    "spoiler": {"type": "boolean", "default": false, "description": "Send the card as a spoiler."},
                    "locale": {"type": "string", "description": "Discord locale of the simulated sender (tr, en-US)."}
                },
                "required": ["url", "channel_id", "guild_id"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "convert_preview",
            "title": "Preview conversion",
            "description": "Resolves a link, fetches its data and returns the render plan; sends nothing to Discord.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "Supported link to convert."},
                    "spoiler": {"type": "boolean", "default": false, "description": "Act as if the user had marked it ||spoiler||."},
                    "locale": {"type": "string", "description": "Discord locale of the simulated sender (tr, en-US)."},
                    "channel_nsfw": {"type": "boolean", "description": "Is the channel NSFW (for the visibility of sensitive content)?"}
                },
                "required": ["url"],
                "additionalProperties": false
            }
        }),
    ]
}

async fn call_tool(state: &WebState, name: &str, args: &Value) -> Result<Value, String> {
    info!(tool = name, "MCP tool call");
    match name {
        "bot_status" => Ok(tool_bot_status(state).await),
        "bot_metrics" => Ok(crate::telemetry::snapshot()),
        "bot_diagnostics" => {
            let section = args.get("section").and_then(Value::as_str).unwrap_or("all");
            diagnostics_snapshot(section)
        }
        "bot_logs" => {
            let limit = integer_arg(args, "limit").unwrap_or(120) as usize;
            let min_level = args
                .get("min_level")
                .and_then(Value::as_str)
                .unwrap_or("info");
            Ok(json!({
                "min_level": min_level,
                "capacity": crate::logs::CAPACITY,
                "stored": crate::logs::len(),
                "entries": crate::logs::recent(limit, min_level)
            }))
        }
        "settings_get" => {
            let settings = state.settings.read().await;
            Ok(json!({
                "revision": crate::settings::revision(&settings),
                "path": state.settings_path.display().to_string(),
                "settings": *settings
            }))
        }
        "settings_patch" => tool_settings_patch(state, args).await,
        "discord_overview" => Ok(discord_overview(state)),
        "db_stats" => Ok(db_stats().await),
        "db_query" => {
            let sql = string_arg(args, "sql")?;
            let limit = integer_arg(args, "limit").unwrap_or(50).clamp(1, 200) as usize;
            let result = store::query_readonly_blocking(sql, limit).await?;
            Ok(serde_json::to_value(result).map_err(|error| error.to_string())?)
        }
        "convert_preview" => convert_preview(state, args).await,
        "discord_test_card" => discord_test_card(state, args).await,
        other => Err(format!("Unknown tool: {other}")),
    }
}

async fn tool_bot_status(state: &WebState) -> Value {
    // Before taking the settings lock, so the SQLite round trip does not hold it.
    let database = db_summary().await;
    let settings = state.settings.read().await;
    json!({
        "version": {
            "semver": crate::version::SEMVER,
            "full": crate::version::FULL,
            "display": crate::version::DISPLAY,
            "git_sha": crate::version::GIT_SHA,
            "git_tag": crate::version::tag(),
            "commits_since_tag": crate::version::commits_since_tag(),
            "build_date": crate::version::BUILD_DATE,
            "target": crate::version::TARGET,
            "is_release": crate::version::IS_RELEASE,
            "is_dirty": crate::version::IS_DIRTY
        },
        "uptime_seconds": state.started.elapsed().as_secs(),
        "web": {"port": state.config.web_port},
        "discord": {
            "ready": crate::telemetry::DISCORD_READY.load(std::sync::atomic::Ordering::Relaxed)
        },
        "database": database,
        "process": crate::telemetry::process_snapshot(),
        "gateway": crate::telemetry::gateway_snapshot(),
        "settings": {
            "path": state.settings_path.display().to_string(),
            "revision": crate::settings::revision(&settings)
        },
        "config": {
            "delete_original": state.config.delete_original,
            "ai_configured": state.config.groq_api_key.is_some() || state.config.gemini_api_key.is_some(),
            "instagram_sessionid_set": state.config.instagram_sessionid.is_some(),
            "x_auth_token_set": state.config.x_auth_token.is_some(),
            "reddit_client_id": state.config.reddit_client_id
        },
        "mcp": {
            "enabled": state.mcp.is_some(),
            "transport": "streamable-http",
            "endpoint": "/mcp"
        }
    })
}

async fn tool_settings_patch(state: &WebState, args: &Value) -> Result<Value, String> {
    let patch = args
        .get("patch")
        .ok_or_else(|| "patch field required".to_string())?;
    if !patch.is_object() {
        return Err("patch must be a JSON object".to_string());
    }
    let expected_revision = args
        .get("expected_revision")
        .and_then(Value::as_str)
        .map(str::to_string);

    let patch = patch.clone();
    let next = crate::settings::commit(
        state.settings.clone(),
        state.settings_path.to_path_buf(),
        expected_revision,
        move |current| {
            let mut merged = serde_json::to_value(current).map_err(|error| error.to_string())?;
            merge_json(&mut merged, &patch);
            serde_json::from_value(merged)
                .map_err(|error| format!("invalid settings body: {error}"))
        },
    )
    .await
    .map_err(|failure| match failure {
        crate::settings::SaveFailure::Conflict => {
            "revision conflict: the settings changed in the meantime".to_string()
        }
        crate::settings::SaveFailure::Invalid(reason) => reason,
        crate::settings::SaveFailure::Write(reason) => {
            format!("settings could not be written: {reason}")
        }
    })?;
    Ok(json!({
        "revision": crate::settings::revision(&next),
        "path": state.settings_path.display().to_string(),
        "settings": next
    }))
}

fn discord_overview(state: &WebState) -> Value {
    let mut guilds = Vec::new();
    for guild_id in state.cache.guilds() {
        let Some(guild) = state.cache.guild(guild_id) else {
            guilds.push(json!({"id": guild_id.to_string(), "cached": false}));
            continue;
        };
        let mut channels: Vec<Value> = guild
            .channels
            .values()
            .map(|channel| {
                json!({
                    "id": channel.id.to_string(),
                    "name": channel.name,
                    "kind": format!("{:?}", channel.kind),
                    "parent_id": channel.parent_id.map(|id| id.to_string()),
                    "nsfw": channel.nsfw
                })
            })
            .collect();
        channels.extend(guild.threads.iter().map(|thread| {
            json!({
                "id": thread.id.to_string(),
                "name": thread.name,
                "kind": format!("{:?}", thread.kind),
                "parent_id": thread.parent_id.map(|id| id.to_string()),
                "nsfw": thread.nsfw
            })
        }));
        channels.sort_by(|left, right| {
            left["name"]
                .as_str()
                .cmp(&right["name"].as_str())
                .then(left["id"].as_str().cmp(&right["id"].as_str()))
        });
        let mut roles: Vec<Value> = guild
            .roles
            .values()
            .map(|role| {
                json!({
                    "id": role.id.to_string(),
                    "name": role.name,
                    "position": role.position,
                    "color": format!("#{:06x}", role.colour.0),
                    "managed": role.managed
                })
            })
            .collect();
        roles.sort_by_key(|role| std::cmp::Reverse(role["position"].as_u64().unwrap_or(0)));
        guilds.push(json!({
            "id": guild.id.to_string(),
            "name": guild.name,
            "owner_id": guild.owner_id.to_string(),
            "member_count": guild.member_count,
            "premium_tier": u8::from(guild.premium_tier),
            "file_limit_bytes": builtin::media::guild_file_limit(guild.premium_tier),
            "cached_members": guild.members.len(),
            "channels": channels,
            "roles": roles
        }));
    }
    guilds.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
    json!({"guilds": guilds, "guild_count": guilds.len()})
}

/// Database summary. SQLite calls run in `store::blocking`, not on the async worker (same path as
/// `/api/ready`):
/// a running `db_query` does not block the worker.
async fn db_summary() -> Value {
    store::blocking(|| {
        json!({
            "healthy": store::healthy(),
            "path": store::path(),
            "records": store::record_count(),
            "bytes": store::file_bytes(),
            "files": store::file_sizes(),
            "max_records": store::MAX_RECORDS
        })
    })
    .await
}

async fn db_stats() -> Value {
    let mut stats = db_summary().await;
    stats["note"] = json!("SQLite WAL; the records map message → sharing user.");
    stats
}

/// Section filter of `bot_diagnostics`: one of the top-level keys of the snapshot.
fn diagnostics_snapshot(section: &str) -> Result<Value, String> {
    let mut full = crate::telemetry::snapshot();
    if section == "all" {
        return Ok(full);
    }
    if !DIAGNOSTIC_SECTIONS.contains(&section) {
        return Err(format!(
            "unknown section: {section}; {}",
            DIAGNOSTIC_SECTIONS.join("/")
        ));
    }
    // A family without observations is missing from the snapshot.
    let value = full.get_mut(section).map_or_else(|| json!({}), Value::take);
    Ok(json!({ section: value }))
}

const DIAGNOSTIC_SECTIONS: [&str; 11] = [
    "all",
    "conversion",
    "phase",
    "rest",
    "http",
    "cache",
    "db",
    "gateway",
    "conversion_queue",
    "process",
    "traces",
];

/// Settings of a preview. `locale` stands in for the sender's Discord language.
async fn preview_engine(
    state: &WebState,
    guild: Option<serenity::all::GuildId>,
    args: &Value,
) -> crate::settings::EngineSettings {
    let settings = state.settings.read().await;
    let mut resolved = settings.get_guild_settings(guild);
    let server = settings
        .guild_language(guild)
        .map(crate::locale::Lang::code);
    let sender = args.get("locale").and_then(Value::as_str);
    crate::locale::localize(&mut resolved, sender, server);
    resolved.engine
}

async fn convert_preview(state: &WebState, args: &Value) -> Result<Value, String> {
    let url = string_arg(args, "url")?;
    let spoiler = args
        .get("spoiler")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let channel_nsfw = args.get("channel_nsfw").and_then(Value::as_bool);
    let _preview = crate::telemetry::PhaseTimer::new(crate::telemetry::Phase::Preview);

    let engine = preview_engine(state, None, args).await;
    let parsed = parser::parse_message(&url)
        .ok_or_else(|| "no supported link found (X, TikTok, Instagram, Reddit, Bluesky, Spotify, Twitch, Kick, Pixiv, ArtStation, Tumblr, Facebook, YouTube, Letterboxd, Miniflux)".to_string())?;

    let started = Instant::now();
    let fetched = tokio::time::timeout(
        Duration::from_secs(20),
        builtin::fetch(&state.client, &parsed, &engine, &state.config),
    )
    .await
    .map_err(|_| "fetching did not finish within 20 seconds".to_string())?
    .map_err(|error| format!("data could not be fetched: {error}"))?;
    let fetch_ms = started.elapsed().as_millis();

    let options = builtin::render::RenderOptions::from_engine(
        &engine,
        builtin::platform_key(parsed.platform),
    );
    let visible =
        builtin::render::apply_visibility(&fetched, spoiler, engine.sensitive_mode, channel_nsfw);
    let plan = builtin::render::plan_media(&visible, &options);

    Ok(json!({
        "parsed": {
            "platform": builtin::platform_key(parsed.platform),
            "original_url": parsed.original_url,
            "is_spoiler": parsed.is_spoiler,
            "user_comment": parsed.user_comment
        },
        "fetch_ms": fetch_ms,
        "render": {
            "video_requires_download": options.video_requires_download,
            "max_images": options.max_images,
            "max_video_mb": options.max_video_mb,
            "plan": {
                "remote_images": plan.remote_images.len(),
                "gifs": plan.gifs.len(),
                "video": plan.video.is_some()
            }
        },
        "effective_hidden": visible.sensitive,
        "post": post_json(&visible, 0),
        "note": "Nothing was sent to Discord; only fetching and the render plan."
    }))
}

/// Sends a real Components V2 card to a test channel (and optionally deletes it right away).
///
/// Unlike the production flow there is no source message, no impersonation/webhook and no database
/// record. It verifies Discord REST send/delete, media resolution and phase telemetry in a real
/// channel.
async fn discord_test_card(state: &WebState, args: &Value) -> Result<Value, String> {
    use serenity::all::{ChannelId, ChannelType, GuildId};

    let url = string_arg(args, "url")?;
    let channel_id: u64 = string_arg(args, "channel_id")?
        .parse()
        .map_err(|_| "channel_id must be a numeric Discord id".to_string())?;
    let guild_id: u64 = string_arg(args, "guild_id")?
        .parse()
        .map_err(|_| "guild_id must be a numeric Discord id".to_string())?;
    let delete = args.get("delete").and_then(Value::as_bool).unwrap_or(true);
    let spoiler = args
        .get("spoiler")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let channel = ChannelId::new(channel_id);
    let guild = GuildId::new(guild_id);
    let mut found: Option<(String, String)> = None;
    if let Some(guild_data) = state.cache.guild(guild) {
        if let Some(channel_data) = guild_data.channels.get(&channel) {
            if !matches!(
                channel_data.kind,
                ChannelType::Text
                    | ChannelType::News
                    | ChannelType::PublicThread
                    | ChannelType::PrivateThread
                    | ChannelType::NewsThread
            ) {
                return Err(format!(
                    "the channel type is not suitable for a test card: {:?}",
                    channel_data.kind
                ));
            }
            found = Some((guild_data.name.clone(), channel_data.name.clone()));
        } else if let Some(thread) = guild_data
            .threads
            .iter()
            .find(|thread| thread.id == channel)
        {
            found = Some((guild_data.name.clone(), thread.name.clone()));
        }
    }
    let Some((guild_name, channel_name)) = found else {
        return Err(
            "the channel was not found in the given server in the Serenity cache; check guild_id/channel_id and the bot's access"
                .to_string(),
        );
    };

    let _total = crate::telemetry::PhaseTimer::new(crate::telemetry::Phase::Total);
    let engine = preview_engine(state, Some(guild), args).await;
    let parsed =
        parser::parse_message(&url).ok_or_else(|| "no supported link found".to_string())?;

    let fetch_started = Instant::now();
    let fetched = tokio::time::timeout(
        Duration::from_secs(20),
        builtin::fetch(&state.client, &parsed, &engine, &state.config),
    )
    .await
    .map_err(|_| "fetching did not finish within 20 seconds".to_string())?
    .map_err(|error| format!("data could not be fetched: {error}"))?;
    crate::telemetry::record_phase(crate::telemetry::Phase::Fetch, fetch_started.elapsed());
    let fetch_ms = fetch_started.elapsed().as_millis();

    let mut options = builtin::render::RenderOptions::from_engine(
        &engine,
        builtin::platform_key(parsed.platform),
    );
    // Upload limit by the server's boost level, as in a real conversion.
    options.file_limit = state
        .cache
        .guild(guild)
        .map_or(builtin::media::DISCORD_FILE_LIMIT, |guild| {
            builtin::media::guild_file_limit(guild.premium_tier)
        });
    let visible = builtin::render::apply_visibility(&fetched, spoiler, engine.sensitive_mode, None);
    let plan = builtin::render::plan_media(&visible, &options);
    let media_started = Instant::now();
    let resolved = builtin::render::resolve_media(&state.client, &visible, &plan, &options).await;
    crate::telemetry::record_phase(crate::telemetry::Phase::Media, media_started.elapsed());

    let payload = builtin::v2::build_payload(&builtin::v2::V2Card {
        post: &visible,
        options: &options,
        resolved: &resolved,
        emojis: &engine.emojis,
        spoiler,
        sender: None,
        user_comment: parsed.user_comment.as_deref(),
        impersonation: None,
        allowed_mentions: None,
    });
    let component_count = payload
        .get("components")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);

    let send_started = Instant::now();
    let message_id = builtin::raw::send_channel_message(
        &state.client,
        &state.config.discord_token,
        channel,
        &payload,
        &resolved.attachments,
    )
    .await
    .map_err(|error| format!("the test card could not be sent: {error}"))?;
    let send_ms = send_started.elapsed().as_millis();
    crate::telemetry::record_phase(crate::telemetry::Phase::Send, send_started.elapsed());

    let mut deleted = false;
    if delete {
        let delete_started = Instant::now();
        match channel.delete_message(&state.http, message_id).await {
            Ok(()) => deleted = true,
            Err(error) => warn!(
                channel_id,
                message_id = message_id.get(),
                "Test card could not be deleted: {error}"
            ),
        }
        crate::telemetry::record_phase(crate::telemetry::Phase::Delete, delete_started.elapsed());
    }

    Ok(json!({
        "guild_id": guild_id,
        "guild_name": guild_name,
        "channel_id": channel_id,
        "channel_name": channel_name,
        "message_id": message_id.get(),
        "platform": builtin::platform_key(parsed.platform),
        "fetch_ms": fetch_ms,
        "send_ms": send_ms,
        "components": component_count,
        "attachments": resolved.attachments.len(),
        "deleted": deleted
    }))
}

/// JSON view of a `BuiltinPost` (the source model has no serde derive).
fn post_json(post: &BuiltinPost, depth: usize) -> Value {
    let media: Vec<Value> = post
        .media
        .iter()
        .map(|media| {
            json!({
                "kind": match media.kind {
                    builtin::MediaKind::Image => "image",
                    builtin::MediaKind::Video => "video",
                    builtin::MediaKind::Gif => "gif",
                },
                "url": media.url,
                "poster": media.poster,
                "width": media.width,
                "height": media.height,
                "duration": media.duration
            })
        })
        .collect();
    json!({
        "platform": builtin::platform_key(post.platform),
        "url": post.url,
        "author": {
            "name": post.author.name,
            "handle": post.author.handle,
            "verified": post.author.verified,
            "avatar": post.author.avatar,
            "profile_url": post.author.profile_url
        },
        "title": post.title,
        "text": post.text,
        "created_at": post.created_at,
        "stats": {
            "replies": post.stats.replies,
            "reposts": post.stats.reposts,
            "likes": post.stats.likes,
            "quotes": post.stats.quotes,
            "views": post.stats.views
        },
        "media": media,
        "quote": post.quote.as_deref().filter(|_| depth < 2).map(|quote| post_json(quote, depth + 1)),
        "community_note": post.community_note,
        "source_spoiler": post.source_spoiler,
        "sensitive": post.sensitive,
        "extra_label": post.extra_label,
        "language": post.language,
        "translation": post.translation.as_ref().map(|translation| json!({"source": translation.source})),
        "custom_card": post.custom_card.as_ref().map(|card| json!({
            "component_count": card.components.len(),
            "accent_color": card.accent_color
        })),
        "link_preview": post.link_preview.as_ref().map(|preview| json!({
            "url": preview.url,
            "title": preview.title,
            "description": preview.description,
            "image": preview.image,
            "site_name": preview.site_name
        }))
    })
}

fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(payload) => {
            let text =
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string());
            json!({
                "content": [{"type": "text", "text": text}],
                "isError": false
            })
        }
        Err(message) => json!({
            "content": [{"type": "text", "text": message}],
            "isError": true
        }),
    }
}

fn string_arg(args: &Value, name: &str) -> Result<String, String> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("field {name} required"))
}

fn integer_arg(args: &Value, name: &str) -> Option<u64> {
    args.get(name).and_then(Value::as_u64)
}

/// JSON merge patch similar to RFC 7386: objects merge recursively, `null` deletes a key.
fn merge_json(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                if value.is_null() {
                    base_map.remove(key);
                } else {
                    merge_json(base_map.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_policy_requires_a_strong_trimmed_secret() {
        assert!(Auth::new("a".repeat(31)).is_err());
        assert!(Auth::new(format!(" {} ", "a".repeat(32))).is_err());
        assert!(Auth::new("a".repeat(32)).is_ok());
        assert!(Auth::new("a".repeat(crate::utils::MAX_SECRET_LEN + 1)).is_err());
    }

    #[test]
    fn token_comparison_is_exact() {
        let token = "a".repeat(32);
        let auth = Auth::new(token.clone()).expect("valid token");
        assert!(auth.verify(&token));
        assert!(!auth.verify(&"a".repeat(31)));
        assert!(!auth.verify(&format!("{}b", "a".repeat(31))));
        assert!(!auth.verify(""));
    }

    #[test]
    fn merge_patch_recurses_and_deletes_with_null() {
        let mut base = json!({"a": 1, "nested": {"x": 1, "y": 2}});
        merge_json(&mut base, &json!({"a": 3, "nested": {"y": null, "z": 4}}));
        assert_eq!(base, json!({"a": 3, "nested": {"x": 1, "z": 4}}));
    }

    #[test]
    fn protocol_version_shapes_are_supported() {
        let discover = discover_result();
        assert_eq!(discover["supportedVersions"][0], MODERN_VERSION);
        assert_eq!(
            discover["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
            "botgek"
        );
        let legacy = initialize_result(&json!({"protocolVersion": "2024-11-05"}));
        assert_eq!(legacy["protocolVersion"], "2024-11-05");
        let unknown = initialize_result(&json!({"protocolVersion": "future"}));
        assert_eq!(unknown["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn tool_definitions_are_unique_with_object_schemas() {
        let tools = tool_definitions();
        let mut names = std::collections::BTreeSet::new();
        for tool in &tools {
            let name = tool["name"].as_str().expect("tool name");
            assert!(names.insert(name.to_string()), "duplicate tool: {name}");
            assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
            assert!(
                !tool["description"].as_str().unwrap_or("").is_empty(),
                "{name} has an empty description"
            );
        }
        assert!(names.contains("convert_preview"));
        assert!(names.contains("db_query"));
        assert!(names.contains("bot_diagnostics"));
        assert!(names.contains("discord_test_card"));
        assert!(diagnostics_snapshot("rest").unwrap()["rest"].is_object());
        assert!(diagnostics_snapshot("process").unwrap()["process"].is_object());
        assert!(diagnostics_snapshot("bilinmeyen").is_err());
    }

    /// Live Discord test: sends a real Components V2 card to the authorized test channel, checks
    /// that the REST telemetry increased and deletes the message.
    ///
    /// Required environment: `DISCORD_TOKEN`, `BOTGEK_TEST_CHANNEL_ID`, `BOTGEK_TEST_GUILD_ID`.
    /// Optional:
    /// `BOTGEK_TEST_URL`.
    #[tokio::test]
    #[ignore = "live Discord test: posts and deletes a real card"]
    async fn live_discord_test_card_records_rest_metrics() {
        use serenity::all::{ChannelId, GuildId};

        dotenvy::dotenv().ok();
        let token = std::env::var("DISCORD_TOKEN").expect("DISCORD_TOKEN");
        let channel_id: u64 = std::env::var("BOTGEK_TEST_CHANNEL_ID")
            .expect("BOTGEK_TEST_CHANNEL_ID")
            .parse()
            .expect("channel id");
        let guild_id: u64 = std::env::var("BOTGEK_TEST_GUILD_ID")
            .expect("BOTGEK_TEST_GUILD_ID")
            .parse()
            .expect("guild id");
        let url = std::env::var("BOTGEK_TEST_URL").unwrap_or_else(|_| {
            "https://x.com/chickemwingss/status/2113175139865219414".to_string()
        });

        let config = crate::config::Config::from_env().expect("config");
        let settings = crate::settings::AppSettings::default();
        let engine = settings
            .get_guild_settings(Some(GuildId::new(guild_id)))
            .engine;
        let parsed = parser::parse_message(&url).expect("parsed url");
        let client = reqwest::Client::new();
        let http = serenity::all::Http::new(&token);
        let fetched = builtin::fetch(&client, &parsed, &engine, &config)
            .await
            .expect("fetch");
        let options = builtin::render::RenderOptions::from_engine(
            &engine,
            builtin::platform_key(parsed.platform),
        );
        let visible =
            builtin::render::apply_visibility(&fetched, false, engine.sensitive_mode, None);
        let plan = builtin::render::plan_media(&visible, &options);
        let resolved = builtin::render::resolve_media(&client, &visible, &plan, &options).await;
        let payload = builtin::v2::build_payload(&builtin::v2::V2Card {
            post: &visible,
            options: &options,
            resolved: &resolved,
            emojis: &engine.emojis,
            spoiler: false,
            sender: None,
            user_comment: parsed.user_comment.as_deref(),
            impersonation: None,
            allowed_mentions: None,
        });

        let message_id = builtin::raw::send_channel_message(
            &client,
            &token,
            ChannelId::new(channel_id),
            &payload,
            &resolved.attachments,
        )
        .await
        .expect("test card send");
        let deleted = ChannelId::new(channel_id)
            .delete_message(&http, message_id)
            .await;
        assert!(deleted.is_ok(), "test card should be deleted: {deleted:?}");

        let snapshot = crate::telemetry::snapshot();
        let route = &snapshot["rest"]["channel_message.attempt"];
        let attempts = route["count"].as_u64().unwrap_or(0);
        assert!(
            attempts > route["errors"].as_u64().unwrap_or(0),
            "channel_message success recorded: {route}"
        );
        println!(
            "test card sent: guild={guild_id} channel={channel_id} message={} send_metrics={route}",
            message_id.get()
        );
    }
}
