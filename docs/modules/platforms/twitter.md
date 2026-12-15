# X (Twitter)

## Görev

X gönderisini, ilk seviye alıntısını, medyasını, metriklerini ve topluluk notunu `BuiltinPost`'a çevirir.
İstenirse gönderiyi X'in kendi çevirisiyle hedef dile çevirir.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `builtin/twitter.rs` | Kaynaklar, paralel çekim, birleştirme, bağlantı önizlemesi, `/gif-yap` kaynakları. |
| `builtin/avatar_emoji.rs` | Yazar ve alıntı yazarlarının avatarını uygulama emojisi olarak yükler; kart adın önüne `<:xav_…:id>` yazar. |
| `builtin/translate.rs` | Yalnızca "hangi gönderi çevrilir" kararı ve Türkçe çeviri notu. Ağ isteği yoktur. |
| `builtin/twitter/tests.rs` | Tablo tabanlı testler; zaman `start_paused` ile sanal. |

## Girdi ve çıktı

- `twitter::fetch(client, &ParsedPost, &EngineSettings) -> Result<Fetched, String>`
- `Fetched { post: BuiltinPost, cacheable: bool }`. `cacheable` eksik sonuçta `false`'tur.
- Yardımcılar: `find_tweet_url(text)`, `gif_sources_for(client, url)` (`/gif-yap` için kaynak MP4'ler).

## Nasıl çalışır

Kaynaklar:

| Kaynak | Uç | Rol |
| --- | --- | --- |
| FxTwitter | `api.fxtwitter.com` | Ana kaynak. Tam metin, medya, alıntı, görüntülenme dahil metrikler, topluluk notu. |
| vxTwitter | `api.vxtwitter.com` | Tek yedek: veri ve geç çeviri. Görüntülenme yok, uzun metin kesik. `/dönüştür kaynak:vxTwitter` ile ana kaynak olur (o zaman yedek FxTwitter'dır). |

Akış (`acquire`, `first_data`):

1. Ana kaynak ve yedek baştan **paralel** istenir (`Source::get`).
2. Çeviri açıksa dil ekli FxTwitter ucu (`/tr` gibi) düz yanıtla paralel istenir.
3. Ana kaynak `PRIMARY_PATIENCE` (150 ms) içinde yanıt vermez ya da hata verirse yedek veri kullanılır
   ve sonuç önbelleğe yazılmaz. Vx'in eksikleri (görüntülenme, topluluk notu, kesilmiş uzun metin)
   `enrich` içinde Fx'ten tamamlanır (`fill_gaps`); kart yalnızca metin ya da not değişirse düzenlenir.
   Hedef: gönderim öncesi hazırlık ~300 ms, kart orijinal mesajın silinme eşiğinden (1,2 sn) önce gitsin.
4. Yabancı dilli gönderide çeviri için `TRANSLATION_BUDGET` (150 ms) beklenir. Dolarsa (ya da FxTwitter
   Grok çevirisi döndürmezse) kart gecikmeden orijinal metinle gider; ardından arka planda (`enrich`,
   `ENRICH_TIMEOUT` 4 sn) FxTwitter ve vxTwitter'ın dil ekli uçları paralel denenir ve çeviri gelirse
   kart yerinde güncellenir. İngilizce ve Türkçe gönderiler varsayılan akışta çevrilmez, `/dönüştür`
   İngilizceyi de çevirir.
5. İlk veri 3 sn içinde gelmezse (`FETCH_FIRST_DATA_BUDGET`) vazgeçilir ve orijinal mesaj korunur.
6. Gönderide medya yoksa ve dış bir bağlantı varsa bağlantı önizlemesi kart gönderildikten sonra
   `enrich` içinde paralel eklenir (kritik yolu bekletmez). Süre `LINK_PREVIEW_TIMEOUT` (2 sn),
   başlık 180, açıklama 400 karakter. İstek `safe_http` üzerinden gider ([preview.md](../preview.md)).

7. Yanıtsa `replying_to` / `replying_to_status` `reply_to`'ya yalnızca
   kullanıcı adı ve bağlantıyla girer. Ana gönderinin metnindeki baştaki `@kullanıcı` dizisi X'teki gibi
   atılır (`hide_reply_mentions`; geç gelen vx çevirisine de uygulanır). Alıntı bloğunda "Yanıtlanan" satırı
   olmadığı için alıntıda kalır; yalnızca bahsetmeden oluşan yanıt ve `@ad's` gibi kullanım da kalır. Yalnızca kendi tweet'ine yanıt (thread'in devamı) `thread_lookup`
   işaretlenir; yanıt olmayan tweet (thread'in ilki dahil) hiç düzenlenmez. Kart gönderildikten sonra
   `enrich` yanıtlanan tweet'i (`/i/status`) ve iplik konumunu (`/2/thread`, ~1 sn) paralel çeker
   (`ENRICH_TIMEOUT` 4 sn); kart yerinde güncellenir. İstek başarısızsa işaret açık kalır, önbellekteki
   gönderi sonraki paylaşımda yeniden dener.

Alıntı yalnızca ilk seviyedir, alıntının alıntısı çekilmez. Sondaki `t.co` / `pic.x.com` medya bağlantıları
metinden temizlenir (`strip_trailing_media_links`).

### Çeviri kararı (`translate.rs`)

Belirsiz diller (`und`, `zxx`, `mul`, ...) bilinmeyen sayılır. Hedef dil Türkçe ya da İngilizceyse o dildeki
gönderi olduğu gibi kalır. Karta Türkçe, ünlü uyumuna uygun bir çeviri notu eklenir ("İngilizceden çevrildi"
gibi, dil adı için tablo vardır).

## Değişmezler

- X verisi FxTwitter'dan gelir; vxTwitter yedektir ya da `/dönüştür kaynak:` ile ana kaynak olur.
- Eksik sonuç önbelleğe yazılmaz: sonraki paylaşım ana kaynağı yeniden dener.
- Alıntı zinciri tek seviyedir.
- Çeviri yalnızca X'in kendi çevirisidir (sağlayıcı alanı ör. `grok`).
- Avatar emojisi kartı hiç bekletmez (arka planda yüklenir); aynı anda tek yükleme olur, meşgulse kart avatarsız gider. En fazla 1500 `xav_` emojisi tutulur, dolunca en eskisi silinir. Gizli (sensitive) kartta avatar yok. Yetişmeyen avatar zenginleştirmede en fazla 15 sn beklenir, hazır olunca kart düzenlenir (dosya ekli kart hariç). Kalıcı hatada (indirme, tür, Discord reddi) avatar 10 dk denenmez; liste/silme hatası denemeyi engellemez. Portal'dan elle silinen `xav_` emojisi yeniden başlatmaya kadar önbellekte kalır.

## Değiştirirken

- Yeni bütçe: sabiti `twitter.rs` başında tutun ve [ARCHITECTURE.md](../../ARCHITECTURE.md) zaman bütçeleri
  tablosunu güncelleyin.
- Yeni dil adı: `TURKISH_LANGUAGE_NAMES` tablosuna ekleyin, ünlü uyumu testini genişletin.
- Kaynak uçları: `Source::get`; dönüştürme `fx_to_post`, `vx_to_post`.

## Testler

```sh
cargo test --locked twitter
cargo test --locked translate
```
