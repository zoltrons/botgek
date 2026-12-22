# Steam

## Görev

Steam uygulama bağlantılarını (`store.steampowered.com`, `steamcommunity.com`, `steamdb.info` `/app/{id}`) ve
`/steam` komutunun seçtiği oyunu Components V2 oyun kartına, haber/duyuru bağlantılarını haber kartına çevirir.
Oyun kartı: inceleme özeti, şu an oynayan, künye,
güncel fiyat ve indirim, SteamDB fiyat geçmişinden son indirim, indirim sıklığı ve en düşük fiyat.
Küçük resim kareye en yakın `hero_capsule` (374×448; V2 aksesuarı kare kırpar), yoksa
`library_capsule_2x` / `library_capsule` / `main_capsule`.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `builtin/steam.rs` | Veri çekme, alım bilgisi (en düşük fiyat, son 12 aydaki indirimler), kart, mağaza araması. |
| `builtin/steam_players.rs` | `/steamtop` ve `/steamoyuncu` kartları. |
| `builtin/steam_news.rs` | Haber/duyuru kartı: olay verisi, BBCode → markdown, özet. |
| `commands/steam.rs` | `/steam oyun:` (otomatik tamamlama + dönüştürme), `/steamtop`, `/steamoyuncu oyun:`. |

## Girdi ve çıktı

`steam::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2). `post.text` oyunda geçmiş
satırları (geçmiş yoksa boş), haberde gövdenin tamamıdır. `steam::search(client, term)`: mağaza araması.

## Nasıl çalışır

- Parser her üç alan adını `https://store.steampowered.com/app/{id}/` kanonik adresine indirger.
- Üç istek paralel, Türkiye mağazası (`TR`, ABD doları) ve Türkçe:
  - `IStoreBrowseService/GetItems` (anahtarsız): ad, Türkçe açıklama (varsa), geliştirici, çıkış, platform,
    Steam Deck, inceleme özeti (Türkçe etiket), görseller, güncel fiyat, indirimin bitişi. Başarısızsa kart çıkmaz.
  - `IStoreService/GetTagList`: etiket adları, süreç boyunca bir kez. İçerik uyarısı etiketleri (Çıplaklık,
    Cinsel İçerik, Vahşet, Şiddet) tür satırına girmez.
  - `ISteamUserStats/GetNumberOfCurrentPlayers`: şu an oynayan.
- Fiyat geçmişi: SteamDB `api/GetPriceHistory/?appid=&cc=tr`, datacat vekiliyle (SteamDB doğrudan isteğe 403
  döner). Yalnızca fiyatı olan oyunda istenir (ücretsiz/çıkmamış oyun vekilin paylaşımlı kotasından yemez).
  Anonim geçmiş ~2 yıldır; kart "son 2 yılın en düşüğü" der, "tüm zamanlar" demez.
  - SteamDB vekili dönem dönem engeller; datacat engellenen isteği tarayıcı kotası için **60 sn'ye kadar
    sırada bekletir**. Bu yüzden istek tek seferdir (`x-render: off`, yeniden deneme yok: her deneme aynı
    kotadan yer), zaman aşımı 75 sn'dir ve kartın beklemesinden bağımsız arka plan görevinde koşar (oyun başına
    tek uçuş, `IN_FLIGHT`). Kısa zaman aşımı isteği yarıda keser; vekil logunda "Canceled" görünür.
  - Kart geçmişi en çok 2,5 sn bekler. Gelmezse kart geçmiş satırları olmadan gider ve geçmiş gelince **aynı
    mesaj düzenlenir** (`steam::needs_enrichment` / `steam::enrich`, ortak zenginleştirme akışı).
  - Başarılı geçmiş 3 sa, başarısızlık 10 dk süreç içinde önbelleklenir. Önbellekteki geçmiş eskiyse Steam'in
    güncel fiyatı son nokta olarak eklenir.
