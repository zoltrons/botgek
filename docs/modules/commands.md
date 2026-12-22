# Commands

## Purpose

Registers and handles slash commands and the right-click commands on messages and users.

## Files

| File | Content |
| --- | --- |
| `src/commands/mod.rs` | Definitions, registration, `/convert`, `/help`, **Apps → Convert / Refresh / Delete**, card buttons (`edit_card_component`). |
| `src/commands/explain.rs` | **Apps → Why no card**: names the rule that kept a message from being converted. |
| `src/commands/settings.rs` | `/settings`, the setup steps and the setup message. |
| `src/commands/hooks.rs` | Shared hooks: `pre_command`/`post_command` logs, panic catching, fixed error text. |
| `src/commands/gif.rs` | `/make-gif` and **Apps → Make GIF**. |
| `src/commands/steam.rs` | `/steam`, `/steamtop`, `/steamplayers` (see [platforms/steam.md](platforms/steam.md)). |
| `src/commands/letterboxd.rs` | `/letterboxd` (follow, unfollow, list) and `/whowatched` (see [platforms/letterboxd.md](platforms/letterboxd.md)). |
| `src/commands/fun.rs` | `/match`, **Apps → Our match**, `/duel`, `/guess-number`, `/8ball`, `/bomb`, `/reflex`, `/fortune`. |

## Command names

Base names are English; Discord shows the Turkish localization to Turkish clients. Docs use the English names.

| Command | Turkish |
| --- | --- |
| `/convert` (option `source`) | `/dönüştür` (`kaynak`) |
| `/settings` | `/ayarlar` |
| `/help` | `/yardım` |
| `/ignore-me` | `/beni-yoksay` |
| `/make-gif` | `/gif-yap` |
| `/steam`, `/steamtop` (option `game`) | `/steam`, `/steamtop` (`oyun`) |
| `/steamplayers` | `/steamoyuncu` |
| `/letterboxd follow`, `unfollow`, `list` (option `user`) | `/letterboxd takip`, `bırak`, `liste` (`kullanıcı`) |
| `/whowatched` | `/kimizledi` |
| `/match` (`person`, `second`) | `/uyum` (`kişi`, `ikinci`) |
| `/duel`, `/bomb` (`rival`) | `/düello`, `/bomba` (`rakip`) |
| `/guess-number` (`difficulty`) | `/sayı-tahmini` (`zorluk`) |
| `/8ball` (`question`) | `/8top` (`soru`) |
| `/reflex` | `/refleks` |
| `/fortune` | `/fal` |
| Apps → Convert, Refresh, Delete, Why no card | Dönüştür, Yenile, Sil, Neden kart yok |
| Apps → Make GIF, Our match | GIF yap, Uyumumuz |

## Input and output

Input: `CommandInteraction`, `ComponentInteraction` and modal interactions, routed by `handler`. Output: an
interaction response or its edit. Cards go through `converters::convert_now`.

## How it works

### Registration

`register(http, dev_guild)` runs in the background on `ready` and writes the definitions globally, or only to
`DEV_GUILD_ID` if set (visible at once, global registration untouched). The `everywhere` helper opens both
server and user install contexts so commands work everywhere, DMs included. `/settings` and the Letterboxd
commands are server only. `/settings` requires Administrator, `/letterboxd` Manage Server.

### Hooks and panic protection

`handle` wraps every command, component and modal interaction: `pre_command`, storing the user's Discord locale
(`locale::remember`), the handler in its own
`tokio::spawn` task, then `post_command`, which logs duration and result. If the task panics,
`telemetry::COMMAND_PANICS` increases and the user gets a hidden fixed notice (first response or follow-up).
The panic details go only to the log. Component/modal labels are the first part of the `custom_id`, so game
state does not reach the log.

### `/settings`

A Components V2 screen in an ephemeral message, with setup steps for language, modules, translation, roles and
messages. It edits the server or one channel, and can reset either. No state is kept in the bot: page, scope and
action are in the `custom_id` (prefix `cfg:`). Every click checks Administrator again and saves through
`settings::update_guild`. The AI chat module is listed only in `ai_guilds`. The screen warns about missing bot
permissions. On joining a server `welcome` posts a setup message to the system channel, or the first text channel
the bot can write in.

