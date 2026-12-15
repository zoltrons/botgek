# Reddit

## Görev

Reddit gönderisini (başlık, metin, skor, yorum sayısı, galeri ve video, crosspost) ve yorum
bağlantılarını yanıt kartı olarak `BuiltinPost`'a çevirir. Videonun görüntü ve sesini tek MP4'te birleştirir.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `builtin/reddit.rs` | OAuth belirteci, `by_id` çekimi, gönderi ve medya dönüşümü, RedGifs, bağlantı önizlemesi. Dış bağlantı satırı ilk kartta alan adıyla gider; başlık/site `enrich` ile gönderimden sonra doldurulur ve kart düzenlenir. Token ısıtma turunda arka planda yenilenir. |
| `builtin/reddit_gql.rs` | Android GraphQL `PostComments` işleminden yorum bağlamı. |
| `builtin/reddit_video.rs` | `v.redd.it` video ve ses akışlarını saf Rust ile sesli MP4'e birleştirme. |

## Girdi ve çıktı

- `reddit::fetch(client, &ParsedPost, client_id) -> Result<BuiltinPost, String>`
- `reddit_video::merge(client, video_url, max_bytes) -> Option<MediaFile>`

## Nasıl çalışır

### Veri

- Reddit kimliksiz `.json` isteklerini 403 ile engeller. Bot `installed_client` OAuth akışını kullanır:
  kullanıcı izni gerekmez, herkese açık istemci kimliği yeterlidir. Kimlik `REDDIT_CLIENT_ID`,
  varsayılanı `config::DEFAULT_REDDIT_CLIENT_ID`.
- Belirteç bellekte tutulur ve süresi dolmadan 120 sn önce yenilenir. Alınamazsa 60 sn geri çekilme uygulanır.
  Geçersiz belirteç `invalidate_token` ile atılır.
- Gönderi `oauth.reddit.com/by_id/t3_{id}.json` ile alınır. `/comments/` yolu anonim istemciye kapalıdır.
- Gönderi kimliği URL'den çıkarılır (`/comments/{id}` ve `redd.it/{id}`). Mobil paylaşım linki
  (`/r/{sub}/s/{kod}`) tarayıcı User-Agent'ıyla istenir, varılan kalıcı adresten kimlik okunur
  (`resolve_permalink`). Paylaşım linki bir yoruma çıkıyorsa yorum kimliği de bu adresten okunur.
- Yorum bağlantısında (`.../comment/{id}`) kart yorumun kendisidir (`reply_card`): yazar, metin ve skor
  yorumdan gelir, `extra_label` `Yanıt • u/...` olur. Alıntıda yanıtlanan üst yorum (varsa) ve en altta
  gönderi başlığı durur; gönderi medyası galeriye düşer. Üst yorum `reddit_gql` dalından
  (`isFocusedThreadOnly: false`, ataları da döndürür) bulunur; kimliksiz yolda yalnızca gönderi alıntılanır.
  Yorumdaki video (`VideoAsset`) yalnız HLS listesi verir: kartta görünen yorum ve üst yorumu için liste
  okunur, en yüksek varyantın sessiz MP4'ü (`CMAF_{h}.mp4`) kullanılır (`reddit_gql::playable`); okunamazsa video atılır.
- Medya: tek görsel, galeri, GIF, Reddit videosu (`fallback_url`, `secure_media`), RedGifs. Yalnızca izinli
  RedGifs varlık adresleri kabul edilir (`allowed_redgifs_asset`).
- `source_spoiler` Reddit'in `spoiler` bayrağından, `sensitive` NSFW'den gelir. `extra_label` flair ve
  benzerini taşır. Skor `Stats.likes` alanındadır.
- Dış bağlantı paylaşımında hedef sayfanın önizlemesi (500 ms) eklenir.
- 2500 karakterden uzun gövde kartta kısaltılır, altına "Devamını oku" düğmesi (`rtext:` + `compact_path`)
  konur. Tıklayana görünen (ephemeral) bir mesajda tam metin açılır; 3500 karakteri aşan metin ◀ ▶ sayfalarına bölünür,
  kart değişmez (`pager::text_page`). Gizli kartta metin de spoiler'lı gelir.
  Gövde sınırı, kartın geri kalanı (kullanıcı notu, alıntı, önizleme) kurulduktan sonra kalan yere göre düşer (en az 700); böylece düğmesiz kesilmez, not kesilmez.

### Video birleştirme (`reddit_video.rs`)

Reddit video ve sesi ayrı akışta tutar (`CMAF_{h}` video, `CMAF_AUDIO_*` ses). Birleştirme yeniden kodlama
olmadan, saf Rust `hls-transmux` ile yapılır:

1. Master playlist çözülür, çözünürlük merdiveni çıkarılır (`variant_ladder`; son basamak toplam bant
   genişliği en düşük video+ses eşleşmesidir). Boyut, playlist'teki `BYTERANGE` toplamından **kesin**
   hesaplanır (`playlist_bytes`); yoksa `BANDWIDTH` tahminine düşülür. Sığmayan basamak indirilmez.
   Bayt aralıklı dosya (≤ 50 MiB, Zipline sınırı) bir kez bütün indirilir ve parçalar bellekten dilimlenir
   (`ReqwestSource::whole_file`).
2. Video ve ses medya playlist'leri iki girdi olarak tek oturuma verilir, çıktı tek MP4 olur.
3. Parça başına 16 MiB üst sınır, bağlantı zaman aşımı 2 sn. Ayrı bir işçi görevi ve eşzamanlılık sınırı (2)
   vardır. Çağıran taraftan iptal sinyali gelir (`cancellable_merge`).
4. Sığmazsa ya da hata olursa `None` döner. Çağıran taraf kartta sessiz uzak videoya düşer.

Birleştirme yalnızca video ek olarak gönderilecekken çağrılır (`render::resolve_media`, süre bütçesi 5 sn,
bkz. [rendering.md](../rendering.md)).

## Değişmezler

- Reddit videosu `video_requires_download` listesindedir.
- Birleştirme başarısızsa kart bozulmaz, sessiz uzak video korunur.
- GraphQL kalıcı sorgu karması (`POST_COMMENTS_HASH`) Reddit tarafında değişirse yanıt kartı sessizce
  kurulmaz. Bu durumda gönderi kartı yine de üretilir.

## Değiştirirken

- Yeni medya türü: `single_media` ve `reddit_media`.
- Yeni video kalitesi kuralı: `variant_ladder`, `playlist_bytes` ve `estimated_bytes`.
- Yorum isteği sınırı: `COMMENT_COUNT`, `MAX_DEPTH`.

## Testler

```sh
cargo test --locked reddit
cargo test --locked reddit_video
cargo test --locked reddit_gql
```
