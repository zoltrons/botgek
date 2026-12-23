# Runtime core

## Purpose

Starts the process, reads the environment, carries the version and provides shared helpers and the in-memory
log ring.

## Files

| File | Content |
| --- | --- |
| `src/main.rs` | CLI flags, logging, loading settings and database, HTTP client, Discord client, starting the HTTP server, shutdown signals. |
| `src/config.rs` | `Config`: fixed configuration from environment variables. Helpers `parse_bool` and `env_bool`. |
| `src/version.rs` | Version details embedded at build time and the User-Agent strings. |
| `build.rs`, `build-support/version-parse.rs` | Derive the version from git tags. The logic is shared between `build.rs` and `version.rs` (`include!`). |
| `src/utils/mod.rs` | `truncate_chars`, `secret_matches`, `base64_encode`, `unix_millis`, `unix_secs`, `DISCORD_CONTENT_LIMIT`, `MAX_SECRET_LEN`. |
| `src/utils/mentions.rs` | `build_selective_allowed_mentions`: only people mentioned in the original message are notified. |
| `src/logs.rs` | In-memory ring of 512 captured `tracing` events. |
| `src/alerts.rs` | DM to `OWNER_ID` for an expired Instagram cookie or an AI configuration error. The same notice goes out once per 6 hours and contains no secrets. |

## How it works

### Startup order (`main`)

1. CLI flags are interpreted (`--version`, `--help`, `--healthcheck`) before the configuration, so they work
   without `.env`. An unknown flag exits with code 2.
2. `.env` is loaded and logging set up: terminal layer and `logs::CaptureLayer`. Default filter
   `botgek=info,serenity=warn`.
3. `Config::from_env` runs.
4. The SQLite store opens (`store::init`), then `AppSettings::load` reads `settings.json` and the server records.
   If either fails the process exits. The settings live in an `Arc<RwLock<AppSettings>>`.
5. A single `reqwest::Client` is built: rustls, HTTP/2, 30 s total and 8 s connect timeout, 300 s pool idle
   time. MCP and converters share it.
6. Discord, X, Reddit and other endpoints are warmed in the background (`prewarm_connections`). The warmup
   interval (240 s) must be shorter than the pool idle time.
7. The gateway client starts with autosharding. The HTTP server runs in its own `tokio` task with Discord's
   `Http` and cache.
8. Ctrl+C and SIGTERM are handled; the shard manager shuts down cleanly.

### Configuration (`Config`)

Fields and variables: [CONFIGURATION.md](../CONFIGURATION.md).

- `INSTAGRAM_SESSIONID` and `X_AUTH_TOKEN` are read only from `.env` and never written to the settings. The
  `Debug` output hides secrets.
- `DEV_GUILD_ID` registers commands in a single server (`commands::register`). An invalid value is ignored
  with a warning.
- `REDDIT_CLIENT_ID` is not a secret. Default: `DEFAULT_REDDIT_CLIENT_ID`.
- Booleans accept `yes/no`, `on/off`, `1/0`, `true/false`; an unknown value falls back to the default with a
  warning.

### Version (`version`)

`SEMVER`, `DISPLAY`, `FULL`, `GIT_SHA`, `IS_RELEASE`, `IS_DIRTY`, `USER_AGENT` and `DISCORD_USER_AGENT` are
embedded at build time. Without git (Docker, tarball) `+local` is added to the `Cargo.toml` version and the
build does not fail.

### Log ring (`logs`)

`recent(limit, min_level)` returns the newest events. Capacity 512, messages up to 4096 and fields up to 1024
characters. Never written to disk, and the content is not filtered (URLs, user ids and tokens are not
removed). `CaptureLayer` logs nothing itself, so there is no feedback loop.

## Invariants

- When the Discord client stops, automatic conversions are no longer accepted. Queued and running jobs get 20
  seconds in total.
- `KEEPALIVE_INTERVAL` is always shorter than `POOL_IDLE_TIMEOUT` (tested).
- Secrets (`MCP_TOKEN`, `INSTAGRAM_SESSIONID`, `X_AUTH_TOKEN`, `DISCORD_TOKEN`) are never logged or echoed.
  Comparison is constant-time (`utils::secret_matches`).
- `truncate_chars` cuts at a character boundary, not a byte, and appends `…`. Card components use it on every
  send, so keep its fast path.

## When changing

- New environment variable: `Config` field, `from_env`, `.env.example`,
  [CONFIGURATION.md](../CONFIGURATION.md). Hide a secret in the `Debug` implementation.
- New endpoint to warm: add it to `KEEPALIVE_TARGETS`.

## Tests

`cargo test --locked version`, `cargo test --locked logs`, `cargo test --locked config`.
