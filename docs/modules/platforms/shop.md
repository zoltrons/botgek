# Shop product card (shared)

## Purpose

Shows a `Product` read from an Amazon, Trendyol or Hepsiburada page in one shared card.

## Files

`builtin/shop.rs`: `Product`, `product_post`, `build_card`, amount helpers (`value`, `savings`),
`MAX_TITLE_CHARS` and the rating/review patterns shared by Trendyol and Hepsiburada (`RATING`, `REVIEWS`). The
shop modules only turn a page into a `Product`.

## Card

A classic (v1) embed with a single link button below, not Components V2: if `CustomCard.embed` is set,
`v2::build_payload` builds the message from `embeds` + `components` (button row) without the V2 flag, and the
user's note becomes the message text (`content`). The owner chose the embed because its inline fields are real
columns and the timestamp shows in the viewer's local time.

- Author line (small): shop · brand.
- Title: product name (not a link; the button has the link, without tracking parameters).
- Thumbnail: product image in full size.
- Description: `#` price (largest text); below it one `-#` line with ~~old price~~ −%discount · deal badge; ★
  rating · reviews (a plain star, not an emoji); delivery · **Son N adet**.
- Inline fields: details, at most 6.
- Footer: seller (if different from the brand) · return period; timestamp = when the price was read (only with
  a price).
- Color of the shop; button "Open on Amazon" / "Open on Trendyol" / "Open on Hepsiburada".
- Category rank, monthly sales and the 5-star share are left out on purpose (the owner's decision).

## Invariants

- Bold only for urgency ("Son N adet"); details, badge and delivery are plain text (tested).
- An empty field drops only its own part. Without a description the field is omitted, because Discord rejects
  an empty string.
- On a spoiler/sensitive card (`v2::spoil_embed`) thumbnail, author line and footer are dropped; title,
  description and details (`Label: value`) become plain lines without heading marks in one `||…||` block. The
  cached card stays unchanged.
- A user note over 2000 characters (Nitro) becomes a description-only embed above the card (up to 4096): the
  original message is deleted, so the note must not be cut.
- Apps → Refresh (`builtin::regenerate`) reads an embed card with `embed_card_source`: the spoiler from the
  last embed's description starting with `||`, the note from `content` or the first embed, the link from the
  record or the button. A refresh never reveals a hidden card or drops the note.
- No card branches for a single shop; add a `Product` field instead. A change to the card changes all three
  shops.

## When changing

Check a card change in a test channel with datacat's output for a real page. If an old V2 shop card is edited
Discord refuses to remove the V2 flag; that message is not updated.

## Tests

`cargo test --locked shop` (card), `cargo test --locked v2::tests::embed_card` (body, spoiler).
