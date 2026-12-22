# Tumblr

## Purpose

Turns Tumblr posts into cards. The NPF structure, reblog chain and several media are kept in a single rendered
image.

## Files

`builtin/tumblr.rs`.

## Input and output

`tumblr::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## How it works

1. `tumblr_post_parts` takes blog and post id from the address. The author is the blog name.
2. The page comes from an fxtumblr-compatible renderer. The domain is `FXTUMBLR_DOMAIN`, default `tpmblr.com`
   (`fxtumblr_domain`). The request goes through `safe_http` and is rejected if the renderer redirects to
   another host. `preview::from_external_html` turns the HTML into a card.
3. If the renderer is unreachable or returns nothing useful the public OG preview is used (`preview::fetch`).

## Invariants

- The renderer domain is configurable but follows the `safe_http` rules; a domain with a private address is
  rejected.
- Media are not downloaded; the rendered image is shown by link.

## When changing

For another renderer only `FXTUMBLR_DOMAIN` changes. For a new path extend the `tumblr_post_parts` tests.

## Tests

`cargo test --locked tumblr`.
