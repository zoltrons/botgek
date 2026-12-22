# Reddit

## Purpose

Turns a Reddit post (title, text, score, comment count, gallery and video, crosspost) into a `BuiltinPost`,
and a comment link into a reply card. Merges the picture and sound of a video into one MP4.

## Files

| File | Content |
| --- | --- |
| `builtin/reddit.rs` | OAuth token, `by_id` fetch, post and media conversion, RedGifs, link preview. |
| `builtin/reddit_gql.rs` | Comment context from the Android GraphQL operation `PostComments`. |
| `builtin/reddit_video.rs` | Merges the video and audio streams of `v.redd.it` into an MP4 with sound, in pure Rust. |

## Input and output

- `reddit::fetch(client, &ParsedPost, client_id) -> Result<BuiltinPost, String>`
- `reddit_video::merge(client, video_url, max_bytes) -> Option<MediaFile>`

## How it works

### Data

- Reddit answers unauthenticated `.json` requests with 403. The bot uses the `installed_client` OAuth flow,
  which needs only a public client id (`REDDIT_CLIENT_ID`, default `config::DEFAULT_REDDIT_CLIENT_ID`).
- The token is kept in memory and renewed 10 min before it expires, normally during the background warmup.
  After a failure there is a 60 s backoff. `invalidate_token` drops a rejected token.
- The post comes from `oauth.reddit.com/by_id/t3_{id}.json`; the `/comments/` path is closed to anonymous
  clients.
- The post id is taken from the URL (`/comments/{id}`, `redd.it/{id}`). A mobile share link
  (`/r/{sub}/s/{code}`) is requested with a browser User-Agent and the ids, including a comment id, are read
  from the final permalink (`resolve_permalink`).
- For a comment link (`.../comment/{id}`) the card is the comment itself (`reply_card`): author, text and
  score from the comment, `extra_label` `Yanıt • u/...`. The quote holds the parent comment (if any) and at
  the bottom the post title; the post's media go to the gallery. The parent comes from the `reddit_gql` branch
  (`isFocusedThreadOnly: false`); on the unauthenticated path only the post is quoted.
- A video in a comment (`VideoAsset`) has only an HLS list: for the two comments shown the list is read and
  the silent MP4 of the highest variant used (`reddit_gql::playable`). If the list is unreadable the video is
  dropped.
- Media: single image, gallery, GIF, Reddit video (`fallback_url`, `secure_media`), RedGifs (only permitted
  asset addresses, `allowed_redgifs_asset`).
- `source_spoiler` comes from Reddit's `spoiler` flag, `sensitive` from NSFW, `extra_label` from flair etc.
  The score is in `Stats.likes`.
- An external link goes out with its domain name; `enrich` adds title and site after the card is sent (3 s
  limit).
- A body over 2500 characters is shortened with a "Devamını oku" button (`rtext:` + `compact_path`) that opens
  the full text in a message visible only to the clicking user, in ◀ ▶ pages of 3500 characters
  (`pager::text_page`). The limit drops to the space left by the rest of the card (at least 700), so neither
  the note nor the body is cut without a button.

### Merging video (`reddit_video.rs`)

Reddit keeps video (`CMAF_{h}`) and audio (`CMAF_AUDIO_*`) in separate streams. `hls-transmux` merges them
without re-encoding:

1. The master playlist gives the ladder of variants (`variant_ladder`); its last step is the video+audio pair
   with the lowest total bandwidth. The size is **exact** from the playlist's `BYTERANGE` sum
   (`playlist_bytes`), otherwise estimated from `BANDWIDTH`. A step that does not fit is not downloaded. A
   byte-range file (≤ 50 MiB) is downloaded whole once and sliced in memory (`ReqwestSource::whole_file`).
2. Video and audio playlists go into one session as two inputs; the output is a single MP4.
3. Limits: 16 MiB per segment, 2 s connect timeout, 2 concurrent merges on a separate worker thread, a cancel
   signal from the caller (`cancellable_merge`).
4. If it does not fit or fails `None` is returned and the card uses the silent remote video.

Merging runs only when the video will be attached (`render::resolve_media`, budget 5 s).

## Invariants

- Reddit videos are in the `video_requires_download` list.
- A failed merge never breaks the card.
- If Reddit changes the hash of the persisted query (`POST_COMMENTS_HASH`) no reply card can be built; the
  post card is still made.

## When changing

- New media type: `single_media` and `reddit_media`.
- New video quality rule: `variant_ladder`, `playlist_bytes`, `estimated_bytes`.
- Comment request limits: `COMMENT_COUNT`, `MAX_DEPTH`.

## Tests

`cargo test --locked reddit` (covers `reddit_video` and `reddit_gql` too).
