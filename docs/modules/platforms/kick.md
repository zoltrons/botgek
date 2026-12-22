# Kick

## Görev

Kick kliplerini başlık, yayıncı, kategori, izlenme, süre ve klipleyenle bir karta çevirir ve videoyu kartın
içinde oynatır.

## Dosyalar

`builtin/kick.rs`; kart düzeni `builtin/twitch.rs` içindeki `clip_card` ile ortaktır.

## Girdi ve çıktı

`kick::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `custom_card` doludur.

## Nasıl çalışır

- `kick.com/{kanal}/clips/{kimlik}` ve `kick.com/{kanal}?clip={kimlik}` tanınır.
- Veri `kick.com/api/v2/clips/{kimlik}` ucundan oturumsuz okunur. Okunamazsa hata dönülür ve özgün mesaj kalır.
- Kick videoyu yalnızca HLS olarak ve tek kalitede verir; Discord bunu oynatamaz. Kart, aynı parçaları tek MP4
  olarak sunan üçüncü taraf `clkick.com/clips/{kimlik}.mp4` adresini kullanır. Servis kapanırsa kart kalır,
  dosyaya çevrilmemiş videolar oynamaz.
- Video sınıra sığıyorsa sonradan karta dosya olarak eklenir (`keep_video`). Ölçülen (2026-12): 720p30'da 30 sn
  ~9 MB; 1080p60'ta 24 sn ~25 MB, yani uzaktan oynamaya devam eder.
- `is_mature` yayıncının genel işaretidir, klibi gizlemez.

## Değişmezler

- Klip kimliği yalnızca harf, rakam ve `_` içerir (`clip_id`); API ve video adresi bundan kurulur.

## Testler

`cargo test --locked kick`; canlı: `cargo test kick -- --ignored`.
