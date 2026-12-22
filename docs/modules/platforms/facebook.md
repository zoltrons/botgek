# Facebook

## Purpose

Extracts text, view and reaction counts, cover and a playable video from Facebook post, video and reel links.
No session needed.

## Files

`builtin/facebook.rs`.

## Input and output

`facebook::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

Two public pages are read:

- **OpenGraph tags of the post page:** text (`og:description`), view and reaction counts (prefix of
  `og:title`, `2.7M views · 66K reactions | ...`, `split_title`), cover and page address (`og:url`,
  `page_slug`).
- **Embedded player** (`/plugins/video.php`), only for videos and reels: the page's display name and the
  direct MP4 address (`hd_src` / `sd_src`). The address is signed and expires, so the video is attached as a
  file when sending (`render::resolve_media`).

The post page is large (about 450 KB) and can be slow, so the shared client's timeout applies instead of the
generic preview's. A browser User-Agent gets the full application of over 2 MB; the bot therefore uses its
own. If the page is unreadable the generic preview is used (`preview::fetch`).

## Invariants

- A media address is used only after the `fbcdn` domain check.
- Text is markdown-escaped.
- The endpoints are undocumented. A parse error falls back to the preview instead of losing the card.

## When changing

If the form of `og:title` changes update `split_title` and its test.

## Tests

`cargo test --locked facebook`. `live_facebook_reel` is `#[ignore]`.
