# YouTube

## Purpose

Turns YouTube **community posts** into cards (channel, text, likes, images, shared video, poll) and **Shorts**
into video cards. Other video links are left to Discord's own player.

## Files

`builtin/youtube.rs`.

## Input and output

`youtube::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

### Community posts

- The post page is requested with `hl=en`. `backstagePostRenderer` is found in the `ytInitialData` embedded by
  the server (`initial_data`, `find`). No session needed.
- Channel name and handle, text with its links (`content_markdown`), full like count (`like_count`), images
  (at most 10, width 2048), shared video and poll options (`attachment`) go onto the card.
- YouTube gives only a relative date (`4 days ago`); the card's time is derived from it and approximate
  (`relative_time`).
- If the post cannot be read (members only, removed) the generic preview is used (`preview::fetch`).

### Shorts

- Title, channel, views, likes, date and duration come from `ytInitialPlayerResponse` on the `/watch?v=` page,
  the avatar from `ytInitialData` (`short_from_html`). YouTube sometimes redirects this request to the 2.3 MB
  `/shorts/` page: the body limit is therefore 4 MB and the avatar is looked up in two places.
- The video plays remotely from `https://xyyoutube.com/proxy/video/<id>?shorts=1` (ytfx, third party; 720p
  MP4). The bot does not download it and has no file fallback; if the service shuts down old cards stop
  playing.
- `prepare_short` requests one byte before the card is sent. Measured (2026-12): 6-10 s for a new video, 0.3 s
  afterwards, so the card of a new Short arrives late.
- If the service or page does not answer, or the video is longer than 3 minutes, there is no card and the
  original message stays.

## Invariants

- Text and links are escaped (`escape_run`).
- The time is always approximate; never assume an exact date.

## When changing

If YouTube's page structure changes update the paths in `initial_data` and `find` and the fixture.

## Tests

`cargo test --locked youtube`.
