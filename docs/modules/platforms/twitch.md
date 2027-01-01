# Twitch

## Purpose

Turns Twitch clips into a card with title, broadcaster, game, views, duration, clipper and VOD moment, and
plays the video on it.

## Files

`builtin/twitch.rs`.

## Input and output

`twitch::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>` with a `custom_card`.

## How it works

- The official Helix API does not return the clip's video address. A single query (`CLIP_QUERY`) goes to
  `gql.twitch.tv/gql` with the site's public client id and returns the clip's details and a signed MP4 address
  (`sig` and `token`, valid for about 20 h).
- The quality is limited to 720p (`MAX_QUALITY`).
- The card is a `CustomCard` with a Twitch purple accent (`0x9146FF`): section, smallest avatar (`size: 4`),
  divider and clip button. When both exist, channel and VOD links share an overflow menu.
- The card goes out right away with the signed address. Because it expires the video is downloaded in the
  background and the card edited with the file (`keep_video`). If it does not fit or fails twice the player
  breaks when the address expires.
- The endpoint is undocumented. If the query fails the page's generic OG preview is used.

## Invariants

- The clip id (`slug`) is taken only from the URL (`clip_slug`).
- Link buttons use only `https` addresses (`https` helper).
- The client id is the site's public id, not a secret.

## When changing

If Twitch's GraphQL schema changes update `CLIP_QUERY` and the `Clip` types together.

## Tests

`cargo test --locked twitch`.
