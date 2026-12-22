# MCP server

Botgek publishes a [Model Context Protocol](https://modelcontextprotocol.io) (Streamable HTTP) server at
`/mcp`, on the bot's internal HTTP server (`WEB_BIND`, `WEB_PORT`). During development and debugging it gives an MCP client
access to version, readiness, metrics, recent logs, settings, Discord cache, card database and link previews,
without a shell or `docker exec`. There is no extra container, port or service.

Configuration keys: [CONFIGURATION.md](CONFIGURATION.md). Internals: [modules/mcp.md](modules/mcp.md).

## Requirements

- A running bot.
- `MCP_TOKEN` in `.env`: **32–512 characters**, no leading/trailing whitespace. If empty or invalid the endpoint
  stays closed (**503**); the health endpoints and the Discord bot are unaffected.
- With Docker, Compose passes `MCP_TOKEN` to the container; no extra port mapping is needed.
- An MCP client that supports HTTP POST with a Bearer header.

## Setup

1. Generate a separate token and write it to `.env`:

   ```sh
   openssl rand -hex 32
   ```

   ```dotenv
   MCP_TOKEN=<output of openssl rand -hex 32>
   ```

   Keep the token out of Git, chats, logs and screenshots. `.env` is already in `.gitignore`.

2. Start the bot:

   ```sh
   docker compose up -d --build
   # or locally:
   cargo run --locked
   ```

3. Verify the endpoint:

   ```sh
   BASE=http://127.0.0.1:3000/mcp

   curl -s "$BASE" \
     -H "Authorization: Bearer $MCP_TOKEN" \
     -H "Content-Type: application/json" \
     -H "MCP-Protocol-Version: 2026-07-28" \
     -d '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
   ```

   Expected: `2026-07-28` in `result.supportedVersions`, and `botgek` as
   `result._meta["io.modelcontextprotocol/serverInfo"].name`.

Restart the bot after changing the token.

## Endpoint and authentication

| Property | Behavior |
| --- | --- |
| URL | `http://<bot-host>:<WEB_PORT>/mcp`; by default `http://127.0.0.1:3000/mcp`. |
| Method | `POST` only. `GET`/`DELETE` → **405** with `Allow: POST`. |
| Authentication | `Authorization: Bearer <MCP_TOKEN>`; missing/wrong → **401** with `WWW-Authenticate`. |
| Closed endpoint | `MCP_TOKEN` unset or invalid → **503**. |
| Origin | An `Origin` header must equal `Host`; otherwise **403** (DNS rebinding protection). |
| Version | In the modern flow the header `MCP-Protocol-Version: 2026-07-28` must match `params._meta["io.modelcontextprotocol/protocolVersion"]` in the body; a contradiction is a **400**. |
| Notifications | `notifications/*` or requests without an `id` return **202 Accepted**. |

The server supports the sessionless `2026-07-28` flow (`server/discover`) and the old `initialize` +
`notifications/initialized` handshake with the versions `2025-11-25`, `2025-06-18`, `2025-03-26` and
`2024-11-05`.

## Registering a client (DSH)

In a profile file such as `~/.dsh/profiles/desktop/cordis.patch.yml`:

```yaml
- insert:
    - id: mcp-botgek
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: botgek
        transport: streamable-http
        url: http://<bot-host>:<WEB_PORT>/mcp
        headers:
          Authorization: "Bearer <MCP_TOKEN>"
        toolCallTimeoutMs: 60000
        failOnStartupError: false
```

After a restart of DSH the tools appear as `mcp__botgek__*`, e.g. `mcp__botgek__bot_status`.

To keep the token out of the YAML, define `MCP_TOKEN` in the client's environment and use:

```yaml
headers: !!js "(process.env.MCP_TOKEN ? { Authorization: 'Bearer ' + process.env.MCP_TOKEN } : {})"
```

The profile file is specific to the machine; never commit the token to a repository.

## Calls

Every JSON-RPC request is a single HTTP POST. The body is a request or notification; the response is
`application/json`.

Required headers:

- `Authorization: Bearer <MCP_TOKEN>`
- `Content-Type: application/json`
- `MCP-Protocol-Version: 2026-07-28` in the modern flow

```sh
BASE=http://127.0.0.1:3000/mcp

# Discovery: versions, capabilities, server identity
curl -s "$BASE" \
  -H "Authorization: Bearer $MCP_TOKEN" \
  -H "Content-Type: application/json" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -d '{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'

# Tool list
curl -s "$BASE" \
  -H "Authorization: Bearer $MCP_TOKEN" \
  -H "Content-Type: application/json" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'

# Tool call
curl -s "$BASE" \
  -H "Authorization: Bearer $MCP_TOKEN" \
  -H "Content-Type: application/json" \
  -H "MCP-Protocol-Version: 2026-07-28" \
  -d '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bot_status","arguments":{},"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}'
```

The response envelope is `{"jsonrpc":"2.0","id":…,"result":…}`. The tool output is JSON text in
`result.content[0].text`; `result.isError` marks an error. A tool error is not an HTTP error: the response is
`200` with `isError: true`.

Windows PowerShell 5.1 can break the JSON quotes in `curl.exe -d` and decode the response as Latin-1. Build
the body with `ConvertTo-Json` and use `Invoke-RestMethod` there (or Git Bash/WSL/PowerShell 7):

```powershell
$headers = @{
  Authorization          = "Bearer $env:MCP_TOKEN"
  "MCP-Protocol-Version" = "2026-07-28"
}
$body = @{
  jsonrpc = "2.0"; id = 3; method = "tools/call"
  params  = @{
    name      = "bot_status"
    arguments = @{}
    _meta     = @{ "io.modelcontextprotocol/protocolVersion" = "2026-07-28" }
  }
} | ConvertTo-Json -Depth 8
Invoke-RestMethod -Uri "http://127.0.0.1:3000/mcp" -Method Post -Headers $headers `
  -ContentType "application/json" -Body $body
```

## Tools

| Tool | Purpose |
| --- | --- |
| `bot_status` | Version, uptime, Discord readiness, database/settings state and a configuration summary without secrets. |
| `bot_metrics` | Conversion queue, success/error per platform and latency buckets. |
| `bot_diagnostics` | Detailed telemetry, filtered with `section` (see below). |
| `bot_logs` | Latest tracing logs in memory (`limit`, `min_level`; at most 512 events). |
| `settings_get` | Bot-wide defaults and all server records, with the content revision. |
| `settings_patch` | JSON merge patch; saved with the same normalization as `/settings`, affects the bot **immediately**. Only way to set `ai_guilds`. |
| `discord_overview` | Servers/channels/roles in the Serenity cache, with boost level (`premium_tier`) and upload limit (`file_limit_bytes`); no request to Discord. |
| `db_stats` | Card database path, record count, file size and the limit of 200,000 records. |
| `db_query` | A single **read-only** `SELECT`/`WITH`; at most 200 rows. |
| `convert_preview` | Resolves a link, fetches its data and returns the render plan; **sends nothing to Discord**. |
| `discord_test_card` | Sends a real Components V2 card to a channel of the authorized test server (deleted right away by default). For testing Discord REST/media/phase telemetry. |

Defaults: `bot_logs.limit=120`, `bot_logs.min_level=info`, `db_query.limit=50`, and 20 seconds of fetching for
`convert_preview`. `convert_preview` and `discord_test_card` accept `locale` (`tr`, `en-US`) to simulate the
sender's Discord language.

### Telemetry sections

Sections of `bot_diagnostics` (the top-level keys of the snapshot; names have the form `family.sub.event`):

- `rest`: per route class: requests, attempts (error = not 2xx), status codes, retries, rate limit waits,
  total time, and ambiguous/timed out/slow/invalid calls.
- `phase`: queue wait, data, render, media, avatar emoji wait, webhook resolution/wait/send, card send,
  deletion and total time.
- `http`: count/errors/bytes/latency per upstream host. Bytes of responses parsed directly into JSON are not
  counted.
- `cache`: hit/miss/expired/put/evict/negative_hit of the post and webhook caches.
- `db`: calls/errors/latency per SQLite operation; `db_stats` also returns the WAL/SHM size.
- `gateway`: event counts.
- `conversion`: count/errors/latency per platform; `conversion_queue`: queue counters.
- `process`: RSS/peak RSS, virtual memory, threads, open fds, I/O, CPU, cgroup memory/CPU/pids.
- `traces`: request timeline of the last 32 uncached fetches (host, start, duration, success, bytes). Requests
  in subtasks started with `tokio::spawn` are not traced.

A section without observations is an empty object. 429s and Discord REST calls over 2 seconds are also logged
at `warn`, so `bot_logs` and the metrics can show the same event.

## Limits and security

- `db_query` accepts only a single `SELECT`/`WITH`; write statements are rejected and BLOB content is not
  dumped.
- `settings_patch` is persistent. Pass `expected_revision` to guard against concurrent `/settings` saves; the write
  is rejected if the revision differs.
- `bot_logs` lasts as long as the process and may contain URLs; be careful when sharing logs.
- The endpoint uses the HTTP server's address (`WEB_BIND`, default `127.0.0.1`). For remote access use an SSH tunnel
  or an HTTPS reverse proxy; do not expose the port to the internet.
- The token is compared in constant time and does not
  appear in responses or logs.

## Troubleshooting

| Symptom | Likely cause |
| --- | --- |
| `401 Unauthorized` | `Authorization: Bearer <token>` missing/wrong, or the token changed after a restart. |
| `503 Service Unavailable` | `MCP_TOKEN` unset or invalid (32–512 characters); the bot may not have read `.env`. |
| `400 … JSON parsing failed` | The body is not valid JSON; PowerShell 5.1 may have broken the quotes. |
| `400 … does not match protocolVersion` | The `MCP-Protocol-Version` header and `_meta` in the body differ. |
| `403` | The `Origin` header does not match `Host`. |
| `405 Method Not Allowed` | A method other than `POST` was used. |
| `404` (modern flow) | Unsupported MCP method; the old flow returns the same error as `200` + JSON-RPC error. |
| Empty/incomplete tool list | Wrong endpoint or token; the client could not connect. |

## Testing

The integration test covers authentication, `tools/list`, `tools/call`, `settings_patch` and the old
`initialize` flow:

```sh
cargo test --locked web::tests::mcp_endpoint_authenticates_and_serves_tools
```
