# Komutlar

## Görev

Slash komutlarını, mesaj ve kullanıcı sağ tık komutlarını kaydeder ve işler: `/dönüştür`, Apps → Yenile, `/gif-yap`,
eğlence oyunları.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `src/commands/mod.rs` | Komut tanımları, kayıt, `/dönüştür` ve **Apps → Dönüştür**, Spotify sayfalama bileşeni. |
| `src/commands/hooks.rs` | Ortak kancalar: `pre_command`/`post_command` günlükleri, panik yakalama, kullanıcıya sabit hata metni. |
| `src/commands/gif.rs` | `/gif-yap` ve **Apps → GIF yap**. |
| `src/commands/steam.rs` | `/steam` (otomatik tamamlamalı Steam araması ─► oyun kartı), `/steamtop` ve `/steamoyuncu` (oyuncu sayıları; bkz. [platforms/steam.md](platforms/steam.md)). |
| `src/commands/letterboxd.rs` | `/letterboxd` (takip, bırak, liste) (akış: `src/letterboxd_feed.rs`). |
| `src/commands/fun.rs` | `/uyum`, **Apps → Uyumumuz**, `/düello`, `/sayı-tahmini`, `/8top`, `/bomba`, `/refleks`, `/fal`. |

## Girdi ve çıktı

Girdi: `CommandInteraction` ve `ComponentInteraction`/modal etkileşimleri (`handler` yönlendirir). Çıktı:
etkileşim yanıtı ya da düzenlemesi. Dönüştürme kartı için `converters::convert_now`.

## Nasıl çalışır

### Kayıt

`register(http, dev_guild)` `ready` olayında arka planda çağrılır ve tanımları global olarak yazar. `DEV_GUILD_ID` tanımlıysa yalnızca o sunucuya yazar (anında görünür, global kayda dokunmaz). Komutlar her yerde, DM'ler
dahil, kullanılabilsin diye `everywhere` yardımcısı hem sunucu hem kullanıcı kurulumu bağlamlarını açar.
Slash adları Türkçe karakter içerir (`dönüştür`, `sayı-tahmini`).

### Kancalar ve panik koruması

`handle` her komut, bileşen ve modal etkileşimini `hooks` ile sarar: önce `pre_command`, işleyici ayrı
`tokio::spawn` görevinde koşar, sonra `post_command` süre ve sonucu loglar. Görev panik ederse
`JoinError` okunur, `telemetry::COMMAND_PANICS` artar ve kullanıcıya gizli sabit bir uyarı gider
(yanıtlanmamışsa ilk yanıt, yanıtlanmışsa takip mesajı). Panik ayrıntısı yalnızca loga yazılır.
Bileşen/modal etiketleri `custom_id`nin ilk parçasıdır (oyun durumu loga sızmaz).

### `/dönüştür` ve mesaj komutu

- Discord slash etkileşiminde yanıtlanan mesajı iletmez. Bu yüzden iki giriş vardır: `link` argümanı (zorunlu seçenek; Discord istemcisi onu otomatik seçtiği için `/dönüştür https://...` şeklinde `link:` yazmadan çalışır) ve
  mesaja sağ tık komutu (hedef mesaj `resolved.messages` içindedir).
- Dönüşüm `converters::convert_now` ile **beklenerek** yapılır. Platform modülü kapalı olsa bile çalışır.
  Rol filtresi, kanal ve thread motor ayarları uygulanır.
- X çevirisi bu akışta açıktır, `auto_translate` kapalı olsa bile. Hedef dil ayardan gelir.
- `kaynak:` seçeneği `vxTwitter (yedek)` değerini alırsa X verisi vxTwitter'dan çekilir.
- Sonuç `ConvertError` ile döner: `Unsupported`, `RoleDenied`, `Busy`, `Failed`. Kullanıcıya sabit,
  sır içermeyen kısa metin gösterilir. Hata metinleri gizli (ephemeral) gider. Yanıt önce ertelenir (defer):
  sunucu kanalında gizli ertelenir ve kart ayrı mesaj olarak gönderilir, DM'de kart etkileşim yanıtı olur.
  Bot kanalı göremiyor ya da yazamıyorsa (`app_permissions`, özel alt başlıkta önbellek üyeliği) kart DM'deki
  gibi yanıt olur. Kanal kartı yine de 403 ile reddederse kart gizli yanıta yazılır (`fallback_only`).
- Etkileşim dönüşümleri 4 eşzamanlı işle sınırlıdır; dolunca anında "meşgul" döner.

### Apps → Sil

- Karta sağ tık → **Apps → Sil**. Kartı paylaşan kişi (`store` kaydı) ya da kanalda Mesajları Yönet izni
  olan üye silebilir; kaydı olmayan bot mesajını (AI yanıtı) yalnızca moderatör siler, botun olmayan
  mesajlar reddedilir. Karar `handler::may_delete_card` / `can_manage_messages` ile verilir.
- Silme başarılıysa kayıt (`forget_author`) temizlenir. Yanıtlar ephemeral'dır. Kartlara 🗑️ tepkisi eklenmez.

### Apps → Yenile

- Karta sağ tık → **Apps → Yenile**. Kartı paylaşan kişi (Sil yetkisiyle aynı kayıt) kendi kartını,
  `OWNER_ID` ile eşleşen bot sahibi her kartı yenileyebilir. Komut menüde herkese görünür.
