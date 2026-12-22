# Mimari

Botgek tek bir Rust ikilisidir: Discord gateway istemcisi, dönüştürme motoru, yönetim paneli ve SQLite
deposu aynı süreçte çalışır. Bu belge istek yaşam döngüsünü, zaman bütçelerini, önbellek ve eşzamanlılık
modelini ve tasarım kararlarının nedenlerini açıklar.

## Modül haritası

| Yol | Sorumluluk |
| --- | --- |
| `src/main.rs` | Süreç başlangıcı, yapılandırma, gateway ve panelin ayağa kaldırılması. |
| `src/handler.rs` | Mesaj, etkileşim ve tepki olayları; AI tetikleme; orijinal mesajı silme politikası. |
| `src/commands/` | `/dönüştür` slash komutu ve **Apps → Dönüştür** mesaj komutu; `fun.rs` eğlence oyunları (`/uyum`, `/düello`, `/sayı-tahmini`, `/8top`, `/bomba`, `/refleks`, `/fal`). |
| `src/converters/parser.rs` | Desteklenen URL'lerin ayrıştırılması, kanonikleştirme, spoiler ve kullanıcı yorumu. |
| `src/converters/mod.rs` | Dönüşüm kuyruğu, eşzamanlılık sınırları ve etkileşim akışı. |
| `src/converters/builtin/` | Platform dönüştürücüleri, medya, çeviri, önizleme, Render ve güvenli HTTP. |
| `src/settings.rs` | Ayar şeması, kapsam çözümleme, doğrulama, atomik yazma ve göç. |
| `src/store.rs` | Kart–paylaşan kullanıcı kaydı (SQLite, WAL). |
| `src/web/` | Axum API'si, oturum kimlik doğrulaması ve gömülü panel varlıkları. |
| `src/mcp.rs` | `/mcp` MCP Streamable HTTP endpoint'i, Bearer kimlik doğrulaması ve araçları. |
| `src/logs.rs` | MCP için 512 olaylık bellek içi log halkası. |
| `src/ai/` | Groq/Gemini istemcisi: sağlayıcı sıralaması, yedekleme, yanıt bağlamı ve türlü hatalar. |
| `src/policy.rs` | Rol filtresi kararları. |
| `src/telemetry.rs` | Süreç içi sayaçlar ve gecikme histogramı. |
| `src/version.rs` | Derleme zamanında gömülen sürüm künyesi. |

## İstek yaşam döngüsü

1. Gateway olayı `handler`'a düşer. Bot mesajları varsayılan olarak yok sayılır; panelden güvenli,
   impersonation'sız bot dönüşümü açılabilir.
2. Mesajda desteklenen bir bağlantı varsa iş, **32 kapasiteli** dönüşüm kuyruğuna alınır. Kuyruk
   dolduğunda iş sessizce bekletilmez; orijinal mesaj korunarak reddedilir.
3. `parser` platformu, kanonik URL'yi, spoiler işaretini ve kullanıcı yorumunu çıkarır.
4. Ayarlar global → sunucu → kanal sırasıyla çözümlenir. Thread yalnızca parent kanalın ayarını miras
   alır; kategori kapsamı yoktur. Modül kapalıysa dönüşüm yapılmaz.
5. Rol filtresi uygulanır. Boş allowlist erişim vermez; rol sorgusu başarısız olursa etkin filtre erişimi
   reddeder.
6. Platform dönüştürücüsü veriyi getirir. Zenginleştirme (çeviri, alıntı, önizleme, görüntülenme) ayrı
   işlerde ve bütçeyle yürür.
7. Kart Components V2 bileşenleri olarak üretilir ve Discord REST üzerinden gönderilir.
8. Yalnızca gönderim başarılıysa `DELETE_ORIGINAL` etkinse orijinal mesaj silinir ve kart–paylaşan
   eşlemesi SQLite'a yazılır. Sonucu belirsiz bir POST otomatik yeniden gönderilmez.
