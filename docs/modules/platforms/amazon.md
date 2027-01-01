# Amazon

## Purpose

Turns Amazon product links (`amazon.com.tr` `/dp/{ASIN}` and `/gp/product/{ASIN}`, short links `amzn.eu/d/…`
and `amzn.to/…`) into a clean product card. Discord's own preview cuts the title, shows no price and uses
Amazon's promo strip as the thumbnail.

## Files

`builtin/amazon.rs`; the card is in `builtin/shop.rs`.

## Input and output

`amazon::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2 with classic fallback), no media.

## How it works

- The parser reduces a `/dp/ASIN` link to `https://www.{domain}/dp/{ASIN}` without tracking parameters. A
  short link stays as is; its ASIN is read from the page (the `ASIN` row of the details table or `lp_asin` in
  the brand link).
- Amazon answers the bot's own requests with 503 or a captcha. The page comes as Markdown from the datacat
  proxy through the shared `read_markdown` (first without a browser, `x-render: off`; with one if that cannot
  be read). Datacat takes 6.5–15 s for an uncached page, so the limit is 20 s (`DATACAT_TIMEOUT`). There is no
  attempt to bypass a captcha: `is_captcha` returns an error, no card is made and the original message stays.
- Datacat has two output forms (clean Markdown, or with HTML leftovers); the patterns tolerate leading spaces
  and `*`/`_`. The buy box (delivery, stock, seller, image) comes before the title, the price block after it,
  up to "Taksitler".
- The price to pay is the first amount line after the title. With a discount the line is "Yüzde 3 tasarruf ile
  38.999,00 TL \-%3 38.999,00TL": the last amount counts and the discount comes from `-%N`. The old price is
  in "Önceki Fiyat:". The instalment table and prices of recommended products are not read.
- The deal badge is the text before the countdown template ("Gülümseten Kasım fırsatı NO\_OF\_HOURS…").
- Image: the first one whose alt text starts with the product name; the size suffix is dropped
  (`71l4M2y8zwL._AC_SX679_.jpg` → `71l4M2y8zwL.jpg`).
- The title is split at the first `, `: the first part is the product name, the rest goes into the details,
  completed from the two-column tables. At most 6 details (`MAX_SPECS`); a table row that does not fit uncut
  is skipped.
- Card: see [shop.md](shop.md). Specific to Amazon: orange `#FF9900`, the "Open on Amazon" button (clean
  `/dp/ASIN`) and the return period in the footer.

## Invariants

- An ordinary "Stokta var" is not shown, only low stock / sold out. Stock is read only from the buy box before
  the title, because recommended products after it show their own stock.
- Old price and discount appear only if Amazon shows them; the bot keeps no price history.

## When changing

The patterns depend on datacat's Markdown and Amazon's layout. If the layout changes the field stays empty,
the card is still made and `shop::product_post` logs a warning. Try a new pattern on datacat's output for a
real page (in both forms) and update `SAMPLE` in the test.

## Tests

`cargo test --locked amazon`. There is no network test.
