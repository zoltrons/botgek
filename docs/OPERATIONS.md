# Operations

Deployment, updates, backups, monitoring and performance measurements. For configuration keys see
[CONFIGURATION.md](CONFIGURATION.md).

## Deploying with Docker

`docker-compose.yml` pulls the ready-made image (linux/arm64) from GHCR and applies these safeguards:

- The container runs as the non-root user `1000:1000`.
- The root file system is read-only; only the `/app/data` volume is writable. `/tmp` is a 16 MB tmpfs.
- All Linux capabilities are dropped (`cap_drop: ALL`) and `no-new-privileges` is on.
- The panel port is published only on the **host's 127.0.0.1**; inside the container `WEB_BIND=0.0.0.0` is used.
- The memory limit is 256 MB; logs use the `local` driver and rotate at 10 MB × 3 files.
- `restart: unless-stopped` is set.

Reach the panel of a remote machine through an SSH tunnel:

```sh
ssh -L 3000:127.0.0.1:3000 user@server
```

For HTTPS in production put a reverse proxy (Caddy, Nginx, Traefik) in front and set `WEB_SECURE_COOKIE=true`.
The proxy must add `X-Forwarded-For`: the login rate limit reads the client address from it, and without the
header all visitors count as one address. If the panel is also open to the local network, put the proxy's
address into `WEB_TRUSTED_PROXIES`; otherwise a client on the network could forge the header and bypass the
limit.

### Updating

```sh
git pull
docker compose pull
docker compose up -d
```

To build from source run `docker compose up -d --build`; this takes long on a Raspberry Pi.

### Moving an existing installation

- The `settings.json` in the root directory is mounted read-only as `/app/settings.legacy.json`.
- On first start it is imported if `/app/data/settings.json` does not exist.
- Later panel saves go to the file in the `botgek-data` volume; the old file on the host is no longer updated.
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

To restore, put the settings file at the path given by `BOTGEK_SETTINGS_PATH`.

## Health endpoints and monitoring

| Endpoint | Authentication | Meaning |
| --- | --- | --- |
| `GET /api/health` | None | Liveness: only says that the HTTP server is up. Returns `OK`. |
| `GET /api/ready` | None | Checks the Discord connection and persistent SQLite access; `503` if broken. The body has only two booleans. |
| `GET /api/metrics` | Required | Success/error per platform, latency histogram, cache hits, overloads, Discord REST, conversion phases, upstream hosts, SQLite, gateway and process metrics. MCP `bot_diagnostics` reads it by section. Reset on restart; contains no users, data or tokens. |
| `GET /api/logs` | Required | The newest 200 entries at `info` and above in the in-memory log ring; "Recent events" in the panel. May contain post URLs. |
| `POST /mcp` | `MCP_TOKEN` (Bearer) | Development/diagnostics MCP endpoint; `503` without a token. See [MCP.md](MCP.md). |

`/api/health` alone does not prove that the bot is connected to Discord; orchestration should use `/api/ready`.
The image's `HEALTHCHECK` does so with `botgek --healthcheck`: if the WebUI is on, it polls
`WEB_PORT/api/ready` at the `WEB_BIND` address (`127.0.0.1` for `0.0.0.0`). If the WebUI does not start
(`ADMIN_TOKEN` empty or invalid, broken `WEB_BIND`) the container counts as healthy. The state is shown by
`docker ps`; `restart: unless-stopped` does not restart an unhealthy container by itself.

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
| `build-release.yml` | push to `main`, `v*` tag, PR, manual | Tests, fmt, Clippy, panel tests; then the arm64 package and Docker image. PRs only build. |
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
| Panel does not open | `ADMIN_TOKEN` missing or shorter than 32 characters, or invalid `WEB_BIND` | Fix `.env` and restart; look for `WebUI disabled` in the log. |
| Bot does not start | SQLite cannot be opened, or a broken settings file | Check volume permissions and the log. |
| `/api/ready` returns 503 | SQLite not accessible or Discord disconnected | Check volume permissions and logs. |
| No card is sent | Message Content Intent off, missing permission, or capacity full | Check the portal and permissions, and the logs. |
| Original message is not deleted | No **Manage Messages**, `DELETE_ORIGINAL=false`, or the panel setting is off | Grant the permission or change the setting. |
| Reels do not play on the card | `INSTAGRAM_SESSIONID` empty or expired | Set a new `sessionid` cookie; the log shows a session error when it expires. |
| Commands are missing | No `applications.commands` in the invite link | Invite the bot again with the right scope. |