9. Telemetri sayaçları ve gecikme histogramı güncellenir.

## Zaman bütçeleri

| Aşama | Sınır |
| --- | --- |
| Kart hedefi (veri + medya + gönderim) | **1 sn** |
| Veri geldikten sonra isteğe bağlı zenginleştirme | **650 ms** |
| Hiç veri gelmezse ilk yanıt | **3 sn** |
| Taklit webhook'unun hazır olmasını bekleme | en fazla **200 ms** |
| Discord POST'una ayrılan pay | **250 ms** |
| X bağlantı önizlemesi (toplam) | **500 ms** |
| Kart gönderildikten sonra ek veri (iplik konumu, yanıtlanan X gönderisi; kart sonra düzenlenir) | 4 sn |
| Reddit video birleştirme | **5 sn** (çağırandan iptal sinyali) |
| Genel upstream isteği | 6 sn |
| Medya indirme isteği | 12 sn |

X akışında yedek kaynağa geçiş (hedge) gecikmesi 500 ms'dir. Bu değerler yapılandırılmış sınırlardır;
**ölçülmüş p95 veya RAM garantisi değildir**.

## Eşzamanlılık ve iptal

| Akış | Eşzamanlı iş |
| --- | --- |
| Otomatik mesaj dönüşümü | 8 (kuyruk kapasitesi 32) |
| Native dönüşüm işleyicisi | 16 |
| Etkileşim (`/dönüştür`, mesaj komutu) | 4 |
| Reddit video birleştirme | 2 |
| AI isteği | 2 |

Etkileşimler otomatik kuyruktan ayrı ve küçük bir kapasiteyle sınırlanır; yoğunlukta komut anında
"meşgul" yanıtı alır, kuyruktaki konuşmaların kartları gecikmez. Her dönüşüm kendi görevinde yürür: bir
işteki panik yalnızca o kartı düşürür. Reddit birleştirmeye çağıran taraftan iptal sinyali verilir.

## Önbellek ve istek birleştirme

- Gönderi önbelleği **600 saniye / 512 girdi** ile sınırlıdır. Anahtara kaynak, çeviri, alıntı ve video
  bütçesi dâhildir.
- Eksik X sonucu (çeviri gerekiyordu ama gelmedi ya da yedek vxTwitter verisi kullanıldı) önbelleğe
  yazılmaz: sonraki paylaşım ana kaynağı yeniden dener.
- Aynı anahtara gelen eşzamanlı istekler tek çekimde birleştirilir.
- Başarısız kaynak denemeleri kısa ömürlü (30 sn) bir hata önbelleğinde tutulur.
- NSFW/spoiler kararı kaynak önbelleğine yazılmaz.
- Metrikler önbellek ömrü boyunca eski olabilir.

## X veri kaynağı

X verisi **her zaman FxTwitter'dan** çekilir; kart gönderimi veya webhook taklidi bu katmandan bağımsızdır.

- FxTwitter tek yanıtta tam metni (uzun "note" gönderileri dahil), medyayı, ilk seviye alıntıyı,
  görüntülenme dahil tüm metrikleri ve topluluk notunu verir. Alıntının alıntısı (3. seviye) çekilmez.
- Otomatik çeviri açıksa dil ekli uç (`/tr`) düz yanıtla **paralel** istenir: gönderinin dili yanıt
  gelmeden bilinmez, dil ekli yanıt ise düz yanıtın tamamını içerir. İngilizce/Türkçe gönderide beklenmez
  ve bırakılır; yabancı dilde (kök ya da alıntı) isteklerin başından itibaren **500 ms** beklenir, dolarsa
  kart orijinal metinle gider ve arka planda (`enrich`) güncellenir. Yalnızca X'in Grok çevirisi kullanılır.
- Yedek vxTwitter da baştan paralel istenir. FxTwitter **500 ms** içinde yanıt vermez ya da hata
  verirse kart vxTwitter verisiyle (görüntülenmesiz, uzun metin kesik) gider.
