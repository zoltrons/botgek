# Handler

## Purpose

Receives the Discord gateway events: messages, edits, deletions and interactions. Queues link conversions and
triggers the AI chat. The card delete permission (`may_delete_card`, `can_manage_messages`) is decided here
and used by the Apps → Delete command.

## Files

`src/handler.rs`: the `Handler` struct and its serenity `EventHandler` implementation.

## Input and output

- Input: serenity events (`ready`, `message`, `message_update`, `message_delete`, `interaction_create`, `guild_create`, `guild_delete`, ...).
- Output: calls to `converters::enqueue_message`, AI replies, deleted card messages.

`Handler` carries the shared `AppSettings` (`Arc<RwLock<_>>`), `Config`, the shared `reqwest::Client` and
`Http`.

## How it works

### `message`

1. The bot's own messages, webhook messages and types other than `Regular`/`InlineReply` are skipped.
2. A message without `://`, bot mention or reply can trigger nothing; settings are not even resolved.
3. Effective settings come from `locale::resolve` (scopes, AI permission, card language).
4. If the author is a bot: with `respond_to_bots` on and `claim_bot_source` passed (the same message once per
   5 min) the conversion is queued. Impersonation is forced off and the AI never runs.
5. For a normal user: first `enqueue_message`, then `reply_with_ai` if the `ai_chat` module is on.

### AI trigger

The `ai_chat` module is off in DMs and in servers outside `ai_guilds`. Rules of `should_trigger_ai_chat`, in
order:

1. A reply to a bot output (card, embed, feed entry, command response) never triggers, even with a mention.
2. A reply to an AI chat reply of the bot triggers.
3. A message that is not a reply to the bot but mentions it triggers.
4. Nothing else triggers.

Cheap checks (role, empty prompt, free slot) run before the cooldown and budget are spent. Limits:

| Limit | Value |
| --- | --- |
| Cooldown per user | 3 s |
| Budget window | 10 s |
| Global requests per window | 20 |
| Requests per server and window | 5 |
| Concurrent AI requests in the process | 2 (`ai::has_capacity`) |

Before sending, `sanitize_mentions` neutralizes `@everyone`, `@here` and role mentions in model output with a
zero-width space. `ai_error_notice` turns provider errors into fixed texts without secrets.

### Card delete permission

Cards are deleted with the Apps → Delete message command (`commands::delete_card`); reactions are not used.
Allowed: the user who shared the card (from the `store` record) or a member who can manage messages in the
channel. Threads inherit permissions from their parent; `can_manage_messages` also looks in `guild.threads`.

### Replies and reactions to a card

- `notify_sharer`: a reply to a card notifies nobody, because the card belongs to a webhook or the bot. The bot
  answers the reply with `-# ↪ <@sharer>`. Not for the sharer's own reply, a silent message, a reply that already
  mentions them, a reply with its ping turned off, or with `engine.notify_sharer` off. The ping choice is known only
  for cards sent as the bot: Discord never lists a webhook in `mentions`, so a reply to a webhook card is always
  answered (`@silent` prevents it). Replies to this notice do not start the AI chat
  (`REPLY_NOTICE`). If the reply has a link, the notice waits for its conversion (`converters::replacement`) and
  answers the new card when the original was deleted. If the target is gone, no notice is sent.
- `reaction_add`: the sharer deletes their card with a ❌ reaction (intent `GUILD_MESSAGE_REACTIONS`).

### `message_update` and `message_delete`

A card knows its source through `source_id` in the `store` record. The logic is in `converters/tracking.rs`:

- If the source is deleted (`message_delete`, `message_delete_bulk`) its cards are deleted too.
- For edits only real ones (`edited_timestamp` set and at most 60 s old) of messages from the last hour are handled. Nothing
  happens if the link is unchanged. Otherwise the old card is deleted and a new link is converted through the
  normal queue, with the message fetched through REST. AI chat is not triggered.
- An edit during a conversion waits until the job ends. Deletion has priority. An edit that does not match the
  current REST version is skipped. If the old card cannot be deleted, no new one is sent.
- The bot deletes a source only after verifying again that it is unedited and has no attachments or stickers.
  The card of a message deleted on purpose is kept. If the deletion fails the source mapping is recorded.

### `guild_create` and `guild_delete`

A real join (`is_new` and joined less than 10 minutes ago) posts the setup message
(`commands::settings::welcome`). Leaving a server (not an outage) deletes its settings record and Letterboxd
follows. Card records and user languages stay. A removal while the bot is offline is not noticed.

### `interaction_create`

Slash, message command, component and modal interactions go to `commands::handle`, see
[commands.md](commands.md).

## Invariants

- A reply to bot output never triggers the AI chat; the only place for the rule is `builtin::is_bot_output`.
  The bot's only chat message is a plain-text AI reply: any message without text (V2 card, embed, attachment),
  any command response and any message with components is output, and impersonated cards are recognized from
  the persistent record. New message types are mostly covered by this; only a plain-text output without
  components that is not a command response must be written to the card record, or it would count as an AI
  reply.
- Reply references are built with `soft_reply`: if the target message was deleted Discord sends a normal
  message instead of rejecting the request. The `notify_sharer` notice is the exception: without its target it is
  not sent.
- A conversion from a bot source has no impersonation.
- The gateway client uses autosharding (`start_autosharded`).
- `discord_thread_parent` lets threads inherit their parent channel's settings. There is no category scope.

## When changing

- New gateway event: add it to the `EventHandler` implementation and extend the intents in `main.rs` if
  needed.
- When changing AI limits check them against the client limits in [ai.md](ai.md).
- Do not put expensive work into the first steps of the message flow; the early return for ordinary chat is a
  deliberate performance decision.

## Tests

`cargo test --locked handler`.
