# Web panel

## Purpose

The admin panel served with Axum: reads and saves settings, lists Discord roles and channels and offers health
and metrics endpoints. The panel consists of static files embedded in the binary. The MCP endpoint runs on the
same server (see [mcp.md](mcp.md)).

## Files

| File | Content |
| --- | --- |
| `src/web/mod.rs` | Router, security headers, reading and saving settings, Discord role and channel endpoints, assets. |
| `src/web/auth.rs` | Session, login, logout, CSRF header check. The master token never leaves this file. |
| `src/web/ui/index.html`, `app.css`, `app.js` | Panel interface (embedded with `include_str!`). |
| `src/web/ui/login.html`, `login.js` | Login page. |
| `tests/web-ui.test.cjs` | Panel tests (Node, no dependencies). |
| `tests/fixtures/settings-resolution.json` | Shared contract of the Rust and JS resolution. |

## Endpoints

Public: `GET /login`, `/login.js`, `/app.css`, `POST /api/auth/login`, `GET /api/health`, `GET /api/ready`
(two booleans only; read by the Docker `HEALTHCHECK`). With a session:

| Endpoint | What it does |
| --- | --- |
| `GET /`, `/app.js` | The panel. Without a session `/` redirects to the login page, the others return 401. |
| `GET /api/settings` | Current settings. The `ETag` header carries the settings revision. |
| `POST /api/settings` | Saves the settings. `If-Match` is mandatory (otherwise 428); a different revision gives 412 and `conflict: true`. |
| `GET /api/info` | Version and port. |
| `GET /api/discord/roles`, `/api/discord/channels` | Server roles and channels (from the Discord cache). |
| `GET /api/metrics` | Telemetry snapshot. |
| `GET /api/logs` | The newest 200 `info`+ entries of the in-memory log ring, for the panel's "Recent events". |
| `POST /api/auth/logout` | Ends the session. |

`/mcp` is on the same server with its own Bearer authentication.

## How it works

### Authentication

- Login uses `ADMIN_TOKEN` (32 to 512 characters), compared in constant time (`utils::secret_matches`).
  Without a token the panel stays closed and the bot keeps running.
- A session lasts 8 hours; cookie `botgek_session`, `HttpOnly`, `SameSite=Strict`, plus `Secure` with
  `WEB_SECURE_COOKIE=true`. At most 64 concurrent sessions. A restart ends all of them.
- Login rate limit: 20 failed attempts per client address within 60 s; the table tracks at most 1024
  addresses. IPv6 addresses are reduced to their /64 prefix, IPv4-mapped ones to IPv4 (`rate_key`). On a
  connection from a trusted proxy the address is the last entry of `X-Forwarded-For` (`client_ip`): only the
  addresses in `WEB_TRUSTED_PROXIES` if set, otherwise any local/private address.
- `auth::csrf`: every request except GET, HEAD and OPTIONS needs the header
  `X-Botgek-Request: 1`, or it is rejected (403). CORS is not enabled.

### Saving settings

The panel (`POST /api/settings`) and MCP (`settings_patch`) save through the same path,
`web::commit_settings`:

1. Under the lock the expected revision (`If-Match` from the panel) is compared with the hash of the current
   settings. If two tabs save at once only the first passes.
2. The new settings are built (panel: the body itself; MCP: current settings + patch), `schema_version` keeps
   the server's value and `AppSettings::sanitize` runs.
3. The file is written atomically, then memory is replaced. The work completes even if the HTTP client
   disconnects.

### Security headers

`add_security_headers` adds `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy`,
`Permissions-Policy` and a strict `Content-Security-Policy` (`script-src 'self'`, no inline scripts,
`frame-ancestors 'none'`) to every response. Static assets are revalidated with an `ETag`; other responses are
`no-store`.

### Interface

`app.js` loads the settings, resolves the global, server and channel scopes (same logic as Rust), collects
edits and posts them. No inline event handlers are used; the CSP relies on this.

## Invariants

- The panel never writes credentials to browser storage.
- A new state-changing endpoint must be behind the `csrf` layer.
- Rust and JS resolution are tested with the same fixture. Whoever changes one updates both.
- A Rust test checks that ids, classes and routes in `index.html`, `app.js` and `app.css` match
  (`panel_assets_agree_on_ids_classes_controls_and_routes`).
- Responses contain no secrets. The system prompt and role ids are considered sensitive and are not cached.

## When changing

- New setting: checklist in [settings.md](settings.md), then `index.html`, `app.js` and tests.
- New endpoint: add it to the right group (protected or public) in `build_router`.
- New static asset: `include_str!` constant, `asset_etag` and router entry.

## Tests

```sh
cargo test --locked web
node --check src/web/ui/app.js
node --check src/web/ui/login.js
node --test tests/web-ui.test.cjs
```
