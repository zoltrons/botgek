# Module docs

What each module does, which files it lives in, which rules it follows and what to watch when changing it. For
the system level read [ARCHITECTURE.md](../ARCHITECTURE.md), for settings and operations
[CONFIGURATION.md](../CONFIGURATION.md) and [OPERATIONS.md](../OPERATIONS.md). The path of a message through
the code is drawn in [agents/MAP.md](../agents/MAP.md#at-a-glance).

## Index

| Document | Code |
| --- | --- |
| [runtime.md](runtime.md) | `main.rs`, `config.rs`, `version.rs`, `utils/`, `logs.rs`, `alerts.rs` |
| [handler.md](handler.md) | `handler.rs` |
| [settings.md](settings.md) | `settings.rs`, `policy.rs`, `locale.rs` |
| [store.md](store.md) | `store.rs` |
| [telemetry.md](telemetry.md) | `telemetry.rs`, `benchmarks.rs` |
| [commands.md](commands.md) | `commands/` |
| [converters.md](converters.md) | `converters/mod.rs`, `converters/parser.rs` |
| [pipeline.md](pipeline.md) | `builtin/mod.rs`, `model.rs`, `cache.rs`, `coordination.rs`, `transport.rs`, `raw.rs`, `webhook.rs` |
| [rendering.md](rendering.md) | `builtin/render.rs`, `v2.rs`, `components.rs`, `media.rs`, `pager.rs` |
| [preview.md](preview.md) | `builtin/preview.rs`, `opengraph.rs`, `safe_http.rs` |
| [web.md](web.md) | `web.rs` |
| [mcp.md](mcp.md) | `mcp.rs` |
| [ai.md](ai.md) | `ai/` |
| [platforms/](platforms/) | One file per platform, see below |

### Platforms

| Platform | Document | Code |
| --- | --- | --- |
| X (Twitter) | [twitter.md](platforms/twitter.md) | `twitter.rs`, `translate.rs` |
| Reddit | [reddit.md](platforms/reddit.md) | `reddit.rs`, `reddit_gql.rs`, `reddit_video.rs` |
| Instagram | [instagram.md](platforms/instagram.md) | `instagram.rs` |
| TikTok | [tiktok.md](platforms/tiktok.md) | `tiktok.rs` |
| Bluesky | [bluesky.md](platforms/bluesky.md) | `bluesky.rs` |
| Spotify | [spotify.md](platforms/spotify.md) | `spotify.rs`, `spotify_video.rs` |
| Twitch | [twitch.md](platforms/twitch.md) | `twitch.rs` |
| Kick | [kick.md](platforms/kick.md) | `kick.rs` |
| Xbox | [xbox.md](platforms/xbox.md) | `xbox.rs` |
| Pixiv | [pixiv.md](platforms/pixiv.md) | `pixiv.rs` |
| ArtStation | [artstation.md](platforms/artstation.md) | `artstation.rs` |
| Tumblr | [tumblr.md](platforms/tumblr.md) | `tumblr.rs` |
| Facebook | [facebook.md](platforms/facebook.md) | `facebook.rs` |
| YouTube | [youtube.md](platforms/youtube.md) | `youtube.rs` |
| Letterboxd | [letterboxd.md](platforms/letterboxd.md) | `letterboxd.rs` |
| Miniflux | [miniflux.md](platforms/miniflux.md) | `miniflux.rs` |
| Amazon | [amazon.md](platforms/amazon.md) | `amazon.rs` |
| Trendyol | [trendyol.md](platforms/trendyol.md) | `trendyol.rs` |
| Hepsiburada | [hepsiburada.md](platforms/hepsiburada.md) | `hepsiburada.rs` |
| Steam | [steam.md](platforms/steam.md) | `steam.rs`, `steam_news.rs`, `steam_players.rs` |
| Shop card (shared) | [shop.md](platforms/shop.md) | `shop.rs` |

The platform files are under `src/converters/builtin/`.

## Structure of a document

All documents use the same headings, so the same kind of information is always in the same place:

- **Purpose:** what the module does, in one paragraph.
- **Files:** what is in which file.
- **Input and output:** what it takes and returns.
- **How it works:** flow, decisions, limits.
- **Invariants:** rules that cause bugs when broken. Check them before changing anything.
- **When changing:** places to touch for common changes.
- **Tests:** where they are and how to run them.

## Code conventions

- Code, comments, logs and docs are in English; text shown in Discord is written in Turkish and
  English (`Lang::pick`); the AI prompts are in Turkish.
- Errors mostly travel as `Result<_, String>`. Text shown to users contains no secrets; details go to the log.
- The platform key is a lowercase string (`twitter`, `reddit`, ...) from `builtin::platform_key`, used by
  settings, telemetry and logs.
- Platform modules only fetch data and return `BuiltinPost`. They know nothing about Discord, settings or
  layout.
- All network code defines a timeout, a response size limit and its error behavior.
- Tests use no network. Live tests have the `live_` prefix, are `#[ignore]` and run with `--ignored`.

Verification commands: [DEVELOPMENT.md](../DEVELOPMENT.md#tests).
