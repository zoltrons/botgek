# Operations

Deployment, updates, backups, monitoring and performance measurements. For configuration keys see
[CONFIGURATION.md](CONFIGURATION.md).

## Deploying with Docker

`docker-compose.yml` pulls the ready-made image (linux/arm64) from GHCR and applies these safeguards:

- The container runs as the non-root user `1000:1000`.
- The root file system is read-only; only the `/app/data` volume is writable. `/tmp` is a 16 MB tmpfs.
- All Linux capabilities are dropped (`cap_drop: ALL`) and `no-new-privileges` is on.
- The HTTP port is published only on the **host's 127.0.0.1**; inside the container `WEB_BIND=0.0.0.0` is used.
- The memory limit is 256 MB; logs use the `local` driver and rotate at 10 MB × 3 files.
- `restart: unless-stopped` is set.

To reach the MCP endpoint of a remote machine use an SSH tunnel:

```sh
ssh -L 3000:127.0.0.1:3000 user@server
```

For HTTPS put a reverse proxy (Caddy, Nginx, Traefik) in front.

### Updating

```sh
git pull
docker compose pull
docker compose up -d
```

To build from source run `docker compose up -d --build`; this takes long on a Raspberry Pi.

### Upgrading to the version with `/settings`

This version removes the web panel and moves the server settings into the database (schema 4). Back up
`settings.json` and the SQLite file first.

- On first start the server records move from `settings.json` to the database. The old file stays next to it as
  `settings.json.schema3.bak` (only written if there were server records).
- `ADMIN_TOKEN`, `WEB_SECURE_COOKIE` and `WEB_TRUSTED_PROXIES` are no longer used. Remove them from `.env`.
- Commands have new English base names (`/convert`, `/duel`, …). Turkish clients still see Turkish names.
- After the first start, use MCP `settings_patch`:
  - Set `ai_guilds`. The AI chat is off in every server that is not listed.
  - Set `guilds.<id>.language` to `"tr"` for existing Turkish servers. Without it, a server whose Discord
    language is English gets English cards for users whose language is not known yet.

  ```json
  { "patch": { "ai_guilds": ["<server-id>"], "guilds": { "<server-id>": { "language": "tr" } } } }
  ```

- An existing `settings.json` keeps its explicit `engine.translation_target` (usually `"tr"`). That stays the
  default for new servers until you set it to `"auto"`.

Rollback: stop the bot, copy `settings.json.schema3.bak` over `settings.json`, set `ADMIN_TOKEN` again and start
the previous image. The old version does not read the server settings in the database, so changes made after the
upgrade are not visible to it. If you upgrade again, records already in the database win over the file.

```sh
docker compose stop botgek
docker run --rm -v botgek_botgek-data:/data alpine cp /data/settings.json.schema3.bak /data/settings.json
```

### Moving an existing installation

- The `settings.json` in the root directory is mounted read-only as `/app/settings.legacy.json`.
- On first start it is imported if `/app/data/settings.json` does not exist.
- Later saves go to the `botgek-data` volume; the old file on the host is no longer updated.
- Back up the settings and SQLite files before updating.
- `docker compose down -v` deletes the persistent volume; do not use it for normal updates.

The volume name defaults to `botgek_botgek-data` and stays the same if the project directory changes. For
another existing volume set `BOTGEK_DATA_VOLUME=<volume-name>` in `.env`. Give the bot user (Docker: UID/GID
1000) write access to the directory; do not use `chmod 666`.

### Backup and restore

```sh
# Settings file (host install; use your BOTGEK_SETTINGS_PATH if you changed it)
cp -p settings.json "settings.json.bak-$(date +%Y%m%d-%H%M%S)"

# Docker
docker compose exec botgek cat /app/data/settings.json > settings.json.bak

# SQLite (stop the container briefly for a consistent copy)
docker compose stop botgek
docker run --rm -v botgek_botgek-data:/data -v "$PWD":/backup alpine \
  tar czf /backup/botgek-data.tar.gz -C /data .
docker compose start botgek
```

To restore, put the settings file at the path given by `BOTGEK_SETTINGS_PATH`. Server settings are in the SQLite
file, not in `settings.json`.

## Health endpoints and monitoring

| Endpoint | Authentication | Meaning |
| --- | --- | --- |
| `GET /api/health` | None | Liveness: only says that the HTTP server is up. Returns `OK`. |
| `GET /api/ready` | None | Checks the Discord connection and persistent SQLite access; `503` if broken. The body has only two booleans. |
| `POST /mcp` | `MCP_TOKEN` (Bearer) | Development/diagnostics MCP endpoint; `503` without a token. See [MCP.md](MCP.md). |

