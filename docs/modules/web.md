# Internal HTTP server

## Purpose

A small Axum server with the health endpoints and the operator's MCP endpoint (see [mcp.md](mcp.md)). There is no
web panel: admins change server settings in Discord with `/settings` ([commands.md](commands.md)).

## Files

| File | Content |
| --- | --- |
| `src/web.rs` | `WebState`, router, `ready_url` for `--healthcheck`, tests. |

## Endpoints

| Endpoint | What it does |
| --- | --- |
| `GET /api/health` | Liveness, returns `OK`. |
| `GET /api/ready` | Discord connection and SQLite, two booleans; `503` if broken. Read by the Docker `HEALTHCHECK`. |
| `POST /mcp` | MCP, Bearer `MCP_TOKEN`; `503` without a token. `GET` and `DELETE` are not allowed. |

## How it works

The server always starts, on `WEB_BIND` (default `127.0.0.1`) and `WEB_PORT` (default 3000). An invalid
`WEB_BIND` disables it. Request bodies are limited to 64 KiB.

## Invariants

- The health endpoints have no authentication, so they return nothing beyond liveness and two booleans.
- Every other route needs its own authentication.

## When changing

New route: `build_router`, then the table above and [OPERATIONS.md](../OPERATIONS.md#health-endpoints-and-monitoring).

## Tests

`cargo test --locked web`.
