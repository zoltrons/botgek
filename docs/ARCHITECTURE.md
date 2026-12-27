# Architecture

Botgek is a single Rust binary: Discord gateway client, conversion engine, internal HTTP server and SQLite store run in
the same process. This document covers the request life cycle, time budgets, caching, concurrency and the
reasons behind the design. Files and their purposes are in [agents/MAP.md](agents/MAP.md); each module's
internals are in [modules/](modules/README.md).

## Request life cycle

1. A gateway event reaches `handler`. Bot messages are ignored by default; the `respond_to_bots` setting
   enables safe bot conversion without impersonation.
2. A supported link in the message puts a job into the conversion queue (**capacity 32**). When the queue is
   full the job is not silently delayed: it is rejected and the original message stays.
3. `parser` extracts the platform, canonical URL, spoiler mark and user comment.
4. Settings resolve in the order global → server → channel. A thread inherits only its parent channel's
   settings; there is no category scope. Nothing is converted if the module is off.
5. The role filter applies. An empty allowlist grants no access; if the role lookup fails, an active filter
   denies access.
6. The platform converter fetches the data. Enrichment (translation, preview, thread position) runs in separate
   tasks with their own budget.
7. The card is built as Components V2 and sent through Discord REST.
8. Only after a successful send is the original message deleted (if `DELETE_ORIGINAL` is on) and the card–sharer
   mapping written to SQLite. A POST with an unknown outcome is not sent again automatically.
9. Telemetry counters and the latency histogram are updated.

## Time budgets

| Stage | Limit |
| --- | --- |
| Card target (data + media + send) | **1 s** |
| First data when no source answers | **3 s** |
| Waiting for the impersonation webhook | at most **200 ms** |
| Reserved for the Discord POST | **250 ms** |
| Waiting for a missing X avatar emoji | until **1 s** after the start of the card |
| X: patience with the main source before the fallback carries the card | **150 ms** |
| X: shared FxTwitter request | 8 s |
| X's own data next to vxTwitter | 800 ms, plus 700 ms if it needs a translation |
| X: inline replied-to post before sending | 500 ms |
| Extra X data after the card is sent (thread position, fallback replied-to post) | 4 s |
| X link preview (after the card is sent) | 2 s |
| Reddit link preview (after the card is sent) | 3 s |
| Reddit video merge | **5 s** (with a cancel signal from the caller) |
| Generic upstream request | 6 s |
| Page through the datacat proxy | 20 s |
| Media download request | 12 s |

These are configured limits, **not a measured p95 or a RAM guarantee**.

## Concurrency and cancellation

| Flow | Concurrent jobs |
| --- | --- |
| Automatic message conversion | 8 (queue capacity 32) |
| Native conversion handler | 16 |
| Jobs (running and queued) of one server | 16 |
| Interactions (`/convert`, message command) | 4 |
| Reddit video merge | 2 |
| Spotify preview video | 2 |
| `/make-gif` | 1 |
| AI requests | 2 |

Interactions have a small capacity of their own, separate from the automatic queue: under load the command
answers "busy" right away and queued cards are not delayed. Every conversion runs in its own task, so a panic
loses only that card.

## Caching and request merging

- The post cache holds **512 entries for 600 seconds** (Letterboxd and Spotify: 3600 seconds). Source,
  translation, quote and video budget are part of the key.
- An incomplete X result (a missing translation, or fallback data) is not cached: the next share tries the main
  source again.
- Concurrent requests for the same key are merged into one fetch.
- Failed fetches stay in a short-lived failure cache (30 s).
- NSFW/spoiler decisions are not written to the source cache.
- Metrics may be stale for the lifetime of a cache entry.

## Platform engines

There is a single engine: the bot reads every post itself and builds the card itself. External preview (proxy)
services are not used; if a card cannot be made the original message stays. Sources, limits and fallbacks of
each platform are in [modules/platforms/](modules/platforms/). Several of them use undocumented endpoints
(Facebook, Pixiv, Twitch, YouTube, Kick, Xbox); those with a fallback use the page's public OG preview when
the endpoint cannot be read.

There is no ffmpeg: Reddit videos are merged, Spotify previews encoded and `/make-gif` videos converted in
Rust.

## Preview safety

The X link preview and the OG-based adapters go only to public HTTP(S), ports 80/443 and verified DNS
addresses:

- Private, loopback, link-local, multicast and documentation addresses are rejected.
- Redirects are verified again; at most 3 are followed.
- Requests ignore the environment's proxy (`.no_proxy()`).
- Syntax and DNS of media URLs are checked before publishing; this does not guarantee that they stay playable.

## Rendering and persistence

- Native cards use Discord Components V2, without a classic embed fallback or a card style option. The only
  exception is the shop product card (Amazon/Trendyol/Hepsiburada), a classic embed by the owner's choice (see
  [modules/platforms/shop.md](modules/platforms/shop.md)).
- Empty custom emoji fields use the Unicode default, so installs without a custom emoji set can make cards too.
- `settings.json` is written to a temporary file in the same directory, flushed and atomically replaced. Server
  records are rows in SQLite. Saves are serialized and the disk work does not block an async worker.
- A broken settings file never starts the bot with the default access policy: fix the file or restore a backup.
- SQLite uses WAL; work goes through a bounded blocking worker. Card records are limited to 200,000 entries and
  pruned.
- If SQLite cannot be opened the bot refuses to start, instead of running without persistence.

## Internal HTTP server

- `/api/health`, `/api/ready` and `/mcp` ([modules/web.md](modules/web.md)). There is no web panel.
- The application does not terminate TLS; remote access needs an HTTPS reverse proxy or an SSH tunnel.
- `/mcp` is a Streamable HTTP MCP endpoint protected by `MCP_TOKEN` ([MCP.md](MCP.md)).

## AI and translation

- AI chat runs only with `GROQ_API_KEY` or `GEMINI_API_KEY`, the `ai_chat` module on and the server listed in
  `ai_guilds`; never in DMs. It is triggered by
  mentioning the bot or replying to one of its chat messages; bot messages never trigger it. Providers, context
  and privacy: [modules/ai.md](modules/ai.md).
- X posts are translated only with X's own translation. The target is the server's language or a language chosen in
  `/settings`; languages in `translation_skip` are left as they are.
- Card texts and replies are Turkish or English (`src/locale.rs`).
- Card conversion and AI chat use the same role filter policy.

## Error semantics

- The original message is deleted only after a successful send. A Discord POST with an unknown outcome is not
  repeated automatically; the original stays and the error is logged.
- A 429 wait is never shortened.
- When capacity is exhausted the original message stays.
- When a source is slow the card is sent with the data at hand.
- If a Reddit video cannot be merged, the silent remote video stays.
- Tests that fail or lack a prerequisite are never reported as passed.
