# Configuration

Botgek has two layers of configuration:

- **Environment variables (`.env`)**: tokens, ports and secrets.
- **`settings.json`**: modules, role filters, AI persona and engine settings, managed in the panel.

Never add a real `.env` file or secrets to Git. `.env.example` in the repository is only a template.

## Environment variables

| Variable | Default | Description |
| --- | --- | --- |
| `DISCORD_TOKEN` | — (**required**) | Discord bot token. |
| `ADMIN_TOKEN` | empty | Admin panel secret. **32–512 characters** without leading/trailing whitespace. If empty the panel stays closed; the bot runs. |
| `MCP_TOKEN` | empty | Bearer token of the `/mcp` MCP server. **32–512 characters**, different from `ADMIN_TOKEN`. If empty or invalid the endpoint is closed (503); panel and bot run. |
| `WEB_PORT` | `3000` | HTTP port of the panel. An invalid value falls back to `3000` with a warning. |
| `WEB_BIND` | `127.0.0.1` | Address the panel binds to. In Docker it is `0.0.0.0` inside the container and the port is published only on the host's loopback. |
| `WEB_TRUSTED_PROXIES` | unset | Comma-separated reverse proxy addresses (e.g. `172.17.0.1` in Docker). If set, the login limit uses `X-Forwarded-For` only on connections from these addresses. If unset, the header of any local/private connection is trusted; a client on the local network could then forge it to bypass the limit. |
| `WEB_SECURE_COOKIE` | `false` | Set to `true` behind an HTTPS reverse proxy; adds `Secure` to the session cookie. |
| `GROQ_API_KEY` | empty | Text chat and web search (Groq). AI is off if this and `GEMINI_API_KEY` are both empty; any other value counts as a real key (placeholder text causes a 401). |
| `GEMINI_API_KEY` | empty | Image reading, and fallback when Groq fails (Gemini). Enables AI on its own too, but without web search. |
| `DELETE_ORIGINAL` | `true` | Deletes the original message after a successful conversion; a message with an attachment or sticker is never deleted. Needs **Manage Messages**. This is the bot-wide master switch: with `false` nothing is deleted anywhere; with `true` the panel's `engine.delete_original` can turn deletion off per server or channel. |
| `FXTUMBLR_DOMAIN` | `tpmblr.com` | fxtumblr-compatible Tumblr render service. If empty the public OG fallback is used. |
| `MINIFLUX_UTC_OFFSET` | `+03:00` | Timezone of the Miniflux account (`+03:00`, `-05:30`, `3`). The share page's timestamp has no timezone, so the card date is converted to UTC with this offset. An invalid value falls back to the default with a warning. |
| `INSTAGRAM_SESSIONID` | empty | Instagram session cookie. Needed for Reels videos to play on the card. A secret: never written to `settings.json` or the panel. |
| `DEV_GUILD_ID` | unset | If set, slash commands are registered only in this server instead of globally and appear at once. The global registration is untouched; server commands have no user install/DM contexts. Use it only for a development bot. |
| `OWNER_ID` | unset | Discord user id of the bot owner. This user can refresh any card with Apps → Yenile; others only the cards they shared. Gets a DM when the Instagram cookie is rejected or the AI key/model is invalid (the same notice once per 6 hours). |
| `REDDIT_CLIENT_ID` | embedded public id | Reddit `installed_client` OAuth id. Not a secret; normally no need to change it. |
| `BOTGEK_DB_PATH` | `botgek.db` | SQLite file for the card records. In Docker `/app/data/botgek.db`. |
| `BOTGEK_SETTINGS_PATH` | derived | Settings file. If empty: `settings.json` in the directory of `BOTGEK_DB_PATH` if that has one, otherwise in the working directory. |
| `BOTGEK_SETTINGS_SEED` | empty | First import source, read once and only if the target settings file does not exist. |
| `RUST_LOG` | `botgek=info,serenity=warn` | Log filter. `botgek=debug,serenity=warn` for detailed latency logs. |
| `BOTGEK_DATA_VOLUME` | `botgek_botgek-data` | Docker Compose only: name of the persistent volume. |
| `BOTGEK_VERSION` / `BOTGEK_SHA` | empty | Build arguments that embed the version details in a source image build. |