`/api/health` alone does not prove that the bot is connected to Discord; orchestration should use `/api/ready`.
The image's `HEALTHCHECK` does so with `botgek --healthcheck`, which polls `WEB_PORT/api/ready` at the `WEB_BIND` address (`127.0.0.1` for `0.0.0.0`).
If `WEB_BIND` is invalid the HTTP server does not start and the container counts as healthy. The state is shown by
`docker ps`; `restart: unless-stopped` does not restart an unhealthy container by itself.

Metrics and logs are read through MCP (`bot_diagnostics`, `bot_logs`).

### Logging

`RUST_LOG=botgek=debug,serenity=warn` shows data/media/send durations. Logs may contain post URLs; keep them
private. Discord 429s and REST calls over 2 seconds are logged separately at `warn`.

These lines show in which phase (source / media / webhook / Discord POST) a slow card was delayed:

- the conversion line ends with `total … ms — missed the 1 s target`,
- `Data phase took … ms (data …, media …)` when the data phase used up the send budget,
- `Impersonation webhook not ready within … ms` when the webhook was late.

## Measuring performance

Reproducible offline CPU baseline:

```sh
cargo test --release --locked offline_card_baseline -- --ignored --nocapture
```

It measures parse+render p50/p95 over 10,000 samples and does **not measure network, total Discord latency or
RSS**.

On the real Raspberry Pi measure these scenarios with the same version and compiler: warm and cold cache, a
large Reddit video, concurrent load on the same and on different URLs, a slow upstream, and a 429 response.
Compare RSS/CPU, upstream request count, active work after a timeout and p95 before and after a change. No
percentage of speedup or memory savings is claimed without a measurement on the hardware.

To repeat the decisions and live latency of merging the X sources:

```sh
cargo test --locked converters::builtin::twitter
cargo test --locked live_fetch_main_and_alternative_sources -- --ignored --nocapture
```

The first uses fake delayed responses without a network. The live test is read-only and sends nothing to
Discord; its timings depend on upstream cache, location and network.

## CI/CD

| Workflow | When | What it does |
| --- | --- | --- |
| `build-release.yml` | push to `main`, `v*` tag, PR, manual | Tests, fmt, Clippy; then the arm64 package and Docker image. PRs only build. |
| `quality.yml` | PRs/pushes that change code | RustSec `cargo audit`; an informational LCOV coverage report (no threshold) on the main branch and manual runs. |
| `release.yml` | Manual | Version bump, `Cargo.toml`/`Cargo.lock`, tests, `chore(release): vX.Y.Z` commit, annotated tag and the release chain. |

- A push to `main` and a manual run from `main` publish the `latest` image; a `vX.Y.Z` tag publishes `X.Y.Z` +
  `latest`. A manual run from a feature branch only builds.
- `build.rs` embeds the version from the git tag; `SOURCE_DATE_EPOCH` makes the date reproducible.
- A source image build has no `.git`. Pass the version details with the build arguments `BOTGEK_VERSION` and
  `BOTGEK_SHA`.
- The runtime image uses a non-root user and contains no ffmpeg.
- Artifacts are kept for 1 day; GitHub prunes the oldest caches at its 10 GB limit.

For a local release run `./release.sh patch` or `./release.sh minor --push` on a clean working tree.

## TLS and dependencies

Serenity 0.12's Rustls gateway backend pins the old `rustls-webpki 0.102`, so its supported **native-TLS**
backend is used instead. On Linux/ARM OpenSSL is built vendored (needs a C toolchain, Perl and make); Windows
uses the OS TLS. The bot's own HTTP clients use **Rustls 0.23**.

`RUSTSEC-2026-0049/0098/0099/0104` are not silenced with exceptions. Reconsider this choice when the upstream
gateway is updated, and do not assume the dependency audit passes without its CI result.

## Troubleshooting

| Symptom | Likely cause | Fix |
| --- | --- | --- |
| `/mcp` or health endpoints unreachable | Invalid `WEB_BIND` or port in use; for MCP, `MCP_TOKEN` missing or too short | Fix `.env` and restart; look for `HTTP server` or `MCP` in the log. |
| Bot does not start | SQLite cannot be opened, or a broken settings file | Check volume permissions and the log. |
| `/api/ready` returns 503 | SQLite not accessible or Discord disconnected | Check volume permissions and logs. |
| No card is sent | Message Content Intent off, missing permission, or capacity full | Check the portal and permissions, and the logs. |
| Original message is not deleted | No **Manage Messages**, `DELETE_ORIGINAL=false`, or deletion is off in `/settings` | Grant the permission or change the setting. |
| Reels do not play on the card | `INSTAGRAM_SESSIONID` empty or expired | Set a new `sessionid` cookie; the log shows a session error when it expires. |
| "X refused the login" in the log | `X_AUTH_TOKEN` expired, or the account is locked | Log in on x.com, clear any lock and set the new `auth_token`; until then FxTwitter translates. |
| Commands are missing | No `applications.commands` in the invite link | Invite the bot again with the right scope. |
