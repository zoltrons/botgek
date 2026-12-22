# Xbox

## Purpose

Turns Xbox game clips (`xbox.com/play/media/{id}`, with or without a language prefix) into a card with
gamertag, game and date, and plays the video from its direct MP4 address. Discord's own preview cannot play
the clip because the page has no `og:video`.

## Files

`builtin/xbox.rs`.

## Input and output

`xbox::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: generic card with a single
`MediaKind::Video`.

## How it works

- Canonical address `https://www.xbox.com/play/media/{id}`. The page is requested directly as
  `/en-US/play/media/{id}` without a session, because an address without a language prefix costs an extra 307
  redirect.
- In `window.__PRELOADED_STATE__`, `xcloud.platform.xboxSocialClientReduxState` is a JSON **string**;
  `feed.linkPreviews[id].data.item` inside it is the clip.
- `originalContentUri` is a signed MP4 address (valid for about 45 min) used directly as media. The video is
  not downloaded; after the signature expires playback in old messages depends on Discord's media cache.
- If the first page request is slow a second one races with it and the first to succeed is used.
- If the clip is not found or the item is not a `GameClip` an error is returned (no generic preview fallback).

## Invariants

- The id is taken only from the canonical URL and must be alphanumeric.
- `http://` image addresses become `https://`; other schemes are dropped.

## When changing

If the path in the page state changes update `find_clip` and the `Clip` types together.

## Tests

`cargo test --locked xbox`; live: `cargo test xbox -- --ignored`.
