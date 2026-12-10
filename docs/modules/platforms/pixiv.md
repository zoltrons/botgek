# Pixiv

## Görev

Pixiv eserlerini başlık, açıklama, etiketler, sanatçı, tarih, sayılar ve tüm sayfalarıyla karta çevirir.

## Dosyalar

`builtin/pixiv.rs`.

## Girdi ve çıktı

- `pixiv::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`

## Nasıl çalışır

- Veri sitenin web istemcisinin `/ajax/illust/{id}` ve `/pages` uçlarından, oturumsuz okunur.
- Tüm sayfalar alınır (10'dan fazlası `pager.rs` ile sayfalanır), en fazla 6 etiket (`MAX_TAGS`) alınır. Açıklama HTML'den temizlenir
  (`comment_text`).
- R-18 eserler hassas (`sensitive`) işaretlenir.
- `i.pximg.net` Pixiv `Referer`'ı olmadan 403 verir ve Discord'un medya vekili bu başlığı gönderemez. Görseller
  indirilmez: aynı yolu `Referer` istemeden sunan phixiv vekilinin (`phixiv.net/i/`) bağlantısıyla gömülür (`mirror`).
  `i.pixiv.re` önbelleğinde olmayan görseli 15–25 sn'de verip Discord'da kırık kaldığı için bırakıldı.
- Uç nokta belgelenmemiştir. Okunamazsa genel OG önizlemesine düşülür (`preview::fetch`).

## Değişmezler

- Yalnızca `i.pximg.net` adresleri aynaya çevrilir; başka adresli sayfa karta girmez.
- Açıklama metni markdown kaçışından geçer (`preview::escape_preview_markdown`).

## Değiştirirken

Pixiv yanıt zarfı (`Envelope`, `unwrap`) değişirse hata iletisini koruyun, böylece önizleme yedeği devreye girer.

## Testler

`cargo test --locked pixiv`. `live_pixiv_artwork` `#[ignore]` işaretlidir.
