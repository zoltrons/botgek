# Trendyol

## Purpose

Turns Trendyol product links (`trendyol.com` / `m.trendyol.com` `/{brand}/{name}-p-{id}`) into the shared shop
card ([shop.md](shop.md)).

## Files

`builtin/trendyol.rs`; the card is in `builtin/shop.rs`.

## Input and output

`trendyol::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2 with classic fallback), no media.

## How it works

- The parser drops query parameters (`boutiqueId`, `merchantId`, tracking).
- Trendyol answers the bot with 403. The page comes as Markdown from the datacat proxy through the shared
  `read_markdown` and the fields are read from the line layout:
  - Title `# [**Brand**](…) Product name`, up to the first ` | ` (search tags follow). Without a title
    (deleted product, "Sayfa Bulunamadı") there is no card.
  - Rating: first line after the title; reviews `**N** Değerlendirme`.
  - Price: lines consisting only of an amount, from the title to "Ek Hizmetler" / "Şimdi Al". The first amount
    is the price to pay, the last one (if higher) the old price; the discount is computed from both.
    Instalments and extra services are not read.
  - "Kampanyalı Fiyat" becomes a badge below the price; "Son N Ürün!" → **Only N left**.
  - Delivery: the "…kapında" line; free with "Ücretsiz Kargo", only the date with conditional shipping ("350
    TL ve Üzeri").
  - Seller: first `/magaza/` link. Details: key/value pairs of the first "… Özellikleri" section (at most 6,
    long ones skipped).
  - Image: first `/prod/` product image without `mnresize/W/H/`.
  - The button address is the product path in the review link (an old id may redirect to another product).
- Card: orange `#F27A1A`, "Open on Trendyol" button. The page has no return period.

## Invariants

- A price only for members ("Trendyol Plus'a Özel") is never shown as the main price.

## When changing

The selectors depend on datacat's Markdown. Try a new rule on datacat's output for a real page and update
`SAMPLE` in the test. `ty.gl` short links are not supported (no sample).

## Tests

`cargo test --locked trendyol`. There is no network test.
