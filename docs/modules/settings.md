# Settings and role policy

## Purpose

Defines the `settings.json` schema, resolves the global, server and channel layers into one effective setting,
validates and writes atomically. `policy.rs` decides the role filter.

## Files

| File | Content |
| --- | --- |
| `src/settings.rs` | `AppSettings`, `GuildSettings`, `GuildOverride`, `Overrides`, `Module`, `PerModule`, `EngineSettings`, `AiSettings`, `EmojiSettings`, `RoleFilterSettings`, resolution, loading and saving. |
| `src/policy.rs` | `allows(...)`: the single decision point of the role filter, used by conversions and AI chat. |
| `tests/fixtures/settings-resolution.json` | Resolution contract shared by Rust and the panel's JS. |

## Input and output

- Input: `settings.json`, `POST /api/settings` from the panel, MCP `settings_patch`.
- Output: `GuildSettings`, the effective settings resolved for one message.

## How it works

### Schema

`AppSettings` fields: `schema_version`, `modules`, `role_filters`, `ai`, `engine`, `guilds`.
`SETTINGS_SCHEMA_VERSION` is 3.

- `modules` (`PerModule<bool>`): one key per `Module` value (including `ai_chat`), all on by default. Unknown
  keys are skipped when reading, missing ones get the default.
- `role_filters` (`PerModule<RoleFilterSettings>`): `mode` (`disabled`, `blacklist` or `allowlist`) and at
  most 200 role ids per module.
- `engine` (`EngineSettings`) and `ai` (`AiSettings`): fields and limits in
  [CONFIGURATION.md](../CONFIGURATION.md).
- `guilds`: sparse overrides by server id. `GuildOverride` = flattened `Overrides` + `channels` (channel id →
  `Overrides`).

`x_alternative_source` is a `#[serde(skip)]` field: never written to the file, only derived at runtime by
`/dönüştür kaynak:vx`.

### Scope resolution

The single resolver is `AppSettings::layered(&[&Overrides])`: each section comes from the narrowest layer and
empty AI fields are filled from the parent scope. `get_guild_settings(guild)` returns only the server layer.
The entry point for a message is `AppSettings::get_message_settings(guild, channel, thread_parent)`:

1. Global settings.
2. The server override, if any.
3. The channel override, if any. A thread without its own takes its parent channel's.

There is no category scope. The same logic exists in `src/web/ui/app.js`; both are tested with the same
fixture and must not diverge.

### Validation and saving

- Loading, saving from the panel and MCP `settings_patch` use one `AppSettings::sanitize`, which clamps values
  (video MB, emoji form, id form) and drops empty records.
- `save_to` writes a randomly named temporary file, calls `fsync` and replaces the target atomically with
  `rename`. An invalid file is an error when loading; the bot does not start with broken settings.
- File path: `BOTGEK_SETTINGS_PATH`, otherwise the directory of the persistent database, otherwise
  `settings.json`.
- A file with `schema_version < 2` (including an empty `{}`) or the single `role_filter` field is not loaded:
  it is kept and startup stops. A schema 2 file is stamped as 3 and saved.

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
- Secrets (`ADMIN_TOKEN`, `INSTAGRAM_SESSIONID`) never go into `settings.json`.

## When changing

New platform module key: `Module` variant and `Module::ALL`, the `From<Platform>` mapping,
`builtin::platform_key`, the panel (`index.html`, `app.js`) and `tests/web-ui.test.cjs`.

New engine setting: `EngineSettings` field, `Default`, `sanitize`, panel field, fixture and
[CONFIGURATION.md](../CONFIGURATION.md).

## Tests

```sh
cargo test --locked settings
cargo test --locked policy
node --test tests/web-ui.test.cjs
```