- Hiçbir kaynak ilk veriyi vermezse 3 sn sonra vazgeçilir ve orijinal mesaj korunur.
- `/dönüştür kaynak:vxTwitter` vxTwitter'ı ana kaynak yapar (FxTwitter'ın medyayı, ör. GIF'i bozduğu
  gönderiler için); yedek o zaman FxTwitter'dır.
- X bağlantı önizlemesi kart gönderildikten sonra (`enrich`) çalışır (2 sn zaman aşımı) ve kritik yolu bekletmez.

## Platform motorları

- Tek motor vardır: bot her gönderiyi kendisi çözer ve Components V2 kartını kendisi üretir. Proxy motoru,
  yedek alan adları ve proxy yedeği kaldırılmıştır; kart üretilemezse özgün mesaj olduğu gibi kalır.
- TikTok gönderileri sayfanın gömdüğü `__UNIVERSAL_DATA_FOR_REHYDRATION__` verisinden okunur (yazar,
  doğrulama, açıklama, sayılar, tarih, fotoğraflar ve h264 MP4 seçenekleri). Video adresi yalnızca o
  sayfayı veren isteğin `tt_chain_token` çereziyle ve TikTok Referer'ıyla verildiği için video dosya
  sınırına sığan en iyi h264 seçenekten indirilip mesaja eklenir; indirilemezse kapak gösterilir. Sayfa
  okunamazsa hata dönülür ve özgün mesaj kalır.
- Tumblr önce fxtumblr uyumlu renderer'ı (`FXTUMBLR_DOMAIN`, varsayılan `tpmblr.com`) dener; böylece
  NPF/reblog zinciri ve çoklu medya tek güvenli render görselinde korunur. Renderer erişilemezse public
  OG fallback kullanılır.
- Kick kliplerinin bilgisi `kick.com/api/v2/clips` ucundan, videosu üçüncü taraf `clkick.com` MP4 adresinden gelir.
- Twitch klipleri Twitch web oynatıcısının GraphQL uç noktasından (`gql.twitch.tv`, sitenin public
  istemci kimliği) tek sorguyla okunur: başlık, yayıncı, oyun, izlenme, süre, klipleyen, VOD anı ve
  ~24 saat geçerli imzalı 720p MP4. Video imzanın süresi dolmasın diye mesaja dosya olarak eklenir;
  Discord sınırına ya da süre bütçesine sığmazsa imzalı adres kartta uzaktan oynar. Uç nokta
  belgelenmemiştir; sorgu başarısız olursa public OG önizlemesine düşülür.
