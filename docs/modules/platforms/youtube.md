# YouTube

## Görev

YouTube **topluluk gönderilerini** karta çevirir: kanal, metin, beğeni sayısı, görseller, paylaşılan video ve
anket. **Shorts** bağlantılarını da videolu karta çevirir. Diğer video bağlantıları Discord'un oynatıcısına kalır.

## Dosyalar

`builtin/youtube.rs`.

## Girdi ve çıktı

`youtube::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`.

## Nasıl çalışır

- Gönderi sayfası `hl=en` ile istenir. Sunucu tarafında gömülü `ytInitialData` nesnesinden
  `backstagePostRenderer` bulunur (`initial_data`, `find`). Oturum gerekmez.
- Kanal adı ve kullanıcı adı, bağlantıları korunmuş metin (`content_markdown`), tam beğeni sayısı
  (`like_count`), görsel ya da çoklu görsel (en fazla 10, genişlik 2048), paylaşılan video ve anket
  seçenekleri karta taşınır (`attachment`).
- YouTube yalnızca göreli tarih verir (`4 days ago`). Kartın zamanı bundan türetilir ve yaklaşıktır
  (`relative_time`).
- Gönderi okunamazsa (üyelere özel, kaldırılmış) genel önizlemeye düşülür (`preview::fetch`).

### Shorts

- Başlık, kanal, izlenme, beğeni, tarih ve süre `/watch?v=` sayfasındaki `ytInitialPlayerResponse`
  nesnesinden, avatar `ytInitialData`'dan okunur (`short_from_html`). YouTube bu isteği
  ara sıra 2,3 MB'lık `/shorts/` sayfasına yönlendirir: gövde sınırı bu yüzden 4 MB'tır ve avatar iki yerde aranır.
- Video `https://xyyoutube.com/proxy/video/<kimlik>?shorts=1` adresinden uzaktan oynar (ytfx, üçüncü taraf;
  720p MP4). Bot videoyu indirmez, dosya eki yedeği yoktur. Servis kapanırsa eski kartların videosu da oynamaz.
- `prepare_short` kart gönderilmeden tek bayt ister. Ölçülen (2026-12): yeni videoda 6-10 sn, sonra 0,3 sn.
  Yeni bir Shorts kartı bu yüzden geç gelir.
- Servis ya da sayfa yanıt vermezse, video 3 dakikadan uzunsa kart çıkmaz ve özgün mesaj kalır.

## Değişmezler

- Metin ve bağlantılar kaçışlanır (`escape_run`).
- Zaman her zaman yaklaşık kabul edilir, kesin tarih varsayılmaz.

## Değiştirirken

YouTube sayfa yapısı değişirse `initial_data` ve `find` yolları ile fixture'ı güncelleyin.

## Testler

`cargo test --locked youtube`. Beğeni ve göreli zaman geri dönüşleri için testler vardır.
