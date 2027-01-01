# Rendering: media plan, card layout, downloads

## Purpose

Turns a `BuiltinPost` into the Components V2 body and the attachments for Discord. The only exception is the
shop product card fallback for spoilers, long notes and existing classic embeds
([shop.md](platforms/shop.md)).

## Files

| File | Content |
| --- | --- |
| `builtin/render.rs` | `RenderOptions`, `plan_media`, `resolve_media`, visibility (`apply_visibility`), number formatting, markdown escaping. |
| `builtin/v2.rs` | `V2Card` and the component tree of the card. |
| `builtin/components.rs` | Components V2 type codes and shared parts. |
| `builtin/pager.rs` | ◀ ▶ gallery pages and "Read more" / "See full post" text pages. |
| `builtin/media.rs` | Media downloads, file name and MIME, Discord file limit, `is_twimg_mp4`. |

## Input and output

- `RenderOptions::from_engine(engine, platform_key)`
- `plan_media(post, options) -> MediaPlan`, `resolve_media(...) -> ResolvedMedia`
- `v2::build_payload` returns the Components V2 JSON.

## How it works

### Media plan

`plan_media` keeps the first video, limits images to `max_images` and plans GIFs apart from videos. If the
post has no media the quote's are used; without any media the link preview image is planned.

By default nothing is downloaded: images, GIFs and videos are shown from their remote links (`direct_media`).
Downloads happen only for Reddit, Spotify and Facebook videos (`video_requires_download`). Twitch and Kick
clips are sent with the remote address first and the file is added later (`keeps_video`).

Cards share a memory budget of 100 MiB (`MEDIA_BUDGET_MIB`); without room a card falls back to the remote link
instead of waiting. The same happens when the time budget runs out (or no video is shown, depending on the
platform). Downloaded files are linked to the gallery as `attachment://name`; spoiler files get the `SPOILER_`
prefix and the reference must match.

Discord's limit is per file: 20 MiB by default (`media::DISCORD_FILE_LIMIT`), 50 at boost level 2 and 100 MiB
at level 3 (`guild_file_limit`). For an interaction response Discord's `attachment_size_limit` applies.
`max_video_mb` cannot exceed it.

### Visibility

`apply_visibility` combines sensitive content, source spoiler, manual `||...||` and the channel's NSFW state:

- Sensitive content is a spoiler by default and open only in an NSFW channel if the setting allows it.
- A source spoiler (`source_spoiler`) and a manual spoiler stay hidden in NSFW channels too.
- It applies to quotes as well. A quote folded into a spoiler loses its `> ` prefixes, because Discord draws
  no block quote inside `||...||`.

### Card layout (`v2.rs`)

The user's note goes **outside** the card, on top, as a `Text Display` (the V2 flag forbids `content`). For a
reply, a compact top `Container` (`reply_parent_card`) sits right above the main card: small gray `-#` lines
(`Continues a thread · [previous post ↗]` for the author's own thread, otherwise `**Name** @user · [post ↗]`),
followed by at most 3 lines / 220 characters of the parent's text and a `size: 4` thumbnail if the parent has
media (omitted on a hidden card). Inside the main card, in order:

1. Author line: bold name, regular username (`**Name** ✓ [@user](profile)`). For a reply to someone else,
   `-# Replying to [@user](parent)` (`reply_signature`) sits right below the author line. A name equal to the
   username is written once. An OG-only post has no author line. Reddit's top line is small and gray: `-#
   **[r/sub](subreddit)** • flair • Posted by u/user`.
2. Post text. A Reddit title is `### Title` (bold when hidden). The first `REDDIT_PREVIEW_CHARS` (600)
   characters of a Reddit body are visible and the rest sits in the collapsible "Show more"; beyond
   `REDDIT_BODY_LIMIT` (2500), or the remaining text budget, a "Read more" button opens the pages. In
   plain-text sources a line-start `>`, `#`, `-#` is escaped (`escape_block_markers`).
   X reserves space for the user's note and other components before shortening the body. Shortened
   posts and reply context open privately via `rtext:`. Polls display the source's results.
3. The post's own media gallery, **above** the quote. Mixed X galleries preserve the source order.
4. Divider and quote block: `> **Name** ✓ [@user](quote link) · <t:…:R>` and at most `QUOTE_LINES` (6) lines
   without blanks. A shortened quoted tweet is followed by a small line with a "See full post" button on the
   right (`quote_more`), which opens the whole text and all media privately (`rtext:`). If the post has no media, a single image of the quote becomes a thumbnail beside it; videos
   and several images go into the gallery below. If the post has media, the quote's first media is a thumbnail
   (cover for a video) with a dimmed label (`Video · 1:34`, `GIF`, `4 medya`). The quote's community note
   comes after it, then a small gap without a line. X community notes start collapsed. Quotes stay visible.
   A short quote with media relegated to a thumbnail also gets a private media button.
5. Metrics line (`-#`): replies, reposts, likes, views and available X bookmarks. On Reddit `N upvotes`.
6. Footer: platform emoji, label, relative time, `[Link]`. On a card with a quote the post's time moves to the
   author line (`time_beside_author`).
   A visible X card can include a contextual link menu at the bottom of the container when the message has room.

The platform's alt text (`Media::alt`) becomes the gallery item's `description` (at most 1024 characters),
except on hidden cards.

Limits: `TEXT_DISPLAY_LIMIT` and `CUMULATIVE_TEXT_LIMIT` 4000, `MEDIA_GALLERY_LIMIT` 10, 40 components per
message, of which the card uses at most `MAX_CONTAINER_CHILDREN` (30) at the top level. If the total is
exceeded the card's texts shrink first. A user note up to `NOTE_SAFE_LIMIT` (3000) is never cut; with a longer
one the original message is not deleted (`note_fits`).

If a `custom_card` is present its components replace the generic layout. Custom emojis come from
`EmojiSettings` ([settings.md](settings.md)).

## Invariants

- The total text limit covers the whole card. Check that `enforce_cumulative_text_limit` does not cut a new
  text component.
- User and platform text goes through `escape_markdown`; never put raw text into a component.
- Component type numbers are written only in `components.rs`.
- The name of a spoiler attachment and its gallery reference must match.

## When changing

- New metric or footer field: `metrics_line` / `meta_line` and a `RenderOptions` flag from `EngineSettings`.
- Platform-specific layout: first check whether the generic one is enough. If not, let the platform module
  produce a `CustomCard`; a special branch in `v2.rs` is the last resort.

## Tests

`cargo test --locked render`, `cargo test --locked v2`, `cargo test --locked media`.

Non-X, non-Reddit posts can show a small HTTPS avatar and fold long captions. Hidden posts keep one spoiler block and omit the avatar thumbnail.
