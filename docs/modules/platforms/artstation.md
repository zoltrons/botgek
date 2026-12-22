# ArtStation

## Purpose

Turns an ArtStation artwork into a card with title, description, artist, date, counts and all images.

## Files

`builtin/artstation.rs`.

## Input and output

- `artstation::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`
- Links: `artstation.com/artwork/{hash}`, `{user}.artstation.com/projects/{hash}`. Canonical form
  `https://www.artstation.com/artwork/{hash}`.

## How it works

- `/projects/{hash}.json` is blocked by Cloudflare (403 for the bot and for home IPs), so it is read through
  the datacat proxy in plain mode (`x-render: off`). The first complete JSON value inside the proxy's
  `Markdown Content:` wrapper is parsed and text after it ignored.
- Only items with `asset_type == "image"` are used (no covers or videos); more than 10 are paged by
  `pager.rs`.
- Images are not downloaded. `/large/` (1920 px) in the CDN address is replaced with `/4k/`, the largest
  public size. The CDN needs no referer.
- `adult_content` marks the artwork as sensitive.

## Invariants

- Only image addresses under `https://…artstation.com/` go into the card.
- The description is cleaned of HTML and markdown-escaped (`pixiv::comment_text`,
  `preview::escape_preview_markdown`).

## Tests

`cargo test --locked artstation`.