`/help` answers with a hidden usage text.

### `/convert` and the message command

- Discord does not pass the replied-to message to a slash interaction. There are therefore two entries: the
  `link` argument (a required option, which Discord's client selects automatically, so `/convert https://...`
  works without typing `link:`) and the right-click message command (target in `resolved.messages`).
- The conversion is **awaited** through `converters::convert_now` and works even if the platform module is
  off. Role filter and channel/thread engine settings apply. X translation is always on here; the target
  language comes from the settings.
- `source:` set to `vxTwitter (fallback)` fetches X data from vxTwitter.
- Impersonation follows the server setting. No message is deleted. If the message command leaves the original in
  place, the bot hides its link preview when it has Manage Messages.
- `ConvertError` is `Unsupported`, `RoleDenied`, `Busy` or `Failed`; the user sees a short fixed text without
  secrets.
- The response is deferred first: hidden in a server channel, where the card is a separate message, and public
  in a DM, where the card is the interaction response. If the bot cannot see or write to the channel
  (`app_permissions`, cached membership of a private thread) the card becomes the response as in a DM. If the
  channel still rejects it with 403 it goes into the hidden response (`fallback_only`).
- At most 4 concurrent interaction conversions (`INTERACTION_SLOTS`); beyond that the answer is "busy".

### Apps → Delete

The sharer (from the `store` record) or a member with Manage Messages can delete a card. A bot message without
a record (an AI reply) can be deleted only by a moderator; messages of others are rejected. Decided by
`handler::may_delete_card` / `can_manage_messages`. On success the record is removed too. Responses are
ephemeral.

### Apps → Refresh

- The sharer (same record as for deletion) can refresh their own card, the owner (`OWNER_ID`) any card.
  Everyone sees the command in the menu.
- `builtin::regenerate` takes the post link from `source_url` in the record; for old cards without it from
  `[Link](...)` in the footer. User note and spoiler state come from the card's raw JSON. The cache is skipped
  and the card edited **in the same message**, so sender and delete permission stay.
- An impersonated card is edited through the channel's current Botgek webhook. If the webhook that sent it is
  gone (401/404) the card is sent again with its old name and avatar, the record moves (`store::move_card`)
  and the old card is deleted (needs Manage Messages).
- Channel settings resolve as in the automatic flow (without the forced X translation of `/convert`).
- Uses the same slots as `/convert`. Refreshes of the same card run in sequence (`refresh:<message>` lock).

### `/make-gif`

The bot converts the videos or GIFs of an X post to animated WebP and uploads them
(`builtin/animated_webp.rs`; no external GIF service). The source is the highest-bitrate `video.twimg.com` MP4
(`twitter::gif_sources_for`); the resolution is kept, the frame rate drops to 15, WebP quality is 80. A video
over 10 seconds is rejected, not cut, first by the duration FxTwitter reports, otherwise by the frame times.

The target post is, in this order: the given `link`; without one the newest X link or bot card in the
channel's last 25 messages; for the message command the target message. On a bot card the link is in the
Components V2 text, which serenity does not keep, so the message is read through REST as raw JSON.

### Fun games (`fun.rs`)

- Interaction ids start with `fun:`; `handle_component` handles components and modals.
- Game state is in memory: at most 500 games per type, 15 minutes each. Lost on restart.
- Responses are raw JSON (`respond`), because serenity has no Components V2 types.
- The `/match` score is deterministic from the user ids, in either order. `/fortune` is fixed per person and day
  and changes at midnight Turkish time.
- `/duel` goes to the first to win two rounds. `/bomb` and `/duel` can be played against the bot.

## Invariants

- The name constants (`CONVERT_COMMAND`, `GIF_COMMAND`, ...) are used for registration and matching. Renaming
  one renames the command for users; update `command_payloads_match_discord_schema`.
- Conversion commands never delete a user message.
- Every card and reply has a Turkish and an English text (`Lang::pick`). The user of the command (`actor`) gets the
  card's delete permission.
- An interaction must be answered within 3 s: `defer` before long work.

## When changing

New slash command: add it to `definitions` and extend the dispatch. New game: command constant, definition,
handler and component id prefix in `fun.rs`.

## Tests

`cargo test --locked commands`.
