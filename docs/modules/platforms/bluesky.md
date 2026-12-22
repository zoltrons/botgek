# Bluesky

## Purpose

Turns Bluesky (AT Protocol) posts with their links, image/video embeds, quote and reply context into a
`BuiltinPost`.

## Files

`builtin/bluesky.rs`.

## Input and output

`bluesky::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

- Uses the public XRPC endpoints of the official AppView (`public.api.bsky.app/xrpc`). `getPostThread`
  resolves the handle itself, so no separate DID lookup is needed.
- The thread is limited: depth 2 (`THREAD_DEPTH`), parent height 1 (`THREAD_PARENT_HEIGHT`).
- Links in the text come from `facets` (`apply_link_facets`). Overlapping facets or multi-byte characters do
  not panic.
- Embeds: images (`images` and `gallery#view` `items`), video, external link card (`link_preview`), quote
  (`quote_from_embed_record`, `quote_from_post_view`), and records that are not posts (starter pack, feed,
  list: `graph_record_card`, shown as a link card).
- Video: the API offers only HLS (`.m3u8`), which Discord cannot play. The blob address of the original MP4 is
  built from the DID and CID in the playlist (`video_blob_url`, as xsky.app/FxBluesky do):
  `bsky.social/xrpc/com.atproto.sync.getBlob` redirects to the user's PDS and returns `video/mp4`.
- For a reply the parent post goes into `reply_to`, not the quote slot; the card draws it as thread context.
- Only a reply to the author's own post is marked `thread_lookup`; other posts are never edited later. After
  the card is sent `enrich` derives the position (`🧵 4/5`) from the `opThread` marks of
  `app.bsky.unspecced.getPostThreadV2`. If the request fails the mark stays on and the next share tries again.
- An adult content label (`has_adult_label`) sets `sensitive`.
- A repost gets the label `Repost • {user}`. If the parent of a reply is missing the footer keeps the label
  `Yanıt`.
- Without `replyCount` the replies returned in the thread are counted.
- `alt` texts of images and videos go to `Media::alt`.

## Invariants

- Only public endpoints without authentication are used.
- The quote chain has a single level.
- Facet handling respects UTF-8 boundaries.

## When changing

New embed type: `embed_to_parts` and `EmbedView`. New label rule: `has_adult_label`.

## Tests

`cargo test --locked bluesky`.
