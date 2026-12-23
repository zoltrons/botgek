# Store (SQLite)

## Purpose

Persistently records which user shared which message for every card. This gives the Apps → Delete permission and
keeps replies to cards from triggering the AI chat. It also holds the server settings, user languages, Letterboxd follows and avatar share counters.

## Files

`src/store.rs`.

## How it works

```sql
cards (message_id INTEGER PRIMARY KEY, channel_id INTEGER, author_id INTEGER, created_at INTEGER,
       source_id INTEGER, source_url TEXT)   -- the source columns are added to old files on opening
letterboxd_follows (channel_id INTEGER, username TEXT, guild_id INTEGER, last_entry INTEGER,
                    PRIMARY KEY (channel_id, username))
avatar_shares (handle TEXT PRIMARY KEY, emoji TEXT, shares INTEGER, shared_at INTEGER, verified INTEGER)
guild_settings (guild_id INTEGER PRIMARY KEY, settings TEXT)   -- JSON, see settings.md
user_locales (user_id INTEGER PRIMARY KEY, locale TEXT)
ignored_users (user_id INTEGER PRIMARY KEY)
counters (name TEXT PRIMARY KEY, value INTEGER)
```

- `counters`: `links` is the total of converted links for the bot status (`presence.rs`). The `count_links`
  trigger adds one per new card record; pruning and deletion do not lower it.
- `ignored_users`: users who chose `/ignore-me`; they get no automatic cards in any server.
- `user_locales`: the Discord client language a user last used a command or button with. Not pruned.
- `forget_guild` removes a server's Letterboxd follows when the bot leaves it.
- `cards.source_url` is written for every card (Apps → Refresh reads the link from it). `source_id` is written
  only if the original message was kept, or afterwards if its deletion failed; edit/delete tracking finds the
  card through it.
- `letterboxd_follows`: an account followed by a channel and the id of the last diary entry sent there.
  `set_letterboxd_last_entry` only moves forward; if it cannot write it returns `false` and the feed keeps the
  entry in memory so the post does not repeat. Not pruned.
- `avatar_shares`: card shares per X account, the name of its current avatar emoji and whether the account is
  verified (`NULL` = unknown; a row with 0 shares holds only this mark). The emojis of the 100
  most shared accounts are never deleted (`pinned_avatar_emojis`); each read prunes the table to 10,000
  accounts.
- File path `BOTGEK_DB_PATH`, otherwise `botgek.db`; in Docker `/app/data/botgek.db`. SQLite runs in WAL mode.
- Records are limited to `MAX_RECORDS` (200,000); every `PRUNE_EVERY` (512) writes the oldest beyond it are
  deleted.
- The `Db` methods are synchronous. Async code calls them through `store::blocking`, which uses a semaphore
  with one permit and `spawn_blocking`, so SQLite work runs in sequence.
- If the file cannot be opened `init` returns the error and startup stops. Tests use `:memory:`.

`query_readonly(sql, limit)` serves MCP `db_query`: a single `SELECT` or `WITH`, at most 200 rows, 2 s
timeout. Write statements are rejected.

## Invariants

- A record is written only after the card was sent successfully, never after an unknown outcome.
- Store access must not block the main flow: use `blocking` or wrappers such as `builtin::remember_author`.
- The tables contain no message content. Do not store personal data in new columns.

## When changing

The schema is created with `CREATE TABLE IF NOT EXISTS` in `connect`. If existing files need a migration, add
an `ALTER TABLE` step and test it with an old file.

## Tests

`cargo test --locked store`.
