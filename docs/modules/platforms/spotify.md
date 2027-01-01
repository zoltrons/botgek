# Spotify

## Purpose

Turns Spotify track, album, playlist, artist, episode and show links into a Spotify-green card with buttons.
The 30 second preview becomes an MP4 with the cover and plays on the card.

## Files

| File | Content |
| --- | --- |
| `builtin/spotify.rs` | Fetching, target resolution, `CustomCard` components, track list paging. |
| `builtin/spotify_video.rs` | Produces an MP4 from the MP3 preview and the cover. |
| `commands/mod.rs` (`edit_card_component`) | Interaction handler of the page buttons. |

## Input and output

- `spotify::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>` with a `custom_card`.
- `spotify_video` downloads preview and cover and produces `spotify-preview.mp4`.

## How it works

### Data

- Reads the `__NEXT_DATA__` JSON on `open.spotify.com/embed/{kind}/{id}`: name, artists, 30 s
  `audioPreview.url`, cover, release date. No API key needed. Timeout 8 s.
- `resolve_target` resolves `spotify.link` short links.

### Card

`CustomCard`: `accent_color` Spotify green (`0x1DB954`), `Section` and `Thumbnail`, `Separator`, and a Spotify button and an overflow menu for
Apple Music / YouTube Music links in an `Action Row`. Albums and playlists have a track list of 10 per page
(`TRACKS_PER_PAGE`), names cut at 60 characters. Lists of 3–25 pages also offer a direct page selector. The paging components have fixed ids
(`TRACK_LIST_COMPONENT_ID` 7301, `PAGER_COMPONENT_ID` 7302); the page indicator uses the id `spotify:noop`.
With a video `video_components` is used (compact title without thumbnail), because the video shows the cover.

### Preview video (`spotify_video.rs`)

A pure-Rust chain instead of ffmpeg:

1. The cover JPEG is decoded with `zune-jpeg` and converted to BT.601 YUV 4:2:0. At most 1 megapixel, 2 MiB.
2. `less-avc` encodes the picture as one lossless I-frame (I_PCM, Baseline) that lasts as long as the audio.
3. `symphonia` decodes the audio and `rusty_aac` encodes it to AAC-LC (128 kbps), because MP3 in MP4 is silent
   in Discord on iOS. At most 60 s, 2 MiB.
4. `shiguredo_mp4` writes the MP4 with `moov` first (faststart).

It runs only while a card is being sent (`render::resolve_media`), within the video budget. On failure the
card goes out with the cover thumbnail and no video.

## Invariants

- A Spotify card never uses the remote preview link as a video.
- Track list paging relies on the component ids. If you change them update the handler in `commands` too.
- Preview files and decoded image sizes are bounded (memory).

## When changing

New Spotify kind: `Target` resolution and data parsing. New button: `CustomCard` components and emoji
constants (`SPOTIFY_EMOJI` etc.).

## Tests

`cargo test --locked spotify`. The `spotify_video` tests use `tests/fixtures/sine-440hz-0.5s.mp3`.