- Pixiv eserleri sitenin web istemcisinin `/ajax/illust/{id}` ve `/pages` uç noktalarından okunur:
  başlık, açıklama, etiketler, sanatçı, tarih, beğeni/yer imi/izlenme/yorum ve tüm sayfalar; R-18
  eserler hassas işaretlenir. `i.pximg.net` Pixiv `Referer`'ı olmadan 403 verdiği için görseller aynı
  yolu sunan kendi datacat vekilimizden (`/pximg/`, Referer'ı vekil ekler) gösterilir.
- YouTube topluluk gönderileri gönderi sayfasının (`hl=en`) `ytInitialData` nesnesindeki
  `backstagePostRenderer`'dan okunur: kanal, bağlantıları korunmuş metin, tam beğeni sayısı, görsel(ler),
  paylaşılan video ve anket. YouTube yalnızca göreli tarih verdiği için kart zamanı yaklaşıktır.
- YouTube Shorts bilgileri `/watch` sayfasından okunur; video üçüncü taraf `xyyoutube.com` adresinden uzaktan
  oynar. Kart, servis videoyu hazırlayana kadar bekler; servis yanıt vermezse özgün mesaj kalır.
- Facebook gönderileri botun kendi User-Agent'ıyla alınan hafif sayfanın OpenGraph etiketlerinden
  (metin, `og:title` önekindeki izlenme/tepki sayıları, kapak, `og:url`'deki sayfa adı) okunur; video
  ve reel'lerde gömme oynatıcı (`/plugins/video.php`) sayfa adını ve imzalı MP4'ü verir. Tarayıcı
  User-Agent'ı 2 MB'ı aşan tam uygulamayı döndürür.
- Bu üç uç nokta belgelenmemiştir; okunamazlarsa public OG önizlemesine düşülür.
- Letterboxd kartları herkese açık sayfalardan kurulur. Film kartı (yeşil) JSON-LD'den posteri,
  Letterboxd ortalamasını yıldız ve oy sayısıyla, slogan, açıklama, tür/süre/ülke, oyuncuları ve
  Letterboxd / Fragman / IMDb / TMDB butonlarını gösterir. İnceleme kartı (turuncu) kullanıcının
  yıldızlarını, kalbini, izleme tarihini, yeniden izlemeyi, beğeni sayısını ve metni gösterir;
  spoiler uyarılı incelemelerde metin `||…||` arkasındadır. Profil kartı (mavi) HTML'den görünen
  adı, `@kullanıcı`yı, rozeti (Pro/Patron/HQ), bio'yu, istatistikleri (film / bu yıl / liste /
  takip / takipçi), konumu, harici bağlantıları, favori filmleri ve son etkinliği gösterir.
  Cloudflare, profil ve numaralı inceleme sayfalarını sıradan User-Agent'lara 403 ile kapatır;
  istekler Discord'un bağlantı botu tanıtıcısıyla (sonuna botun kendi adı eklenerek) yapılır.
  Sayfa yine okunamazsa inceleme kartı, sahibini bağlantısıyla belirten film kartına düşer.
  `boxd.it` kısa linkleri varılan adresten hedefe çözülür.
- Kartta X GIF'leri vxTwitter gifconvert üzerinden animasyonlu AVIF bağlantısına dönüştürülür; ffmpeg
  yoktur. `/gif-yap` ise videoyu bot içinde (OpenH264 + libwebp) animasyonlu WebP'ye çevirip yükler. Görseller ve GIF'ler doğrudan CDN bağlantılarıdır; X görsellerinde `name=orig` kullanılır.
- Reddit videolarında video ve ses saf Rust ile MP4'e birleştirilir. Başarısızlıkta uzak, sessiz video
  korunur.

## Önizleme güvenliği

X bağlantı önizlemesi ve OG tabanlı adaptörler yalnızca public HTTP(S), 80/443 portları ve doğrulanan DNS
adreslerine gider:

- Özel, loopback, link-local, multicast ve dokümantasyon adresleri reddedilir.
- Yönlendirmeler yeniden doğrulanır; en fazla 3 yönlendirme izlenir.
- İstek ortam proxy'sini kullanmaz (`.no_proxy()`).
- Medya URL'lerinin sözdizimi ve DNS'i yayın öncesi kontrol edilir; bu, gelecekte oynatılabilirlik
  garantisi değildir.

## Render ve kalıcılık

- Native kartlar Discord Components V2 kullanır; klasik embed fallback'i veya kart stili seçimi yoktur.
  Tek istisna mağaza ürün kartıdır (Amazon/Trendyol/Hepsiburada): kullanıcı kararıyla klasik embed
  (`CustomCard.embed`, bkz. `docs/modules/platforms/shop.md`).
- Özel emoji alanları boş bırakılırsa Unicode varsayılan kullanılır; özel emoji seti olmayan
  kurulumlar da kart üretebilir.
- `settings.json` yazımı aynı dizinde geçici dosya, flush ve atomik replacement ile yapılır. WebUI
  kayıtları seri işlenir; disk işlemi async worker'ı bloklamaz.
- Bozuk ayar dosyası varsayılan erişim politikasıyla başlatılmaz: dosya düzeltilmeli veya sağlam yedek
  geri konmalıdır. Göç öncesi yedek alınamıyorsa göç durur.
- SQLite WAL kullanır; işlemler sınırlı blocking worker üzerinden yürür. Kart kayıtları 200.000 girdiyle
  sınırlıdır ve budanır.
- SQLite açılamazsa bellek içi fallback loglanır ve readiness başarısız olur; bu kalıcı çalışma sayılmaz.

## WebUI ve kimlik doğrulama

- Panel gömülü varlıklarla servis edilir; ayrı bir frontend sunucusu yoktur.
- `ADMIN_TOKEN` 32–512 karakter olmalıdır. Token yoksa/geçersizse panel açılmaz; bot çalışmaya devam eder.
- Oturum 8 saat sürer; rastgele 64 karakterlik kimlik, `HttpOnly` ve `SameSite=Strict` çerez kullanılır.
  Yeniden başlatma tüm oturumları iptal eder.
- Durum değiştiren istekler `X-Botgek-Request: 1` başlığı ister; CORS açılmamıştır. Token sabit zamanlı
  karşılaştırılır ve yanıtlarda/loglarda görünmez.
- İstemci adresi başına 60 saniyede 20 başarısız girişten sonra giriş reddedilir; izlenen adres tablosu
  1024 girdiyle sınırlıdır. Eşzamanlı oturum sayısı 64'tür. İstemci adresi `X-Forwarded-For`'un son
  girdisidir: `WEB_TRUSTED_PROXIES` tanımlıysa yalnızca listedeki proxy'lerden, tanımsızsa her
  yerel/özel bağlantıdan alınır.
- Uygulama TLS sonlandırmaz; uzak erişimde HTTPS ters proxy veya SSH tüneli gerekir.

## MCP teşhis sunucusu

- WebUI ile aynı Axum sunucusunda `/mcp` yolunda **Streamable HTTP** MCP endpoint'i yayınlanır; ayrı
  port, container veya servis yoktur. Yalnızca `POST` kabul edilir.
- `MCP_TOKEN` 32–512 karakter olmalı ve `ADMIN_TOKEN`'dan farklı olmalıdır. Token tanımsız/geçersizse
  endpoint **503** döner; panel ve Discord botu etkilenmez. Bearer token sabit zamanlı karşılaştırılır.
- İstekte `Origin` varsa `Host` ile aynı olmalıdır (DNS rebinding koruması). Modern
  `2026-07-28` (`server/discover`) ve eski `initialize` akışları desteklenir.
- Araçlar: `bot_status`, `bot_metrics`, `bot_logs`, `settings_get`, `settings_patch`,
  `discord_overview`, `db_stats`, `db_query`, `convert_preview`.
- `db_query` tek bir salt okunur `SELECT`/`WITH` çalıştırır (en fazla 200 satır); `settings_patch`
  kalıcıdır ve botu anında etkiler; `convert_preview` Discord'a mesaj göndermez.
- `bot_logs` süreç ömrüyle sınırlı 512 olaylık bellek halkasından okur; diske yazılmaz ve hassas veri
  ayrıştırması yapmaz.

Kurulum, istemci kaydı ve çağrı örnekleri: [MCP.md](MCP.md).

## AI ve çeviri

- AI sohbeti yalnızca `GROQ_API_KEY` ya da `GEMINI_API_KEY` varsa ve `ai_chat` modülü açıksa çalışır. Bot
  etiketlendiğinde veya botun mesajına yanıt verildiğinde tetiklenir; bot mesajları AI'ı tetiklemez.
- Metin istekleri önce Groq'a (`ai.model`, varsayılan `openai/gpt-oss-120b`) gider; model güncel bilgi
  gerektiğinde `browser_search` aracıyla kendisi arar ve atıf işaretleri (`【1†L4-L6】`) yanıttan
  temizlenir. Görselli istekler önce Gemini'ye (`gemini-3.5-flash-lite`) gider, çünkü Groq modelleri
  görsel okuyamaz. Herhangi bir hatada (ağ, zaman aşımı, 401, 404, 429, 5xx, boş yanıt) diğer sağlayıcı bir kez denenir. Yalnızca anahtarı tanımlı sağlayıcılar kullanılır; Groq tek başınayken
  görseller istemden çıkarılır.
- İstek yalnızca bir `system` ve bir `user` mesajı içerir. Bağlam (`src/ai/discord.rs`) kullanıcı
  mesajına eklenir: yanıtlanan mesaj (en fazla 1.500 karakter, embed metinleri dahil), ondan geriye
  en fazla 4 mesajlık yanıt zinciri ve kullanıcının ya da yanıtlanan mesajın görselleri (en fazla 3).
  Bu biçim, `assistant` turuyla başlayan sohbetleri reddeden model şablonlarıyla uyumludur. Görsel
  varsa içerik metin + `image_url` parçalarına dönüşür. Yalnızca etiket atılıp bir mesaja
  yanıt verilirse bot o mesaja yorum yapar.
- En az veri ilkesi: istekte `user` alanı yoktur; konuşanlar ve metindeki etiketler istek içinde
  tutarlı takma adlara (`Kullanıcı`, `Kişi A`…), rol/kanal etiketleri `@rol` / `#kanal`
  yer tutucularına çevrilir; dosya adları gönderilmez. Görseller yalnızca Discord alan adlarından,
  medya vekilinden en uzun kenarı 1.024 px'e küçültülmüş WebP kopya olarak indirilir ve `data:`
  adresi olarak gömülür; sağlayıcı Discord bağlantısını görmez. Groq istemi varsayılan olarak
  saklamaz. Gemini'nin ücretsiz katmanı istemleri (görseller dahil) Google'ın ürün geliştirmesinde
  kullanabilir; bu yüzden görsel yalnızca Gemini anahtarı tanımlıysa gönderilir.
- Sunucunun bot tarafından kullanılabilen (rol kısıtsız, etkin) en fazla 60 özel emojisi sistem
  istemine `:ad:` olarak yazılır; model yalnızca gerçekten uyduğunda en fazla bir tane kullanmaya
  yönlendirilir. Modelin yazdığı `:ad:` kodları gönderimden önce `<:ad:id>` biçimine çevrilir; bir
  yanıtta ikiden fazla özel emoji varsa fazlası atılır. Emoji güncellemeleri `GUILD_EMOJIS_AND_STICKERS` intent'iyle önbelleğe yansır.
- Groq'ta `reasoning_effort: "low"` ve `include_reasoning: false` ile düşünme kısa tutulur ve yanıta
  katılmaz; `max_tokens` 2.048'dir çünkü reasoning modellerinde bütçe düşünmeyi de kapsar. Bütçe düşünmeye giderse (`finish_reason: "length"`, boş
  içerik) ya da sağlayıcı yanıtın ortasında koparsa yarım metin kanala yazılmaz.
- Hatalar türlüdür (`AiError`): kullanıcıya gösterilen bildirim türden seçilir, ayrıntı yalnızca loga
  yazılır.
- Kullanıcı başına 3 saniye bekleme, süreç genelinde 2 eşzamanlı istek sınırı vardır. İstem 8.000
  karakterle, yanıt 8.000 karakter ve 1 MiB ile sınırlıdır.
- X otomatik çevirisinin hedef dili panelden `tr`, `en`, `de` veya BCP-47 uyumlu başka bir kod olarak
  seçilebilir.
- Kart dönüşümü ve AI sohbeti aynı rol filtresi politikasını kullanır.

## Hata semantiği

- Orijinal mesaj yalnızca başarılı gönderimden sonra silinir. Sonucu belirsiz Discord POST'u otomatik
  yeniden gönderilmez; orijinal korunur ve hata loglanır.
- 429 bekleme süresi kısaltılmaz.
- Kapasite dolduğunda orijinal mesaj korunur.
- Kaynak yavaşladığında kart mevcut yedek veriyle gönderilir.
- Reddit video birleştirme başarısız olursa sessiz uzak video korunur.
- Başarısız veya eksik önkoşullu testler başarılı gibi gösterilmez.
