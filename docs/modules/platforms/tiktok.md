# TikTok

## Purpose

Extracts author, description, counts, date and media from TikTok videos and photo posts. The video plays on
the card remotely through fxTikTok.

## Files

`builtin/tiktok.rs`.

## Input and output

`tiktok::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

1. The post page's `__UNIVERSAL_DATA_FOR_REHYDRATION__` data is read (`item_from_html`): author, description,
   counts, date, photos, video size and cover.
2. The CDN addresses on the page work only with that request's `tt_chain_token` cookie, which Discord cannot
   send. The card uses `https://tnktok.com/generate/video/<id>` (fxTikTok), which returns a 302 to a signed
   MP4. The bot does not download or upload the video.
3. If tnktok.com is down the video does not play; there is no file fallback.
4. If the page cannot be read an error is returned and the original message stays.

## Invariants

- The video address is always `FXTIKTOK_VIDEO` + the numeric post id.

## When changing

If TikTok's page structure changes update `item_from_html` and the `Item` types and test with fixture HTML.

## Tests

`cargo test --locked tiktok`.
