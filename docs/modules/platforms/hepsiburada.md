# Hepsiburada

## Purpose

Turns Hepsiburada product links (`hepsiburada.com` / `m.hepsiburada.com` `/{name}-p-{SKU}` and
`/{name}-pm-{SKU}`) into the shared shop card ([shop.md](shop.md)).

## Files

`builtin/hepsiburada.rs`; the card is in `builtin/shop.rs`.

## Input and output

`hepsiburada::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2 with classic fallback), no media.

## How it works

- The parser drops query parameters; the name is lowercased and the SKU uppercased (`HBCV0000FFASMJ`).
- The page comes as Markdown from the datacat proxy through the shared `read_markdown` (the proxy sometimes
  returns 403; the error is cached for 30 s and the original message stays). The fields are read from the line
  layout:
  - Title `# [Brand](/brand) Product name`; without it there is no card.
  - Rating: first line after the title; reviews `**N** Değerlendirme`; seller: first `Satıcı:
    [name](/magaza/…)`.
  - Price: first line consisting only of an amount, from the title to "Ek hizmet ister misin?" / "Sepete
    ekle". A higher amount right below it is the old price (the following "3.920 TL" is the saving).
  - Delivery: the "…kargoda" line after "Teslimat Seçenekleri" ("Bugün kargoda", "Tahmini … günü kargoda");
    the countdown line is skipped. "300 TL üzeri kargo bedava" is conditional and does not count as free.
  - Details: selected variants ("SSD Kapasitesi: 512 GB", without text in parentheses) and the "Ürün
    Bilgileri" pairs; "Yok" and long values are skipped, at most 6.
  - Image: first `productimages.hepsiburada.net/s/N/{size}/ID.jpg` of the gallery with the size set to `1500`.
- Color `#FF6000`, "Open on Hepsiburada" button. Return period and stock are not read.

## When changing

The selectors depend on datacat's Markdown. Try a new rule on datacat's output for a real page and update
`SAMPLE` in the test. Short share links are not supported (no sample).

## Tests

`cargo test --locked hepsiburada`. There is no network test.