- `builtin::regenerate` gönderi bağlantısını kayıttaki `source_url`'den alır (özel kartlar — Spotify,
  Twitch, Kick, Letterboxd, Miniflux — `[Link](...)` satırı taşımaz; bağlantısı kaydedilmemiş eski kartlarda alt
  bilgideki `[Link](...)` okunur). Kart üstündeki kullanıcı notu ve spoiler durumu kartın ham JSON'undan okunur;
  komut gönderi önbelleğini atlayıp veriyi yeniden çeker ve kartı **aynı mesajda**
  `PATCH` ile düzenler. Mesaj kimliği değişmediği için gönderen ve silme yetkisi kaydı aynen kalır.
- Taklit kartı kanalın güncel Botgek webhook'uyla düzenlenir. Kartı gönderen webhook silinmiş ya da
  değişmişse (düzenleme 401/404) kart eski adı ve avatarıyla güncel webhook'tan yeniden gönderilir, kayıt
  (`store::move_card`) yeni mesaja taşınır ve eski kart silinir (Mesajları Yönet gerekir).
- Kanal ayarları otomatik akıştaki gibi çözülür (`/dönüştür`'deki zorunlu X çevirisi uygulanmaz).
- Yenileme `/dönüştür` ile aynı eşzamanlılık yuvalarını (`INTERACTION_SLOTS`, 4) kullanır; dolunca "meşgul"
  yanıtı verir. Aynı kartın yenilemeleri `refresh:<mesaj>` kilidiyle sırayla yürür.

### `/gif-yap`

X gönderisindeki videoları ya da GIF'leri bot kendisi animasyonlu WebP'ye çevirip Discord'a dosya olarak yükler
(`builtin/animated_webp.rs`; dış GIF servisi ve yedek yoktur). Kaynak, her video için en yüksek bit hızlı
`video.twimg.com` MP4'üdür (`twitter::gif_sources_for`); çözünürlük korunur, kare hızı 15'e iner, WebP kalitesi 80. 10 saniyeden uzun video kesilmez, reddedilir: önce
FxTwitter'ın bildirdiği süreye, süre yoksa demux'taki kare zamanlarına bakılır. Hedef gönderi sırayla: verilen `link`, linksiz komutta kanaldaki son 25
mesajda bulunan en yeni X bağlantısı ya da bot kartı, mesaj komutunda hedef mesaj. Bot kartında bağlantı
Components V2 metninde durur ve serenity modelinde tutulmadığı için mesaj REST'ten ham JSON olarak okunur.

### `/letterboxd`

- Alt komutlar: `takip kullanıcı:`, `bırak kullanıcı:`, `liste`. Kullanıcı adı ya da profil bağlantısı kabul
  edilir, küçük harfe çevrilir. Takip, komutun yazıldığı kanal içindir. `liste` sunucudaki tüm takipleri
  kanallara göre gruplayıp `n/50` sayacıyla gösterir.
- Yalnızca sunucu kanalında ve sunucu kurulumunda görünür (`contexts: [0]`, `integration_types: [0]`). Bot
  kanalda değilse reddedilir. Varsayılan yetki Sunucuyu Yönet'tir.
- `takip` hesabın akışını çeker: hesap yoksa reddedilir. Mevcut kayıtlar gönderilmez, en yenisinin kimliği
  başlangıç noktası olur. Sunucu başına en fazla 50 takip (`MAX_FOLLOWS_PER_GUILD`).

### Eğlence oyunları (`fun.rs`)

- Etkileşim kimlikleri `fun:` önekiyle başlar. `handle_component` bileşen ve modal etkileşimlerini yönetir.
- Oyun durumu bellektedir: en fazla 500 oyun, 15 dakika yaşam süresi. Yeniden başlatmada kaybolur.
- Yanıtlar ham JSON olarak Discord'a gönderilir (`respond`), çünkü Components V2 tipleri serenity'de yoktur.
- `/uyum` skoru kullanıcı kimliklerinden deterministiktir, sıra fark etmez. `/fal` kişi ve güne göre sabittir,
  Türkiye saatiyle gece yarısı değişir.
- `/düello` ilk iki turu alanı kazanan ilan eder. `/bomba` ve `/düello` botla oynanabilir.

## Değişmezler

- Komut adı sabitleri (`CONVERT_COMMAND`, `GIF_COMMAND`, ...) hem kayıtta hem eşlemede kullanılır. Değiştirirken
  ikisini birlikte değiştirin ve `command_payloads_match_discord_schema` testini güncelleyin.
- Dönüşüm komutları kullanıcı mesajı silmez ve taklit yapmaz. Komutu kullanan kişi `actor` olarak kartın
  silme yetkisini alır.
- Etkileşim yanıtını 3 sn içinde vermek gerekir. Uzun işlerden önce yanıtı erteleyin (`defer`).

## Değiştirirken

Yeni oyun: `fun.rs` içine komut sabiti, tanım (`definitions`), işleyici ve bileşen kimliği öneki ekleyin.
Yeni slash komutu için `definitions` listesine ekleyip `handler` içindeki dağıtımı genişletin.

## Testler

`cargo test --locked commands`.
