# Project map

A routing document for agents: which file a task starts in, which document to read and how to verify.
The details are in the module docs ([docs/modules/README.md](../modules/README.md)); the working method is
in [WORKFLOW.md](WORKFLOW.md). `scripts/outline.sh --check` compares this file with the repository; update
it when you add, delete or move a file.

## At a glance

Botgek is a single Rust binary (serenity + tokio + axum + SQLite). It catches social media links posted in
Discord, fetches the post itself, builds a Components V2 card and sends it. A small HTTP server (health
endpoints and the operator's MCP server at `/mcp`) runs in the same process.

```text
handler.rs ─► converters::enqueue_message ─► queue ─► builtin::handle
   parser (URL) · settings resolution · role filter    ├─ builtin::fetch ─► <platform>::fetch ─► BuiltinPost
                                                       ├─ render::plan_media / resolve_media
                                                       ├─ v2::build_payload (Components V2 JSON)
                                                       └─ raw / transport ─► Discord REST ─► store
```

Slash and message commands: `handler::interaction_create` ─► `commands::handle` (hooks + panic protection)
─► command handler ─► `converters::convert_now`.

## Task ─► where to look first

| Task | Start | Doc | Search anchor | Verify |
| --- | --- | --- | --- | --- |
| URL not recognized / wrong canonical form | `src/converters/parser.rs` | converters.md | `parse_message`, `Platform` | `cargo test parser` |
| Missing/wrong data of a platform | `src/converters/builtin/<platform>.rs` | platforms/`<platform>`.md | `fn fetch` | `cargo test <platform>` |
| Add a platform | parser ─► platform module ─► `builtin/mod.rs` ─► `settings.rs` | DEVELOPMENT.md (Adding a platform) | `platform_key`, `Module` | full verification |
| Card look (layout, metrics, buttons) | `src/converters/builtin/v2.rs` | rendering.md | `build_payload`, `V2Card` | `cargo test v2` |
| Media count, downloads, video size | `render.rs`, `media.rs` | rendering.md | `plan_media`, `resolve_media` | `cargo test render` |
| Sending, webhook impersonation, deletion | `builtin/mod.rs` (`handle`), `webhook.rs`, `raw.rs`, `transport.rs` | pipeline.md | `send_via_webhook`, `delete_original` | `cargo test builtin` |
| Cache, single-flight, failure cache | `builtin/cache.rs`, `coordination.rs` | pipeline.md | `post_cache_key` | `cargo test cache` |
| Queue, concurrency, `/convert` flow | `src/converters/mod.rs` | converters.md | `enqueue_message`, `convert_now` | `cargo test converters::` |
| Source message edited/deleted | `src/converters/tracking.rs`, `handler.rs` | handler.md | `message_update`, `message_delete` | `cargo test converters::tracking` |
| Add/change a slash or message command | `src/commands/mod.rs` | commands.md | `register`, `everywhere` | `cargo test commands::` |
| Command hooks, panic protection | `src/commands/hooks.rs` | commands.md | `pre_command`, `post_command` | `cargo test hooks` |
| Letterboxd follow feed (`/letterboxd`) | `src/letterboxd_feed.rs`, `src/commands/letterboxd.rs` | platforms/letterboxd.md | `diary`, `follow_letterboxd` | `cargo test letterboxd` |
| Steam card / `/steam`, `/steamtop`, `/steamplayers` | `src/converters/builtin/steam.rs`, `src/commands/steam.rs` | platforms/steam.md | `read_item`, `read_history`, `build_card` | `cargo test steam` |
| Fun games (`/duel`, `/bomb`...) | `src/commands/fun.rs` | commands.md | `custom_id` with the `fun:` prefix | `cargo test fun::` |
| AI chat | `handler.rs` (`reply_with_ai`), `src/ai/` | ai.md | `should_trigger_ai_chat` | `cargo test ai::` |
| Add/change a setting | `settings.rs` ─► `commands/settings.rs` ─► `settings.json` | settings.md, CONFIGURATION.md | `SETTINGS_SCHEMA_VERSION`, `sanitize` | `cargo test settings` |
| `/settings` screen, setup message | `src/commands/settings.rs` | commands.md | `View`, `apply`, `welcome` | `cargo test commands::settings` |
| Card/reply language | `src/locale.rs` | settings.md | `resolve`, `Lang::pick` | `cargo test locale` |
| Role filter | `src/policy.rs` | settings.md | `allows` | `cargo test policy` |
| Environment variable | `config.rs` ─► `.env.example` | CONFIGURATION.md | `from_env`, `env_bool` | `cargo test config` |
| Health endpoints, HTTP server | `src/web.rs` | web.md | `build_router` | `cargo test web::` |
| Add an MCP tool | `src/mcp.rs` (`tool_definitions` + dispatch) | MCP.md, mcp.md | `tool_definitions` | `cargo test mcp::` |
| Metric, counter, latency | `src/telemetry.rs` | telemetry.md | `Metric` | `cargo test telemetry` |
| Persistent card record (SQLite) | `src/store.rs` | store.md | `remember`, `cards_for_source` | `cargo test store::` |
| Link preview / SSRF safety | `preview.rs`, `safe_http.rs`, `opengraph.rs` | preview.md | `safe_http` | `cargo test preview` |
| Version, build, CI, Docker | `build.rs`, `release.sh`, `.github/workflows/`, `Dockerfile` | OPERATIONS.md | | review CI file changes by hand |

Module docs are under `docs/modules/` (platforms under `platforms/`); `ARCHITECTURE.md`, `CONFIGURATION.md`,
`DEVELOPMENT.md`, `OPERATIONS.md` and `MCP.md` are under `docs/`.

## File map

**Do not read a file over 1000 lines from start to end**: `scripts/outline.sh <file>` prints its outline with
line numbers (`--tree` prints line counts); then read only the range you need. Tests are mostly in the same
file under `mod tests`.

### Core

| File | Purpose |
| --- | --- |
| `src/main.rs` | Startup order, CLI flags, logging, HTTP client, gateway, HTTP server, shutdown. |
| `src/config.rs` | `Config`: environment variables. `env_bool`. |
| `src/version.rs` | Build details, User-Agent strings (shared with `build.rs`). |
| `src/handler.rs` | Gateway events: messages, edits, deletions, interactions, card delete permission, AI trigger and rate budget. |
| `src/locale.rs` | `Lang`, the user's remembered locale, `resolve` (language, translation target, AI permission). |
| `src/policy.rs` | The single decision point of the role filter. |
| `src/presence.rs` | Bot status with server and link totals, refreshed every 5 minutes. |
| `src/letterboxd_feed.rs` | Letterboxd follow feed: RSS polling, rate/backoff, sending cards to channels. |
| `src/settings.rs` | Settings schema, scope resolution (global ─► server ─► channel), validation, the single save path. Tests in `src/settings/tests.rs`. |
| `src/store.rs` | SQLite: card ─► sharing user, server settings, user languages, Letterboxd follows, read-only queries. |
| `src/telemetry.rs` | A single `Metric` table: counters, latency distribution, traces. |
| `src/benchmarks.rs` | Manual offline measurement. |
| `src/proptests.rs` | `proptest` property tests for past bugs and implicit invariants. |
| `src/logs.rs` | In-memory log ring of 512 events for MCP. |
| `src/alerts.rs` | DM to `OWNER_ID` for events that need the owner's attention (once per 6 hours). |
| `src/utils/mod.rs` | `truncate_chars`, `secret_matches`, `base64_encode`, time helpers. |
| `src/utils/mentions.rs` | `build_selective_allowed_mentions`. |

### Commands, AI, HTTP, MCP

| File | Purpose |
| --- | --- |
| `src/commands/mod.rs` | Command definitions/registration, `/convert`, `/help`, Apps → Convert / Refresh / Delete, card buttons. |
| `src/commands/settings.rs` | `/settings` screen, setup steps and setup message. |
| `src/commands/explain.rs` | Apps → Why no card. |
| `src/commands/hooks.rs` | `pre_command`/`post_command`, panic catching, fixed error text. |
| `src/commands/gif.rs` | `/make-gif`, Apps → Make GIF. |
| `src/commands/letterboxd.rs` | `/letterboxd` (follow, unfollow, list), `/whowatched`. |
| `src/commands/steam.rs` | `/steam game:` (autocompleting store search ─► Steam card), `/steamtop`, `/steamplayers`. |
| `src/commands/fun.rs` | Mini games and fun commands. |
| `src/ai/mod.rs` | Groq/Gemini client, provider order and fallback, error types. |
| `src/ai/discord.rs` | AI context: reply chain, replied-to message, images. |
| `src/web.rs` | Internal HTTP server: health endpoints and the `/mcp` route. |
| `src/mcp.rs` | `/mcp` endpoint, Bearer authentication, tool definitions and dispatch. |

### Conversion pipeline

| File | Purpose |
| --- | --- |
| `src/converters/parser.rs` | `Platform`, `ParsedPost`, `parse_message`: URL patterns, canonicalization, spoilers. |
| `src/converters/mod.rs` | Queue (`enqueue_message`), `convert_now`, `ConvertError`. |
| `src/converters/tracking.rs` | Source message ─► card mapping; keeps a card in step with its edited/deleted source. |
| `src/converters/builtin/mod.rs` | `fetch`, `handle`, shared HTTP/time/URL helpers, card recognition, refresh. |
| `src/converters/builtin/model.rs` | `BuiltinPost`, `Author`, `Stats`, `Media`: data types shared by the platforms. |
| `src/converters/builtin/cache.rs` | Post cache (600 s / 512) and failure cache (30 s). |
| `src/converters/builtin/coordination.rs` | Single-flight lock per key. |
| `src/converters/builtin/transport.rs` | Discord transport: bounded responses, route waits, no blind POST retry. |
| `src/converters/builtin/raw.rs` | Raw Discord REST: channel message, webhook, interaction response, multipart. |
| `src/converters/builtin/webhook.rs` | Impersonation webhook: target channel, find/create, cache, send. |
| `src/converters/builtin/render.rs` | Media plan, downloads, visibility decision, number formatting. |
| `src/converters/builtin/components.rs` | Components V2 type codes and shared parts (`text`, `section`, `thumbnail`, `separator`, `row`, `link_button`). |
| `src/converters/builtin/v2.rs` | Components V2 card body (`build_payload`). |
| `src/converters/builtin/pager.rs` | ◀ ▶ gallery pages for posts with more than 10 images; "Read more" text pages of Reddit, Steam news and quoted tweets (ephemeral). |
| `src/converters/builtin/avatar_emoji.rs` | Uploads X author avatars as application emojis and caches them. |
| `src/converters/builtin/media.rs` | Media downloads, file name/MIME, Discord file limit, `is_twimg_mp4`. |
| `src/converters/builtin/animated_webp.rs` | `/make-gif`: X MP4 ─► animated WebP (OpenH264 + libwebp). |
| `src/converters/builtin/shop.rs` | Shared shop product card: `Product`, v1 embed card, amount helpers. |
| `src/converters/builtin/preview.rs` | Generic preview boundary shared by the adapters that rely on OG tags. |
| `src/converters/builtin/opengraph.rs` | OpenGraph/twitter meta parser. |
| `src/converters/builtin/safe_http.rs` | Fetches untrusted URLs without trusting DNS or redirects (SSRF protection). |
| `src/converters/builtin/translate.rs` | Language policy for X translation. |

### Platform modules (`src/converters/builtin/`: only fetch data, return `BuiltinPost`)

| File | Platform / note |
| --- | --- |
| `src/converters/builtin/twitter.rs` | X: FxTwitter + vxTwitter fallback, translation, quote. |
| `src/converters/builtin/twitter/tests.rs` | Table-driven X tests (virtual time). |
| `src/converters/builtin/twitter/official.rs` | X's own web API: completes and translates vxTwitter data. |
| `src/converters/builtin/twitter/official/tests.rs` | Tests of X's own data. |
| `src/converters/builtin/reddit.rs` | Reddit JSON. |
| `src/converters/builtin/reddit_gql.rs` | Reddit GraphQL comment context. |
| `src/converters/builtin/reddit_video.rs` | v.redd.it video+audio ─► single MP4. |
| `src/converters/builtin/instagram.rs` | Instagram. |
| `src/converters/builtin/tiktok.rs` | Data embedded in the TikTok page. |
| `src/converters/builtin/bluesky.rs` | Bluesky XRPC. |
| `src/converters/builtin/spotify.rs` | Spotify preview and card. |
| `src/converters/builtin/spotify_video.rs` | Spotify 30 s MP3 ─► MP4 with cover. |
| `src/converters/builtin/twitch.rs` | Twitch clip (GraphQL). |
| `src/converters/builtin/kick.rs` | Kick clip (site API, clkick MP4). |
| `src/converters/builtin/xbox.rs` | Xbox game clip (page state, direct MP4). |
| `src/converters/builtin/pixiv.rs` | Pixiv artwork. |
| `src/converters/builtin/artstation.rs` | ArtStation artwork (project JSON through datacat). |
| `src/converters/builtin/tumblr.rs` | Tumblr (fxtumblr renderer + OG fallback). |
| `src/converters/builtin/facebook.rs` | Facebook post/video/reel. |
| `src/converters/builtin/youtube.rs` | YouTube Shorts and community posts. |
| `src/converters/builtin/letterboxd.rs` | Letterboxd film/review/profile cards, diary RSS parsing. |
| `src/converters/builtin/miniflux.rs` | Miniflux share card + "Read more" button. |
| `src/converters/builtin/amazon.rs` | Amazon product page (datacat Markdown) ─► `Product`. |
| `src/converters/builtin/trendyol.rs` | Trendyol product page ─► `Product`. |
| `src/converters/builtin/hepsiburada.rs` | Hepsiburada product page ─► `Product`. |
| `src/converters/builtin/steam.rs` | Steam game card, SteamDB price history, store search. |
| `src/converters/builtin/steam_players.rs` | `/steamtop` and `/steamplayers` cards. |
| `src/converters/builtin/steam_news.rs` | Steam news/announcement card: event endpoint, BBCode → markdown. |

### Outside `src/`

| Path | Purpose |
| --- | --- |
| `tests/fixtures/settings-resolution.json` | Cases for settings scope resolution. |
| `settings.json` | Default bot-wide settings (root). |
| `.env.example` | Sample environment variables. |
| `build.rs`, `build-support/version-parse.rs` | Derive the version from the git tag. |
| `release.sh` | Version tagging. |
| `scripts/outline.sh` | Navigation tool (outline, definition search, map check). |

## Changes that go together

Whoever touches one of these checks them all:

- **Settings schema:** `src/settings.rs` ↔ `settings.json` ↔ `src/commands/settings.rs` ↔ `tests/fixtures/settings-resolution.json` ↔ `docs/CONFIGURATION.md`.
- **Adding/removing a platform:** `parser.rs` (`Platform`) ↔ `builtin/mod.rs` (`fetch`, `platform_key`) ↔ `settings.rs` (`Module`) ↔ `docs/modules/platforms/`.
- **Environment variable:** `src/config.rs` ↔ `.env.example` ↔ `docs/CONFIGURATION.md` ↔ `docker-compose.yml`.
- **User-visible text:** Turkish and English together (`Lang::pick`).
- **MCP tool:** `src/mcp.rs` ↔ `docs/MCP.md`.
- **Time/size budgets:** code constant ↔ the tables in `docs/ARCHITECTURE.md`.

## Glossary

| Term | Meaning |
| --- | --- |
| Card | The Components V2 message the bot sends; a shop product card is a classic embed (`shop.rs`). |
| `Platform` | One of the 20 supported sources (`parser.rs`). Its key is a lowercase string: `platform_key`. |
| `ParsedPost` | A parsed link: platform, canonical URL, spoiler, user comment. |
| `BuiltinPost` | Fetched, platform-independent post data (`builtin/model.rs`). |
| `EngineSettings` / `GuildSettings` | Effective settings resolved for one message. |
| Interaction flow | `/convert` and the message command: awaits the result and converts even if the module is off. |
| Impersonation | Sending the card through a webhook with the user's name/avatar. |
| Fallback source | vxTwitter for X (when FxTwitter is slow or fails). |
| Datacat | Our own Cloudflare Worker proxy that returns pages which block the bot as Markdown. |
