# ArtStation

## Görev

ArtStation eserini başlık, açıklama, sanatçı, tarih, sayılar ve tüm görselleriyle karta çevirir.

## Dosyalar

`builtin/artstation.rs`.

## Girdi ve çıktı

- `artstation::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`
- Tanınan bağlantılar: `artstation.com/artwork/{hash}`, `{kullanıcı}.artstation.com/projects/{hash}`.
  Kanonik biçim `https://www.artstation.com/artwork/{hash}`.

## Nasıl çalışır

- `/projects/{hash}.json` Cloudflare engeline takılır (bot ve ev IP'si 403); datacat vekilinden yalın modda
  (`x-render: off`) okunur. JSON, vekilin `Markdown Content:` sarmalından ilk `{` ile son `}` arası kesilerek alınır.
- Yalnızca `asset_type == "image"` öğeleri alınır (kapak ve video öğeleri atlanır); 10'dan fazlası `pager.rs` ile sayfalanır.
- Görseller indirilmez. CDN adresindeki `/large/` (1920 px) `/4k/` ile değiştirilir; ArtStation asıl dosyayı
  yayınlamaz, `4k` en büyük herkese açık boyuttur. CDN referer istemez.
- `adult_content` eseri hassas işaretler.

## Değişmezler

- Yalnızca `https://…artstation.com/` görsel adresleri karta girer.
- Açıklama HTML'den temizlenip markdown kaçışından geçer (`pixiv::comment_text`, `preview::escape_preview_markdown`).

## Testler

`cargo test --locked artstation`.
