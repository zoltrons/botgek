# Instagram

## Purpose

Extracts author, caption, counts and media from Instagram post, reel and IGTV links. With a session cookie
also the video and all carousel images.

## Files

`builtin/instagram.rs`.

## Input and output

`instagram::fetch(client, &ParsedPost, sessionid: Option<&str>) -> Result<BuiltinPost, String>`.

## How it works

Three endpoints are requested in **parallel** (`tokio::join!`), so the total latency is that of one request:

| Endpoint | Supplies |
| --- | --- |
| Embed page `/{p\|reel\|tv}/{code}/embed/captioned/` | Username, verified mark, avatar, caption, like and comment counts. Rendered on the server for a non-browser User-Agent. |
| Post page `/{kind}/{code}/` | `og:title` (display name), `og:url` (username), `og:description` (counts, date), `og:image`. |
| App API with session `/api/v1/media/{pk}/info/` | Only with `INSTAGRAM_SESSIONID`: video mp4 and carousel images. |

- `shortcode_to_pk` converts the shortcode to the numeric id (base64-like alphabet).
- The session request tries two bases in order (`SESSION_API_BASES`), at most 8 s in total, response limited
  to 1 MiB. The cookie may be encoded with `%3A`: raw and decoded forms are tried, the last working
  combination (base, form) first. If the cookie is rejected everywhere (401/403, login page, `login_required`)
  the session path is skipped for 10 min and the owner gets a DM. A 404 or a response without media skips the
  base's other cookie form; 5xx and 429 count as temporary. Neither triggers the backoff. The mapping is in
  `classify_session_response` and table-tested.
- If all sources are useless (e.g. a login wall) an error is returned. OG data counts as useful only with an
  image or description (`graph_is_useful`).
- Without a session a video shows only its cover frame and the link gets a `Reel` or `Video` label, because
  Instagram does not put the mp4 into the page source.

## Invariants

- `INSTAGRAM_SESSIONID` is read only from `.env` and never reaches `settings.json`, panel, MCP or logs.
- The path without a cookie must keep working; session data only enriches.
- `build_post` merges the three sources; a missing one does not block the others.

## When changing

- Parsing the embed HTML is fragile: test `parse_embed` and its regexes with real HTML samples.
- A new URL kind needs `parser.rs` first, then `PostKind::from_path`.

## Tests

`cargo test --locked instagram`. The live session test needs a private cookie and is `#[ignore]`.
