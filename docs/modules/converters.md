# Converter entry: queue and parser

## Purpose

Finds the supported link in a message, decides who may convert it, where and with which settings, and puts the
job into a bounded queue.

## Files

| File | Content |
| --- | --- |
| `src/converters/parser.rs` | `Platform`, `ParsedPost`, `parse_message`: URL patterns and canonicalization. |
| `src/converters/mod.rs` | Queue (`enqueue_message`), interaction conversion (`convert_now`), `ConvertError`. |
| `src/converters/tracking.rs` | Edited/deleted source messages (see [handler.md](handler.md)). |

## Input and output

- `parse_message(raw_content) -> Option<ParsedPost>`
- `ParsedPost { platform, is_spoiler, user_comment, original_url }`

`original_url` is the canonical form (e.g. `https://x.com/user/status/123`). `user_comment` is the note the
user added to the link, shown as plain text above the card. `is_spoiler` is true if the link is inside
`||...||`.

## How it works

### Parsing

Every platform has `LazyLock<Regex>` patterns. `original_url` is unique and normalized and thus the source of
the cache key. `letterboxd_profile_user` extracts Letterboxd profile names.

### Automatic flow (`enqueue_message`)

Checked before queueing, so unauthorized jobs use no capacity:

1. Does the message contain a supported link?
2. Is the platform module on in the effective settings?
3. Does the role filter (`policy::allows`) permit it?

Then the job goes into the queue with `try_send`. Capacity `CONVERSION_QUEUE_CAPACITY` = 32. A full queue
returns `false`, the original message stays and the caller can go on to the AI flow (`OVERLOADS` increases).

A single consumer empties the queue. It takes a job only when a slot is free (`CONVERSION_WORKERS` = 8) and
runs each in its own `tokio::spawn` task, so a panic loses only that card. Without a free slot jobs wait in
the channel, which keeps the backpressure. Each job calls `builtin::handle`, which has its own limit of 16.
One server can hold at most 16 jobs, running and queued (`GUILD_JOBS`), so a link flood leaves room for others.

### Interaction flow (`convert_now`)

The automatic flow reads links with `parser::shared_links`: up to `MAX_LINKS` (4) per message, one card each, in
order. The rest of the text goes on the first card. Links in code, in `<...>` or after a `$` are left alone. A
link whose module is off or whose role rule fails stays in the text (`allowed_links`). Users on the
`/ignore-me` list get no automatic cards.

Differences from the automatic flow:

- Converts one link, also a marked one (`parser::parse_message`).

- Converts even if the platform module is off.
- X translation is on (`interaction_settings`); excluded languages are still not translated.
- There is no source message to delete: `delete_original` is off. Impersonation follows the server setting.
- `actor` is the user of the command: checked by the role filter and recorded as the card's sharer.
- At most 4 concurrent jobs, otherwise `ConvertError::Busy`.
- The result goes back to the caller, which updates the command response.

## Invariants

- A new `Platform` variant needs `display_name`, `builtin::platform_key`, the `builtin::fetch` dispatch, the
  `settings` module key. The compiler catches the first three.
- When the queue is full a job is rejected explicitly, never silently delayed.
- `parse_message` is pure and uses no network.

## When changing

New URL form: extend the platform's regex and test that the canonical URL is unchanged. Short links (e.g.
`spotify.link`, `boxd.it`) are recognized in the parser and resolved in the platform module.

## Tests

`cargo test --locked parser`, `cargo test --locked converters`.
