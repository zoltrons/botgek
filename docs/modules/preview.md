# Preview and safe HTTP

## Purpose

Fetch URLs from users or web pages safely, read OpenGraph tags and make a generic preview card for platforms
without an API.

## Files

| File | Content |
| --- | --- |
| `builtin/safe_http.rs` | `public_get`: HTTP client that verifies DNS and redirects and pins the address. |
| `builtin/preview.rs` | Preview boundary shared by the OG-based adapters. |
| `builtin/opengraph.rs` | Parser of `og:` and `twitter:` meta tags. |

## Input and output

- `safe_http::public_get(...)`: safe GET with a bounded body.
- `preview::fetch(parsed, platform) -> Result<BuiltinPost, String>`: generic preview post.
- `preview::from_external_html(url, platform, html)`: for callers that already have the HTML (Tumblr).

## How it works

### `safe_http`

The purpose is to prevent SSRF. Before the request and on every redirect:

- `allowed_endpoint`: public HTTP(S) on ports 80 and 443 only, without credentials.
- The host is resolved; the result must not be empty or exceed 16 addresses, and **all** addresses must be
  public. Loopback, private, link-local, shared, documentation, multicast and IPv6 transition ranges are
  rejected.
- The connection is **pinned** to the verified addresses: DNS is not queried again (DNS rebinding protection).
  Pinned clients are cached for 90 s (at most 32) and reused only for the same address set.
- At most 3 redirects, each verified from scratch. The caller supplies the timeout.
- `public_get_with` sends extra headers on every hop. A `cookie` header goes only to the site of the first
  address (registrable domain by the Public Suffix List, `psl`) and is dropped on a redirect to another site.

### `preview`

Facebook, Pixiv, Tumblr, Twitch and YouTube fall back to this when their own data path cannot be read. Total
time `REQUEST_TIMEOUT` (6 s).

Rejected pages: login-only and generic "log in to see this" pages (`generic`), redirects to another host, and
addresses with credentials or `javascript:`. Only the syntax and DNS of a media address are checked before
publishing, which does not guarantee that it stays playable. Media are not downloaded.

Preview text follows the shared markdown contract (`escape_preview_markdown`).

### `opengraph`

Reads `<meta property="og:*">` and `twitter:*` tags. Values with quote characters, stray quotes and attribute
names with a similar prefix (such as `data-og:title`) are handled correctly. Without `og:title` the `<title>`
is used.

## Invariants

- Every URL from a user goes through `safe_http`. Do not call `reqwest` directly.
- `og:url` is not trusted. `LinkPreview.url` is only the final URL after DNS and redirect checks.
- The preview image is not downloaded.
- Loopback test servers are rejected in the normal flow; tests use a separate path for fixtures.

## When changing

New OG-based platform: a small adapter that calls `preview::fetch(parsed, Platform::X)`. Do not loosen the
`generic` filter; wrong previews slip in through it.

## Tests

`cargo test --locked safe_http`, `cargo test --locked preview`, `cargo test --locked opengraph`.