- Kart: kapalı hâlinde yalnızca karar verdiren bilgi durur. Bölüm (`##` düz başlık; `-#` künye: geliştirici ·
  çıkış · Erken Erişim; beğeni satırı: kalın Steam etiketi, yüzde, oynayan sayısı; sağda kütüphane kapağı),
  açıklama (240 karaktere sığmıyorsa ilk 160'taki cümle sonuna dek), `#` fiyat, indirim satırı (üstü çizili eski
  fiyat, yüzde, `<t:…:R> bitiyor`). Ayraç yoktur. "Ayrıntılar" açılır bölümünde önce geçmiş satırları durur:
  "Son indirim: %70 (17 Ara 2026)", "Son 1 yılda: 9 kez indirime girdi", "En düşük fiyat: $13.49 (son 2 yılda)"
  ya da tek satır "Son 2 yılda hiç indirime girmedi"; altında inceleme sayısı, tür (en çok 3), platform ve Steam
  Deck. Altta "Steam'de aç" + "SteamDB"; başlık bağlantı değildir. Ücretsiz oyunda `# Ücretsiz`; çıkmamış oyunda
  fiyat bölümü yok, künyede "Çıkış: …".

## Haber ve duyurular

- Bağlantılar: mağaza haberi `store.steampowered.com/news/app/{id}/view/{olay}` ve topluluk duyurusu
  `steamcommunity.com/games/{id}/announcements/detail/{duyuru}`; sorgu (`?l=english`) atılır.
- `store.steampowered.com/events/ajaxgetpartnerevent/?appid=&event_gid=|announcement_gid=&lang_list=21_0`
  (anahtarsız): Türkçe çeviri varsa o, yoksa İngilizce gelir. Oyunun adı paralel `GetItems`'tan.
- Kart: `##` düz başlık (bağlantıyı buton taşır), `-#` künye (oyun · tür · tarih), kapak görseli
  (`jsondata.localized_capsule_image`, Türkçe > İngilizce; yoksa gövdedeki ilk görsel), gövdenin ilk
  ~400 karakteri, devamı "Devamını göster" açılır bölümünde, "Steam'de aç" + "Oyun sayfası". Gövde 3200 karakteri
  aşarsa bölümün sonuna "Devamını oku" (`rtext:` + `steam_news::compact_path`) gelir: tamamı Reddit'teki gibi
  yalnız tıklayana görünen sayfalarda okunur (`pager::text_page`, `post.text`).
- Tür: 12 yama notları, 13 güncelleme, 14 büyük güncelleme, 28 haber, diğerleri duyuru.
- BBCode: başlıklar kalın satır, `[b]/[i]/[u]/[strike]`, `[url]`, `[list]/[*]`, `[spoiler]`; görsel, video,
  tablo atlanır; bilinmeyen köşeli parantez metin olarak kalır; düz metin kaçışlanır.

## `/steam`

`oyun` seçeneği otomatik tamamlamalıdır: 2+ karakterde mağaza araması (2,2 sn bütçe) en çok 10 öneri verir,
değer `app:{id}`. Öneri seçilmeden yazılan metin aranır, ilk sonuç kullanılır; yapıştırılan Steam bağlantısı
doğrudan açılır. Kart `/dönüştür` ile aynı yoldan (`commands::convert_for_command`) gider. Otomatik
tamamlama kanca/loga girmez.

## `/steamtop` ve `/steamoyuncu`

- `/steamtop`: `ISteamChartsService/GetGamesByConcurrentPlayers` (anahtarsız, resmî) ilk 10'u; oyun adı, anlık
  oyuncu ve `peak_in_game` (SteamDB'nin 24 saatlik zirvesiyle aynı sayı).
- `/steamoyuncu oyun:`: anlık sayı Steam'den, 24 saatlik ve tüm zamanların zirvesi SteamDB `/app/{id}/charts/`
  sayfasından (datacat, `x-render: off`). İstek oyun başına tektir, arka planda 75 sn'ye kadar
  sürer; komut en çok 20 sn bekler. Sonuç da başarısızlık da 10 dk önbellektedir. SteamDB gelmezse kart anlık sayıyla gider. Sayfada
  Twitch izleyicilerinin de aynı adlı zirveleri vardır: yalnızca "players right now"ı izleyen iki madde okunur.
- Seçenek ve otomatik tamamlama `/steam` ile ortaktır. Yanıt ertelenir, sonra V2 kartla düzenlenir.

## Değiştirirken

Steam API alanları `read_item`'da, SteamDB biçimi `read_history`'de okunur; örnekler testlerde gerçek
yanıtlardan kısaltılmıştır. Kart görünümü değişince `live_steam_cards` testini `STEAM_OUT=<klasör>` ile
çalıştırıp JSON'u Discord taklidinde inceleyin.

## Testler

`cargo test --locked steam` (parser, okuma, kart, haber, komut). Ağ: `cargo test --locked live_steam -- --ignored`.