### Discord Developer Portal

- **Bot → Privileged Gateway Intents → Message Content Intent** must be enabled.
- Required permissions: **Send Messages**, **Send Messages in Threads**, **Embed Links**, **Attach Files**,
  **Read Message History**.
- **Manage Messages** to delete original messages; **Manage Webhooks** to send under the user's name
  (impersonation).
- Slash and message commands need the `applications.commands` scope in the invite link.

## Settings file (`settings.json`)

The `settings.json` in the repository can serve as the seed on first start. The panel saves through a
temporary file in the same directory, a flush and an atomic replacement.

### Schema (version 3)

```jsonc
{
  "schema_version": 3,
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
    "translation_target": "tr",
    "impersonate_user": true,
    "impersonate_skip_replies": true,
    "delete_original": true,
    "emojis": { "verified": "<:verified:…>", "…": "…" }
  },
  "guilds": {
    "<server-id>": {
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
| `role_filters.*.mode` | `disabled`, `blacklist`, `allowlist` | An empty `allowlist` grants nobody access. If the role lookup fails, an active filter denies. |
| `role_filters.*.roles` | at most 200 Discord role ids | Invalid ids are dropped. |
| `engine.max_video_mb` | `1..=100` (default 100) | Video size limit for a card. Cannot exceed the server's Discord limit (default 20, boost level 2: 50, level 3: 100 MiB). |
| `engine.sensitive_mode` | `hide_always`, `allow_in_nsfw` | Source spoilers and content marked by hand always stay hidden. |
| `engine.auto_translate` | `true` / `false` | Translates X posts into the target language with X's own translation. |
| `engine.translation_target` | `tr`, `en`, `de` or a BCP-47 code | Target language. |
| `engine.emojis.*` | `<:name:id>` | An empty field uses the Unicode default. |
| `engine.impersonate_user` | `true` / `false` | Sends the card through a webhook with the sharer's name and avatar. Needs **Manage Webhooks**. |
| `ai.model` | at most 128 characters | Groq model (default `openai/gpt-oss-120b`). Old OpenRouter names (`…:free`, `openrouter/free`) map to the default. The Gemini model is fixed. |
| `ai.system_prompt` | at most 4,000 characters | AI persona. |

### Broken files and migration

- A broken settings file **never starts the bot with the default access policy**. Fix the file or restore a
  good backup.
- Files older than schema 2 (including `{}` without `schema_version`) and the old single `role_filter` field are
  no longer read: startup stops and the file stays as it is. Upgrade by opening and saving it with an earlier
  version.
- A version 2 file is read as is and saved as version 3; pinned sections are kept.
- Removed keys (`modes`, `domains`, `fallback_to_proxy`, `twitter_source`, `max_images`) are ignored.

## Admin panel security

- `ADMIN_TOKEN` must be a high-entropy secret of 32–512 characters: `openssl rand -hex 32`.
- The token is sent only with the login request; it is never written to `localStorage`/`sessionStorage` and does
  not appear in API responses or logs.
- A session lasts **8 hours** (random id, `HttpOnly`, `SameSite=Strict` cookie). A restart ends all sessions.
- To rotate the token change `.env` and restart the bot.
- The application does not terminate TLS. For remote access use an **HTTPS reverse proxy** or an SSH tunnel and
  set `WEB_SECURE_COOKIE=true`; do not expose the HTTP port to the internet.

The same address publishes an MCP endpoint at `/mcp`, protected by its own `MCP_TOKEN`: [MCP.md](MCP.md). The
login limit and other details are in [modules/web.md](modules/web.md).

## Persistence and backups

- Use a **directory or volume** instead of a single-file bind mount, because `settings.json` is replaced
  atomically.
- Card–sharer records are kept in SQLite (WAL), limited to 200,000 entries. If SQLite cannot be opened the bot
  does not start.
- Backup, updates and volume migration: [OPERATIONS.md](OPERATIONS.md#backup-and-restore).
