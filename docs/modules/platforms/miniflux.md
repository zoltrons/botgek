# Miniflux

Articles of at least 200 words show approximate reading time at 200 words per minute.

## Purpose

Turns share links `{http|https}://{host}[/sub/folder]/share/{40 hex}` into article cards. The page has no
OpenGraph tags, so Discord's own preview is empty.

## Files

`builtin/miniflux.rs`; the button handler is `edit_card_component` in `commands/mod.rs`.

## How it works

- The host must be `miniflux.{domain}.{tld}` or the path must have a folder named `miniflux`; http and
  subfolders work.
- The page is fetched with `safe_http`; title, source, author, first image and `entry-content` are read. The
  page's date has no timezone and is converted with `MINIFLUX_UTC_OFFSET` (default `+03:00`).
- Text up to 1000 characters (`PREVIEW_CHARS`) is shown in full with only the "Open article" button.
- A longer article that fits on one page has its rest in the collapsible "Show more". Beyond that
  "Read more" switches the message in place to pages of 3500 characters (`PAGE_CHARS`), split at a
  paragraph/line/space: `◀ n/N ▶ Daralt`. `less` returns to the summary. Body and button row are found by
  their fixed `id`s (7401, 7402); a spoiler wrapper is kept.
- `html_to_text` converts the article to Discord markdown: headings, bold/italics/code/links/lists are kept,
  `blockquote` and embedded content (iframe, video, audio) become `>` quotes (nested ones flattened), `pre` a
  code block; images and scripts are dropped. Only http(s) links are used.

## Invariants

- The `custom_id` base is `host[:port][/sub/folder]` for https and `http://...` for http; old ids with a bare
  host resolve as https.
- If the `custom_id` would exceed 100 characters there are no page buttons and only the first page is shown.
- Host and code are validated again on every click.

## Tests

`cargo test --locked miniflux`.
