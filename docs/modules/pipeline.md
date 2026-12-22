# Conversion pipeline (`converters/builtin`)

## Purpose

Takes a `ParsedPost`, fetches data from the platform module, prepares the media, builds the Components V2 card
and sends it to Discord. Logic shared by all platforms lives here.

## Files

| File | Content |
| --- | --- |
| `builtin/mod.rs` | `fetch`, `handle`, shared HTTP helpers, constants, card recognition, `regenerate`. |
| `builtin/model.rs` | Data types shared by the platforms. No I/O, settings or Discord client. |
| `builtin/cache.rs` | Post cache and failure cache. |
| `builtin/coordination.rs` | Single-flight lock per key. |
| `builtin/webhook.rs` | Impersonation webhook: target channel, find/create, cache, send. |
| `builtin/transport.rs` | Discord transport: bounded responses, route and global waits, no blind POST retry. |
| `builtin/raw.rs` | Raw Discord REST: channel message, webhook, interaction response, multipart body. |

## Input and output

- `fetch(client, &ParsedPost, &EngineSettings, &Config) -> Result<Arc<BuiltinPost>, String>`
- `handle(...) -> HandleResult`: `Sent`, `Failed` (the original stays), `Busy` (no capacity) or `Ambiguous`
  (unknown outcome, not retried).

## How it works

### Data model (`model.rs`)

`BuiltinPost` is platform-independent: author, title, text, time, `Stats`, `Media` list, quote, reply context
(`reply_to`), community note, language and translation, `source_spoiler`, `sensitive`, `extra_label`,
`link_preview` and `custom_card` (ready-made components: Spotify, Twitch, Kick, Letterboxd, Miniflux, Steam,
shops).

`Media` is an `Image`, `Video` or `Gif`. Reddit's score is in `likes`. `source_spoiler` is a spoiler set by
the source and is never opened automatically, not even in an NSFW channel.

### `fetch`

1. Key `post_cache_key(parsed, engine)`: includes source, translation, quote and video budget.
2. `coordination::lock(key)` merges concurrent requests for the same key.
3. A hit in `cache::get` makes no network request (`CACHE_HITS`).
4. `cache::recent_failure` returns the same error if the key failed within the last 30 s.
5. The platform's `fetch` runs.
6. A failure goes into the failure cache, a success into the post cache (600 s, Letterboxd and Spotify 3600 s,
   512 entries). X keeps an incomplete result (missing translation or fallback source) out of the cache
   (`Fetched::cacheable`).

NSFW and spoiler decisions are not cached: the same post can look different in different channels. The `Arc`
is never modified; visibility is applied on every send.

### `handle`

1. The impersonation identity (webhook) and the channel's NSFW state are resolved **in parallel** with
   fetching. The avatar is the server member's, otherwise the global one; animated avatars are kept.
2. The data arrives. Media plan (`render::plan_media`) and downloads run within a budget
   (`render::resolve_media`).
3. `v2::build_payload` builds the body.
4. Sending: with impersonation a webhook under the user's name and avatar, otherwise a channel message, for
   interactions the interaction response (`InteractionDelivery`; with `fallback_only` only after a 403 from
   the channel). A stale webhook token is refreshed once.
5. The card is recorded in `store` at once. When all links of the message are done, `settle_original()` deletes
   the original if `DELETE_ORIGINAL` and `engine.delete_original` are on and REST confirms that it is unedited
   and has no attachments or stickers. Otherwise the cards are mapped to it and its link preview is hidden. If a
   link got no card, the original stays untouched.
6. Enrichment (`spawn_enrichment`): extra data off the critical path (thread position, replied-to X post, late
   translation, Reddit link title, Steam price history) is fetched after the card is sent and the card edited
   in place, the way it was sent (`SentVia`). The cached post is replaced by the completed one. A card is
   edited only if something visible changed (`card_changed`), and never if it has files (the edit would upload
   them again). An error leaves the card intact. Apps → Refresh (`regenerate`) waits for enrichment, at most 12
   s (`REFRESH_ENRICH_BUDGET`).
7. For Twitch and Kick the remote video becomes a permanent file (`keep_video`): one video at a time, at most
   2 attempts; the upload uses its own route and does not hold up the channel's next cards. A refresh that
   cannot download the video leaves a card with a file unchanged (`loses_video`).

The original message is never deleted **before** sending: that left a "ghost message" on the sender's client.
For the same reason deletion waits until the message is 1.2 s old (`DELETE_MIN_AGE`).

### Constants

| Constant | Value | Meaning |
| --- | --- | --- |
| `LATENCY_TARGET` | 1 s | Card target |
| `FETCH_FIRST_DATA_BUDGET` | 3 s | Give up without any data |
| `REQUEST_TIMEOUT` | 6 s | Generic upstream request |
| `MEDIA_TIMEOUT` | 12 s | Media download request |
| `DATACAT_TIMEOUT` | 20 s | Page through the datacat proxy |
| `MAX_BODY_BYTES` | 2 MiB | Limit for text and JSON responses |

### Transport (`transport.rs`, `raw.rs`)

- Response bodies are bounded; at most 600 bytes of an error body reach the log.
- Route and global 429 waits apply. The wait given by the server is **never shortened**; non-finite values are
  rejected.
- Error classes: `Rejected(status)`, `RateLimited`, `Ambiguous`, `InvalidPayload`, `Unavailable`.
  `safe_fallback` is `true` only for a definite rejection or invalid payload. `Ambiguous` (a POST without a
  response) is not retried, because it could create a duplicate message.
- `expired_webhook` is true for 401 and 404 and triggers a webhook refresh.
- Serenity's builders cannot produce Components V2, so the body is built with `serde_json`. For files the
  `multipart/form-data` body is built by hand, with escaped file names and a unique boundary.

### Card recognition

`is_bot_output(msg, bot_id)` is the only bot output rule of the AI trigger: a bot message without text, a
command response, a message with components, or a card in the `store` record. Unregistered webhook messages
are not output.

## Invariants

- The original message is deleted only after a successful send. An unknown outcome is not retried.
- A 429 wait is never shortened.
- When capacity is exhausted the original message stays.
- A shared `Arc<BuiltinPost>` is never modified; visibility is computed on every send.
- A platform module returns `BuiltinPost` and knows nothing else.
- Error texts carry no secrets to users or logs.

## When changing

- New platform: the invariants in [converters.md](converters.md), the `fetch` dispatch and a new document
  under [platforms/](platforms/).
- Anything that changes the fetched data must go into `post_cache_key`, or different settings share a card.
- New budget constant: update the table above and the one in [ARCHITECTURE.md](../ARCHITECTURE.md).

## Tests

```sh
cargo test --locked builtin
cargo test --locked transport
cargo test --locked raw
```
