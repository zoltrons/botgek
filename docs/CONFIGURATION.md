# Configuration

Botgek has two layers of configuration:

- **Environment variables (`.env`)**: tokens, ports and secrets.
- **Settings**: modules, role filters, AI persona and engine settings. Bot-wide defaults live in `settings.json`,
  the settings of each server in the SQLite database. Administrators change them in Discord with `/settings`, the
  operator with the MCP `settings_patch` tool.

Never add a real `.env` file or secrets to Git. `.env.example` in the repository is only a template.

## Environment variables

| Variable | Default | Description |
| --- | --- | --- |
| `DISCORD_TOKEN` | — (**required**) | Discord bot token. |
| `MCP_TOKEN` | empty | Bearer token of the `/mcp` MCP server. **32–512 characters** without leading/trailing whitespace. If empty or invalid the endpoint is closed (503); the bot runs. |
| `WEB_PORT` | `3000` | Port of the internal HTTP server (health endpoints and MCP). An invalid value falls back to `3000` with a warning. |
| `WEB_BIND` | `127.0.0.1` | Address the HTTP server binds to. In Docker it is `0.0.0.0` inside the container and the port is published only on the host's loopback. An invalid value disables the server. |
| `GROQ_API_KEY` | empty | Text chat and web search (Groq). AI is off if this and `GEMINI_API_KEY` are both empty; any other value counts as a real key (placeholder text causes a 401). |
| `GEMINI_API_KEY` | empty | Image reading, and fallback when Groq fails (Gemini). Enables AI on its own too, but without web search. |
| `DELETE_ORIGINAL` | `true` | Deletes the original message after a successful conversion; a message with an attachment or sticker is never deleted. Needs **Manage Messages**. This is the bot-wide master switch: with `false` nothing is deleted anywhere; with `true` `engine.delete_original` can turn deletion off per server or channel. |
| `FXTUMBLR_DOMAIN` | `tpmblr.com` | fxtumblr-compatible Tumblr render service. If empty the public OG fallback is used. |
| `MINIFLUX_UTC_OFFSET` | `+03:00` | Timezone of the Miniflux account (`+03:00`, `-05:30`, `3`). The share page's timestamp has no timezone, so the card date is converted to UTC with this offset. An invalid value falls back to the default with a warning. |
| `INSTAGRAM_SESSIONID` | empty | Instagram session cookie. Needed for Reels videos to play on the card. A secret: never written to the settings. |
| `X_AUTH_TOKEN` | empty | `auth_token` cookie of an X account (use a spare one), only for Grok translations. Empty or refused: the translation comes from FxTwitter with an edit. A secret: never written to the settings. |
| `DEV_GUILD_ID` | unset | If set, slash commands are registered only in this server instead of globally and appear at once. The global registration is untouched; server commands have no user install/DM contexts. Use it only for a development bot. |
| `OWNER_ID` | unset | Discord user id of the bot owner. This user can refresh any card with Apps → Refresh; others only the cards they shared. Gets a DM when the Instagram cookie is rejected or the AI key/model is invalid (the same notice once per 6 hours). |
| `REDDIT_CLIENT_ID` | embedded public id | Reddit `installed_client` OAuth id. Not a secret; normally no need to change it. |
| `BOTGEK_DB_PATH` | `botgek.db` | SQLite file for card records, server settings, user languages and follows. In Docker `/app/data/botgek.db`. |
| `BOTGEK_SETTINGS_PATH` | derived | Settings file. If empty: `settings.json` in the directory of `BOTGEK_DB_PATH` if that has one, otherwise in the working directory. |
| `BOTGEK_SETTINGS_SEED` | empty | First import source, read once and only if the target settings file does not exist. |
| `RUST_LOG` | `botgek=info,serenity=warn` | Log filter. `botgek=debug,serenity=warn` for detailed latency logs. |
| `BOTGEK_DATA_VOLUME` | `botgek_botgek-data` | Docker Compose only: name of the persistent volume. |
| `BOTGEK_VERSION` / `BOTGEK_SHA` | empty | Build arguments that embed the version details in a source image build. |

### Discord Developer Portal

- **Bot → Privileged Gateway Intents → Message Content Intent** must be enabled.
- Permissions: **View Channel**, **Send Messages**, **Send Messages in Threads**, **Embed Links**,
  **Attach Files**, **Read Message History**.
- **Manage Messages** to delete original messages or hide their link preview; **Manage Webhooks** to send under
  the user's name (impersonation).
- Slash and message commands need the `applications.commands` scope in the invite link.

## Settings

The `settings.json` in the repository can serve as the seed on first start. It holds the bot-wide defaults. It is
saved through a temporary file in the same directory, a flush and an atomic replacement. The record of each server
is a JSON row in the SQLite table `guild_settings`. `/settings` and MCP `settings_patch` save through the same
path, and `settings_get` / `settings_patch` show both as one document with a `guilds` object.

### Schema (version 4)

