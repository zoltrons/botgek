# Steam

## Görev

Steam uygulama bağlantılarını (`store.steampowered.com`, `steamcommunity.com`, `steamdb.info` `/app/{id}`) ve
`/steam` komutunun seçtiği oyunu Components V2 oyun kartına, haber/duyuru bağlantılarını haber kartına çevirir.
Oyun kartı: inceleme özeti, şu an oynayan, künye,
güncel fiyat ve indirim, SteamDB fiyat geçmişinden en düşük fiyat, indirim sıklığı ve fiyat grafiği.
Küçük resim kareye en yakın `hero_capsule` (374×448; V2 aksesuarı kare kırpar), yoksa
`library_capsule_2x` / `library_capsule` / `main_capsule`.

## Dosyalar

| Dosya | İçerik |
| --- | --- |
| `builtin/steam.rs` | Veri çekme, alım bilgisi (en düşük fiyat, son 12 aydaki indirimler), kart, mağaza araması. |
| `builtin/steam_news.rs` | Haber/duyuru kartı: olay verisi, BBCode → markdown, özet. |
| `builtin/steam_chart.rs` | Fiyat geçmişi PNG'si (tiny-skia + skrifa). |
| `src/assets/inter-medium-subset.ttf` | Grafik yazıları için Inter alt kümesi (ASCII + Türkçe harfler), OFL 1.1 (`Inter-OFL.txt`). |
| `commands/steam.rs` | `/steam oyun:` (otomatik tamamlama + dönüştürme). |

## Girdi ve çıktı

`steam::fetch(client, &ParsedPost) -> Result<BuiltinPost, String>`: `CustomCard` (V2), grafik
`CustomCard.files` ile ek olarak gider (`attachment://steam-fiyat-gecmisi.png`, `render::resolve_media`
mesaja ekler). `steam::search(client, term)`: mağaza araması.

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
  - Kart geçmişi en çok 2,5 sn bekler. Gelmezse kart grafiksiz gider ve geçmiş gelince **aynı mesaj grafikle
    düzenlenir** (`steam::needs_enrichment` / `steam::enrich`, ortak zenginleştirme akışı; düzenleme yeni
    eki `render::with_card_files` ile yükler).
  - Başarılı geçmiş 3 sa, başarısızlık 10 dk süreç içinde önbelleklenir. Önbellekteki geçmiş eskiyse Steam'in
    güncel fiyatı son nokta olarak eklenir.
- Kart: bölüm (`##` düz başlık; inceleme satırı: kalın Steam etiketi, yüzde, kısaltılmış inceleme ve oynayan
  sayısı (`289 B`, `3.320`); `-#` künye: geliştirici · çıkış · platform · Deck; en çok 3 etiket; sağda
  kütüphane kapağı), açıklama (320 karakter), ayraç, `#` fiyat, indirim satırı (üstü çizili eski fiyat, yüzde,
  `<t:…:R> bitiyor`, en düşükteyse kalın "son 2 yılın en düşüğü"), `-#` alım bilgisi ("Son 2 yılın en düşüğü
  $2.06 (%75, 24 Kas 2026) · son 12 ayda 8 indirim"), grafik, ayraç, "Steam'de aç" + "SteamDB". Başlık
  bağlantı değildir: bağlantıyı buton taşır. Hiyerarşi iki başlık boyutuyla: ad `##`, fiyat `#`.
  Ücretsiz oyunda `# Ücretsiz`; çıkmamış oyunda fiyat bölümü yok, künyede "Çıkış: …".
- Grafik 1100×360: basamaklı çizgi, tam fiyat mavi, indirimli dönemler yeşil, kesikli yeşil en düşük fiyat,
  taban sıfır (indirimin derinliği görünsün), ay işaretleri (ocak yılı yazar). Dikdörtgenler yol olarak
  doldurulur (`Pixmap::fill_rect`'in yumuşatma yolu piksel altı genişlikte `debug_assert`'e takılıyordu);
  çizim yine de `catch_unwind` içindedir, panikte kart grafiksiz gider.

## Haber ve duyurular

- Bağlantılar: mağaza haberi `store.steampowered.com/news/app/{id}/view/{olay}` ve topluluk duyurusu
  `steamcommunity.com/games/{id}/announcements/detail/{duyuru}`; sorgu (`?l=english`) atılır.
- `store.steampowered.com/events/ajaxgetpartnerevent/?appid=&event_gid=|announcement_gid=&lang_list=21_0`
  (anahtarsız): Türkçe çeviri varsa o, yoksa İngilizce gelir. Oyunun adı paralel `GetItems`'tan.
- Kart: `##` düz başlık (bağlantıyı buton taşır), `-#` künye (oyun · tür · tarih · olumlu oy · yorum), kapak görseli
  (`jsondata.localized_capsule_image`, Türkçe > İngilizce; yoksa gövdedeki ilk görsel), 450 karakterlik
  özet (paragraf sınırından; arkası kesilen ara başlık atılır), "Haberi oku" + "Oyun sayfası".
- Tür: 12 yama notları, 13 güncelleme, 14 büyük güncelleme, 28 haber, diğerleri duyuru.
- BBCode: başlıklar kalın satır, `[b]/[i]/[u]/[strike]`, `[url]`, `[list]/[*]`, `[spoiler]`; görsel, video,
  tablo atlanır; bilinmeyen köşeli parantez metin olarak kalır; düz metin kaçışlanır.

## `/steam`

`oyun` seçeneği otomatik tamamlamalıdır: 2+ karakterde mağaza araması (2,2 sn bütçe) en çok 10 öneri verir,
değer `app:{id}`. Öneri seçilmeden yazılan metin aranır, ilk sonuç kullanılır; yapıştırılan Steam bağlantısı
doğrudan açılır. Kart `/dönüştür` ile aynı yoldan (`commands::convert_for_command`) gider. Otomatik
tamamlama kanca/loga girmez.

## Değiştirirken

Steam API alanları `read_item`'da, SteamDB biçimi `read_history`'de okunur; örnekler testlerde gerçek
yanıtlardan kısaltılmıştır. Kart görünümü değişince `live_steam_cards` testini `STEAM_OUT=<klasör>` ile
çalıştırıp JSON ve PNG'yi Discord taklidinde inceleyin.

## Testler

`cargo test --locked steam` (parser, okuma, kart, grafik, haber, komut). Ağ: `cargo test --locked live_steam -- --ignored`.
