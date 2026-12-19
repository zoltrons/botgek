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
| vxTwitter | `api.vxtwitter.com` | Tek yedek, yalnızca veri (çevirisi kullanılmaz). Görüntülenme yok, uzun metin kesik. `/dönüştür kaynak:vxTwitter` ile ana kaynak olur (o zaman yedek FxTwitter'dır). |

Akış (`fetch`, `first_data`, `fx_once`):

1. FxTwitter ve VxTwitter baştan **paralel** istenir. Bir tweet için **tek** Fx isteği atılır
   (`fx_once`): çeviri açıksa dil ekli uç (`/tr` gibi, düz yanıtın üst kümesi), değilse düz uç. İstek
   ayrı görevde yürür ve yanıt `FX_SHARE_TTL` (15 sn) boyunca tweet kimliği ve dile göre paylaşılır (hata paylaşılmaz); kart Vx ile önden gitse de
   zenginleştirme aynı yanıtı bekler, ikinci Fx isteği atılmaz.
2. Fx `PRIMARY_PATIENCE` (150 ms) içinde yanıt vermez ya da hata verirse Vx verisi kartı götürür ve
   sonuç önbelleğe yazılmaz. Hedef: gönderim öncesi hazırlık ~300 ms, kart orijinal mesajın silinme
   eşiğinden (1,2 sn) önce gitsin.
3. Kart gittikten sonra (`enrich`, Fx yanıtı için `FX_TIMEOUT` 8 sn) aynı Fx yanıtından eksik çeviri ve Vx'in
   boşlukları (görüntülenme, topluluk notu, kesilmiş uzun metin; `complete_from_fx`) tamamlanır. Kart
   yalnızca görünen bir şey (metin, çeviri, not) değişirse düzenlenir.
4. Çeviri yalnızca Fx'in (X/Grok) çevirisidir; Fx çeviri döndürmezse kart çevirisiz kalır. İngilizce ve
   Türkçe gönderiler varsayılan akışta çevrilmez, `/dönüştür` İngilizceyi de çevirir.
5. İlk veri 3 sn içinde gelmezse (`FETCH_FIRST_DATA_BUDGET`) vazgeçilir ve orijinal mesaj korunur.
6. Gönderide medya yoksa ve dış bir bağlantı varsa bağlantı önizlemesi kart gönderildikten sonra
   `enrich` içinde paralel eklenir (kritik yolu bekletmez). Süre `LINK_PREVIEW_TIMEOUT` (2 sn),
   başlık 180, açıklama 400 karakter. İstek `safe_http` üzerinden gider ([preview.md](../preview.md)).

7. Yanıtsa `replying_to` / `replying_to_status` `reply_to`'ya yalnızca
   kullanıcı adı ve bağlantıyla girer. Ana gönderinin metnindeki baştaki `@kullanıcı` dizisi X'teki gibi
   atılır (`hide_reply_mentions`; geç gelen çeviriye de uygulanır). Alıntı bloğunda "Yanıtlanan" satırı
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
- Eksik avatar emojisi arka planda yüklenir; kart onu en fazla kart başlangıcından 1 sn sonrasına kadar bekler (`AVATAR_DEADLINE`, metrik `phase.avatar_wait`). Yetişmezse kart avatarsız gider ve bunun için **düzenlenmez**, emoji sonraki paylaşımda hazırdır. Bekleme emoji önbelleğe girince biter; dolu tabloda eski emojiyi silmek ayrı görevde yürür. Yüklemeler tek tek yapılır, sıradaki en fazla 30 sn bekler. Emoji adı `xav_<profil resmi kimliği>` (adresteki `/profile_images/<sayı>/`); kimliksiz avatar emojiye dönüşmez. En fazla 1500 `xav_` emojisi tutulur: en çok paylaşılan 100 hesabın güncel avatarı hiç silinmez (sayaç SQLite `avatar_shares`, en fazla 10.000 hesap), dolunca diğerlerinin en eskisi silinir. Açılışta var olan emojiler okunur (`preload`). Gizli (sensitive) kartta avatar yok. Kalıcı hatada (indirme, tür, Discord reddi) avatar 10 dk denenmez. Portal'dan elle silinen `xav_` emojisi yeniden başlatmaya kadar önbellekte kalır; silme sırası ona gelince Discord 404 döner ve kayıt düşer.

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