```jsonc
{
  "schema_version": 4,
  "modules": { "twitter": true, "tiktok": true /* ... */ },
  "role_filters": {
    "twitter": { "mode": "disabled", "roles": [] }
  },
  "ai": {
    "model": "openai/gpt-oss-120b",
    "system_prompt": "…"
  },
  "engine": {
    "respond_to_bots": false,
    "sensitive_mode": "hide_always",
    "max_video_mb": 100,
    "show_metrics": true,
    "show_timestamp": true,
    "show_community_note": true,
    "show_quote": true,
    "auto_translate": true,
    "translation_target": "auto",
    "translation_skip": ["en"],
    "impersonate_user": true,
    "impersonate_skip_replies": true,
    "delete_original": true,
    "notify_sharer": true,
    "emojis": { "verified": "<:verified:…>", "…": "…" }
  },
  "ai_guilds": ["<server-id>"],
  // Not in settings.json: stored in the database, one row per server.
  "guilds": {
    "<server-id>": {
      "language": "tr",
      "modules": { /* … */ },
      "role_filters": { /* … */ },
      "ai": { /* … */ },
      "engine": { /* … */ },
      "channels": {
        "<channel-id>": { "modules": { /* … */ } }
      }
    }
  }
}
```

### Language

A card or reply is Turkish or English. For a user's card the order is: the Discord client language the bot last
saw from that user (only commands, buttons and menus carry it), then the server's `language`, then Discord's
language setting of the server, then English. Any language other than Turkish shows English.

### Scope resolution

1. The **global** default always applies.
2. A **server** record is sparse: it stores only the sections (`modules`, `role_filters`, `ai`, `engine`)
   changed on purpose in that server, and only those override global.
3. A **channel** record overrides the same sections for that channel only.
4. A **thread** inherits only its parent channel's settings. There is no category scope.

The granularity is the **section**: overriding a section pins all of its keys, without partial inheritance per
field. An override block is therefore always written in full; missing subkeys get the code default, not the
current global value.

### Important fields

| Field | Values / limit | Behavior |
| --- | --- | --- |
| `modules.*` | `true` / `false` | Platform and AI chat modules. |
| `ai_guilds` | server ids, global only | Servers that may use the AI chat, which runs on the operator's API keys. Set it with MCP `settings_patch`. There is no AI chat in DMs. |
| `guilds.<id>.language` | `tr`, `en`, unset | Server language. Unset follows Discord's language setting of the server. |
| `role_filters.*.mode` | `disabled`, `blacklist`, `allowlist` | An empty `allowlist` grants nobody access. If the role lookup fails, an active filter denies. |
| `role_filters.*.roles` | at most 200 Discord role ids | Invalid ids are dropped. |
| `engine.max_video_mb` | `1..=100` (default 100) | Video size limit for a card. Cannot exceed the server's Discord limit (default 20, boost level 2: 50, level 3: 100 MiB). |
| `engine.sensitive_mode` | `hide_always`, `allow_in_nsfw` | Source spoilers and content marked by hand always stay hidden. |
| `engine.auto_translate` | `true` / `false` | Translates X posts into the target language with X's own translation. |
| `engine.translation_target` | `auto` (default) or a language code | Target language. `auto` is the server's language. An invalid value becomes `auto`. |
| `engine.translation_skip` | language codes, default `["en"]`, at most 50 | Languages that are never translated. |
| `engine.emojis.*` | `<:name:id>` | Bot-wide only: server and channel records do not change them. An empty field uses the Unicode default. |
| `engine.impersonate_user` | `true` / `false` | Sends the card through a webhook with the sharer's name and avatar. Needs **Manage Webhooks**. |
| `ai.model` | at most 128 characters | Groq model (default `openai/gpt-oss-120b`). Old OpenRouter names (`…:free`, `openrouter/free`) map to the default. The Gemini model is fixed. |
| `ai.system_prompt` | at most 4,000 characters | AI persona. |

### Broken files and migration

- A broken settings file **never starts the bot with the default access policy**. Fix the file or restore a
  good backup. An unreadable server record in the database stops startup too.
- Files older than schema 2 (including `{}` without `schema_version`) and the old single `role_filter` field are
  no longer read: startup stops and the file stays as it is. Upgrade by opening and saving it with an earlier
  version.
- Server records in a schema 2 or 3 file are moved to the database on start. The old file is kept as
  `settings.json.schema3.bak` next to it, and the file is rewritten as schema 4 without them. A record already in
  the database wins.
- Removed keys (`modes`, `domains`, `fallback_to_proxy`, `twitter_source`, `max_images`) are ignored.

## HTTP server security

- The HTTP server publishes `/api/health`, `/api/ready` and `/mcp`. There is no web panel and no login.
- `/mcp` is protected by `MCP_TOKEN`: [MCP.md](MCP.md). Use a high-entropy secret: `openssl rand -hex 32`.
- To rotate the token change `.env` and restart the bot.
- The application does not terminate TLS. For remote access use an **HTTPS reverse proxy** or an SSH tunnel; do
  not expose the HTTP port to the internet.

## Persistence and backups

- Use a **directory or volume** instead of a single-file bind mount, because `settings.json` is replaced
  atomically.
- Card records, server settings, user languages and Letterboxd follows are kept in SQLite (WAL). Card records
  are limited to 200,000 entries. If SQLite cannot be opened the bot does not start.
- Backup, updates and volume migration: [OPERATIONS.md](OPERATIONS.md#backup-and-restore).
