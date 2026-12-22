# Pixiv

## Purpose

Turns Pixiv artworks into cards with title, description, tags, artist, date, counts and all pages.

## Files

`builtin/pixiv.rs`.

## Input and output

`pixiv::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

- Data comes from the web client's `/ajax/illust/{id}` and `/pages` endpoints without a session.
- All pages are used (more than 10 are paged by `pager.rs`) and at most 6 tags (`MAX_TAGS`). `comment_text`
  cleans the HTML of the description.
- R-18 artworks are marked `sensitive`.
- `i.pximg.net` returns 403 without Pixiv's `Referer`, which Discord's media proxy cannot send. The images are
  not downloaded: the `/pximg/` path of the datacat proxy fetches the file with that `Referer` and streams it,
  and the card embeds that link (`mirror`). The path serves only `i.pximg.net`. The public mirror `i.pixiv.re`
  took 15–25 s for uncached images, which left them broken in Discord.
- The endpoint is undocumented. If it cannot be read the generic OG preview is used (`preview::fetch`).

## Invariants

- Only `i.pximg.net` addresses are mirrored; a page with another address does not go into the card.
- The description is markdown-escaped (`preview::escape_preview_markdown`).

## When changing

If Pixiv's response envelope (`Envelope`, `unwrap`) changes keep the error message, so the preview fallback
still works.

## Tests

`cargo test --locked pixiv`. `live_pixiv_artwork` is `#[ignore]`.
