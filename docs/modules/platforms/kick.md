# Kick

## Purpose

Turns Kick clips into a card with title, broadcaster, category, views, duration and clipper, and plays the
video on it.

## Files

`builtin/kick.rs`; the card layout is shared with Twitch (`clip_card` in `builtin/twitch.rs`).

## Input and output

`kick::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>` with a `custom_card`.

## How it works

- Recognizes `kick.com/{channel}/clips/{id}` and `kick.com/{channel}?clip={id}`.
- Data comes from `kick.com/api/v2/clips/{id}` without a session. If it cannot be read an error is returned
  and the original message stays.
- Kick offers videos only as HLS in a single quality, which Discord cannot play. The card uses the third-party
  address `clkick.com/clips/{id}.mp4`, which serves the same segments as one MP4. If that service shuts down
  the cards stay, but videos not yet turned into a file no longer play.
- A video within the limit is attached to the card later (`keep_video`). Measured (2026-12): 30 s in 720p30 ~9
  MB; 24 s in 1080p60 ~25 MB, which keeps playing remotely.
- `is_mature` is the broadcaster's general flag and does not hide the clip.

## Invariants

- A clip id has only letters, digits and `_` (`clip_id`); the API and video addresses are built from it.

## Tests

`cargo test --locked kick`; live: `cargo test kick -- --ignored`.
