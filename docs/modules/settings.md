# Settings and role policy

## Purpose

Defines the settings schema, resolves the global, server and channel layers into one effective setting, validates
and saves it: bot-wide defaults in `settings.json`, server records in SQLite. `policy.rs` decides the role filter.

## Files

| File | Content |
| --- | --- |
| `src/settings.rs` | `AppSettings`, `GuildSettings`, `GuildOverride`, `Overrides`, `Module`, `PerModule`, `EngineSettings`, `AiSettings`, `EmojiSettings`, `RoleFilterSettings`, resolution, loading and saving. |
| `src/policy.rs` | `allows(...)`: the single decision point of the role filter, used by conversions and AI chat. |
| `src/locale.rs` | `Lang`, `resolve`: card language, translation target and AI permission of a message. |
| `src/commands/settings.rs` | The `/settings` screen and setup steps. |
| `tests/fixtures/settings-resolution.json` | Cases for scope resolution (`src/settings/tests.rs`). |

## Input and output

- Input: `settings.json`, the `guild_settings` table, `/settings`, MCP `settings_patch`.
- Output: `GuildSettings`, the effective settings resolved for one message.

## How it works

### Schema

`AppSettings` fields: `schema_version`, `modules`, `role_filters`, `ai`, `engine`, `ai_guilds`, `guilds`.
`SETTINGS_SCHEMA_VERSION` is 4. `settings.json` holds everything except `guilds`; each server record is a JSON row
in the SQLite table `guild_settings`.

- `modules` (`PerModule<bool>`): one key per `Module` value (including `ai_chat`), all on by default. Unknown
  keys are skipped when reading, missing ones get the default.
- `role_filters` (`PerModule<RoleFilterSettings>`): `mode` (`disabled`, `blacklist` or `allowlist`) and at
  most 200 role ids per module.
- `engine` (`EngineSettings`) and `ai` (`AiSettings`): fields and limits in
  [CONFIGURATION.md](../CONFIGURATION.md).
- `ai_guilds`: servers that may use the AI chat (bot-wide list, set through MCP).
- `guilds`: sparse overrides by server id. `GuildOverride` = flattened `Overrides` + `channels` (channel id →
  `Overrides`) + `language` (`tr`, `en` or unset).
- `engine.emojis` always comes from the global settings.

`x_alternative_source` is a `#[serde(skip)]` field: never written to the file, only derived at runtime by
`/convert source:vx`. `engine.lang` is skipped too: `locale::resolve` sets it per message.

### Scope resolution

The single resolver is `AppSettings::layered(&[&Overrides])`: each section comes from the narrowest layer and
empty AI fields are filled from the parent scope. `get_guild_settings(guild)` returns only the server layer.
The entry point for a message is `AppSettings::get_message_settings(guild, channel, thread_parent)`:

1. Global settings.
2. The server override, if any.
3. The channel override, if any. A thread without its own takes its parent channel's.

There is no category scope.

`locale::resolve` wraps this for a message or command: it turns `ai_chat` off outside `ai_guilds`, sets the card
language (sender's remembered locale, server `language`, Discord server locale, English) and replaces the
`auto` translation target with the server's language.

### Validation and saving

- Loading, `/settings` and MCP `settings_patch` use one `AppSettings::sanitize`, which clamps values (video MB,
  emoji form, id form, language codes) and drops empty records.
- One save path: `settings::commit`; `settings::update_guild` is its form for one server. Under a lock it compares
  the expected revision, sanitizes, writes changed server rows to SQLite and the rest to the file, then replaces
  the settings in memory. It runs in an owned task, so it completes if the caller goes away.
- `save_to` writes a randomly named temporary file, calls `fsync` and replaces the target atomically with
  `rename`. A broken file or server record stops startup.
- File path: `BOTGEK_SETTINGS_PATH`, otherwise the directory of the persistent database, otherwise
  `settings.json`.
- A file with `schema_version < 2` (including an empty `{}`) or the single `role_filter` field is not loaded:
  it is kept and startup stops. Server records of a schema 2 or 3 file are moved to the database; the old file
  stays as `settings.json.schema3.bak`, and a record already in the database wins.

### Role policy

`policy::allows` and `RoleFilterSettings::allows_role_ids`:

- A disabled filter allows everyone.
- Allowlist: only the listed roles. An empty allowlist grants nobody access.
- Blacklist: anyone with a listed role is denied.
- If the role lookup fails an active filter denies access (fail closed).
- `sanitize` turns role ids into numbers, drops zero and invalid ones, sorts and deduplicates.
- If the caller has no member roles, `policy::allows` asks the server for the member. In a DM the role list is
  empty.

### Emoji settings

`EmojiSettings` holds the custom emojis of the card. An invalid value falls back to Unicode; a bare name (such
as `verified`) maps to the bot's own emoji. The defaults are constants in the source.

## Invariants

- Read effective settings only through `get_guild_settings` / `get_message_settings`. Code that looks at the
  global `engine` directly ignores server and channel overrides.
- If `schema_version` changes add a loading test.
- An uncertain state in the role filter denies access.
- Secrets (`MCP_TOKEN`, `INSTAGRAM_SESSIONID`) never go into `settings.json`.

## When changing

New platform module key: `Module` variant and `Module::ALL`, the `From<Platform>` mapping,
`builtin::platform_key` and `Module::label`. `/settings` lists `Module::ALL`; a select menu holds at most 25
options.

New engine setting: `EngineSettings` field, `Default`, `sanitize`, a control in `commands/settings.rs` if admins may change it, and
[CONFIGURATION.md](../CONFIGURATION.md).

## Tests

```sh
cargo test --locked settings
cargo test --locked policy
cargo test --locked locale
```
