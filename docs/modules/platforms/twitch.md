# Twitch

## Görev

Twitch kliplerini başlık, yayıncı, oyun, izlenme, süre, klipleyen ve VOD anıyla bir karta çevirir ve
videoyu kartın içinde oynatır.

## Dosyalar

`builtin/twitch.rs`.

## Girdi ve çıktı

`twitch::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `custom_card` doludur.

## Nasıl çalışır

- Resmî Helix API klip videosunun adresini vermez. Sitenin kendi herkese açık istemci kimliğiyle
  `gql.twitch.tv/gql` adresine tek sorgu atılır (`CLIP_QUERY`). Sorgu klip bilgisini ve imzalı MP4 adresini
  (`sig` ve `token`, yaklaşık 20 saat geçerli) birlikte döner.
- En iyi kalite 720p ile sınırlıdır (`MAX_QUALITY`).
- Kart Twitch moru (`0x9146FF`) vurgulu bir `CustomCard`'dır: bölüm, en küçük boyda (`size: 4`) avatar, ayraç, link butonları
  (klip, kanal, varsa VOD anı).
- Kart imzalı MP4 adresiyle hemen gönderilir. Adresin süresi dolduğu için video arka planda indirilir ve kart
  dosyayla düzenlenir (`keep_video`). Sığmazsa ya da iki denemede eklenemezse video süre dolunca bozulur.
- Uç nokta belgelenmemiştir. Sorgu başarısız olursa sayfanın genel OG önizlemesine düşülür.

## Değişmezler

- Klip kimliği (`slug`) yalnızca URL'den çıkarılır (`clip_slug`).
- Link butonları yalnızca `https` adreslerle kurulur (`https` yardımcısı).
- İstemci kimliği sitenin herkese açık kimliğidir, sır değildir.

## Değiştirirken

Twitch GraphQL şeması değişirse `CLIP_QUERY` ve `Clip` tipleri birlikte güncellenir.

## Testler

`cargo test --locked twitch`.
