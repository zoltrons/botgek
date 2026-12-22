# MCP server (internals)

## Purpose

A Model Context Protocol endpoint in the bot's own process for development and debugging. Setup, tools,
protocol versions, limits and call examples are in [MCP.md](../MCP.md).

## Files

`src/mcp.rs` (transport, authentication, tools). `web::build_router` mounts the `/mcp` path.

## How it works

- A single `POST /mcp` endpoint with `application/json` responses (Streamable HTTP, sessionless). The request
  headers are checked before the body: Bearer token, `Origin`, protocol version.
- Every tool is defined with its schema in `tool_definitions` and dispatched by `call_tool`. `tool_result`
  wraps the response in `content` with an error flag.
- `convert_preview` uses the panel's HTTP client and the `builtin::fetch` path. `post_json` summarizes the
  output with a limited quote depth.

## Invariants

- `settings_patch` is persistent. Merge patch semantics: `null` removes a field, objects merge recursively.
- `db_query` rejects write statements.
- Tool output never contains tokens, session cookies or `INSTAGRAM_SESSIONID`.

## When changing

New tool: schema in `tool_definitions`, mapping in `call_tool`, a separate `async fn tool_...` with bounded
output (`limit`, character cut) and a row in [MCP.md](../MCP.md).

## Tests

`cargo test --locked mcp`. The curl examples in `docs/MCP.md` serve for live verification.
