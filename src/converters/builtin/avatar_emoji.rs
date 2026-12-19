//! X kartında yazar adının önünde emoji boyutunda profil resmi.
//!
//! Discord metne resim koymaz; tek minik yol, avatarı botun **uygulama emojisi** olarak
//! yükleyip `<:xav_…:id>` diye yazmaktır. Yükleme kartı beklemez: [`start`] arka planda başlatır,
//! yetişmezse kart avatarsız gider ve bunun için **düzenlenmez**; emoji sonraki paylaşımda hazırdır.
//!
//! Kalıcılık: en çok paylaşılan [`PINNED`] hesabın güncel avatar emojisi hiç silinmez (kart
//! simgeleri gibi hep hazır); diğerleri [`LIMIT`] dolunca en eskiden başlayarak dönüşümlü silinir.
//! Paylaşım sayacı SQLite'ta tutulur (`avatar_shares`), yeniden başlatmada kaybolmaz.
//!
//! Hız sınırı: aynı anda tek yükleme yapılır, sıradakiler arka planda en fazla [`UPLOAD_WAIT`]
//! bekler. Discord 429 dönerse serenity bekleyip yeniden dener; bu yalnızca emoji rotasını
//! yavaşlatır, mesaj gönderimini değil.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base64::Engine as _;
use serenity::all::{EmojiId, Http};
use tracing::{debug, warn};

use super::model::BuiltinPost;
use crate::converters::parser::Platform;

const PREFIX: &str = "xav_";
/// Uygulama başına 2000 emoji sınırı var; kart simgeleri (`:verified:` vb.) için pay bırakılır.
const LIMIT: usize = 1500;
/// Discord emoji görseli üst sınırı.
const MAX_BYTES: u64 = 256 * 1024;
/// Hiç silinmeyen avatar emojisi sayısı (en çok paylaşılan hesaplar).
const PINNED: i64 = 100;
/// Yükleme sırası için arka planda en uzun bekleme.
const UPLOAD_WAIT: Duration = Duration::from_secs(30);
/// Yüklenemeyen avatarın yeniden denenmeden önce bekleyeceği süre.
const FAILED_TTL: Duration = Duration::from_secs(600);

#[derive(Default)]
struct State {
    loaded: bool,
    /// Emoji adı → kimlik. Kimlik bir snowflake olduğu için en küçüğü en eskisidir.
    emojis: HashMap<String, EmojiId>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static UPLOAD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
/// Yüklenemeyen avatar adları: kalıcı hatada (boyut, tür, ret) her kart yeniden denemesin.
static FAILED: LazyLock<moka::sync::Cache<String, ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(1024)
        .time_to_live(FAILED_TTL)
        .build()
});

/// Avatar adresinden emoji adı: `/profile_images/<kimlik>/` içindeki sayısal kimlik. Her yeni
/// profil resmi yeni kimlik alır; boyut ekleri (`_normal`, `_200x200` …) aynı kimliği paylaşır.
/// Kimliksiz adres emojiye dönüşmez (kart avatarsız çizilir).
fn emoji_name(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/profile_images/")?;
    let (id, _) = rest.split_once('/')?;
    // Discord emoji adı en çok 32 karakter: önek 4, snowflake 19 basamak.
    (!id.is_empty() && id.len() <= 28 && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{PREFIX}{id}"))
}

/// Gönderinin emojiye dönüşebilen avatar adresi.
fn avatar_url(post: &BuiltinPost) -> Option<&str> {
    post.author
        .avatar
        .as_deref()
        .filter(|url| emoji_name(url).is_some())
}

/// Önbellekteki avatar emojisi (`<:ad:id>`); yoksa `None`. Ağ çağrısı yapmaz.
pub fn cached(url: &str) -> Option<String> {
    let name = emoji_name(url)?;
    let id = *STATE.lock().ok()?.emojis.get(&name)?;
    Some(format!("<:{name}:{id}>"))
}

/// Avatar yakında kalıcı hatayla yüklenemedi mi?
fn failed(url: &str) -> bool {
    emoji_name(url).is_some_and(|name| FAILED.contains_key(&name))
}

/// Kart zincirindeki gönderiler: gönderi, alıntısı ve iç içe alıntı.
fn chain(post: &BuiltinPost) -> impl Iterator<Item = &BuiltinPost> {
    std::iter::successors(Some(post), |post| post.quote.as_deref()).take(3)
}

/// Kartta görünecek X avatarları: (küçük harfli hesap adı, adres). Gizli bir gönderi kendisini ve
/// altındaki alıntıları gizler.
fn shown_avatars(post: &BuiltinPost) -> Vec<(String, String)> {
    if post.platform != Platform::Twitter {
        return Vec::new();
    }
    chain(post)
        .take_while(|post| !post.sensitive)
        .filter_map(|post| {
            let url = avatar_url(post)?;
            Some((post.author.handle.to_lowercase(), url.to_string()))
        })
        .collect()
}

/// Bu kart için yüklenmesi gereken avatarlar: görünecek, önbellekte yok, yakında başarısız olmamış.
fn pending_urls(shown: &[(String, String)]) -> Vec<String> {
    let mut urls: Vec<String> = shown
        .iter()
        .map(|(_, url)| url.clone())
        .filter(|url| cached(url).is_none() && !failed(url))
        .collect();
    urls.dedup();
    urls
}

/// Yüklemeyi ayrı görevde başlatır: bekleme süresi dolsa da POST yarıda kesilmez (kesilseydi
/// Discord'da kaydı tutulmayan bir emoji kalabilirdi). Görev emoji önbelleğe girince biter; yer
/// açma (eski emojiyi silme, ~300 ms) kartın beklediği yolda durmaz, izni tutan ayrı görevde
/// yürür, böylece yükleme ve silmeler yine tek tek yapılır.
fn spawn_upload(
    http: Arc<Http>,
    client: reqwest::Client,
    url: String,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(err) = upload(&http, &client, &url).await {
            warn!("Avatar emojisi yüklenemedi ({url}): {err}");
            return;
        }
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) = evict_oldest(&http).await {
                warn!("Eski avatar emojisi silinemedi: {err}");
            }
        });
    })
}

/// Kartın avatar paylaşımlarını sayar ve eksik emojileri (gönderi ve alıntılar) arka planda sırayla
/// yükler. Yüklenecek avatar varsa yükleme görevini döndürür: çağıran kartı bir süre bekletebilir,
/// görev bırakılsa da yükleme sürer.
pub fn start(
    http: Arc<Http>,
    client: &reqwest::Client,
    post: &BuiltinPost,
) -> Option<tokio::task::JoinHandle<()>> {
    let shown = shown_avatars(post);
    if shown.is_empty() {
        return None;
    }
    let urls = pending_urls(&shown);
    // Sayaç yazımı yüklemeyi geciktirmesin.
    tokio::spawn(crate::store::blocking(move || {
        for (handle, url) in shown {
            if let Some(name) = emoji_name(&url).filter(|_| !handle.is_empty()) {
                crate::store::record_avatar_share(&handle, &name);
            }
        }
    }));
    if urls.is_empty() {
        return None;
    }
    let client = client.clone();
    Some(tokio::spawn(async move {
        for url in urls {
            let Ok(Ok(permit)) = tokio::time::timeout(UPLOAD_WAIT, UPLOAD.acquire()).await else {
                return;
            };
            if cached(&url).is_none() {
                let _ = spawn_upload(http.clone(), client.clone(), url, permit).await;
            }
        }
    }))
}

/// Bot açılınca var olan avatar emojilerini okur: yeniden başlatmadan sonraki ilk kartlar da
/// avatarla çizilsin.
pub fn preload(http: Arc<Http>) {
    tokio::spawn(async move {
        if let Err(err) = load_existing(&http).await {
            warn!("Avatar emojileri okunamadı: {err}");
        }
    });
}

async fn upload(http: &Http, client: &reqwest::Client, url: &str) -> Result<(), String> {
    load_existing(http).await?;
    if cached(url).is_some() {
        return Ok(());
    }
    let name = emoji_name(url).ok_or("avatar adresinde profil resmi kimliği yok")?;
    // Buradan sonraki hatalar avatarın kendisine ait: [`FAILED_TTL`] boyunca yeniden denenmez.
    // Liste/silme hataları (Discord'un anlık sorunu) bir sonraki kartta yeniden denenir.
    let fail = |err: String| {
        FAILED.insert(name.clone(), ());
        err
    };
    let (bytes, mime) = download(client, url).await.map_err(fail)?;
    let png = round_png(&bytes, &mime).map_err(fail)?;
    let image = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png)
    );
    let body = serde_json::json!({ "name": name, "image": image });
    let emoji = http
        .create_application_emoji(&body)
        .await
        .map_err(|err| fail(err.to_string()))?;
    debug!("Avatar emojisi yüklendi: {name}");
    insert(name, emoji.id);
    // Yer, yeni emoji yüklendikten sonra açılır ([`spawn_upload`]): bozuk avatar sağlam bir
    // emojiyi sildirmez. Discord sınırı (2000) [`LIMIT`]'in üstünde.
    Ok(())
}

/// Avatarı botun ortak, sürekli ısıtılan istemcisiyle indirir: `pbs.twimg.com` bağlantısı açık
/// olduğundan DNS + TCP + TLS (~100 ms) ödenmez. Güvenilmeyen adres hiç istenmez: yalnızca X'in
/// HTTPS profil resmi CDN'i (`safe_http` her istekte yeni bağlantı kurduğu için burada kullanılmaz).
async fn download(client: &reqwest::Client, url: &str) -> Result<(Vec<u8>, String), String> {
    let parsed = url::Url::parse(url).map_err(|_| "geçersiz avatar adresi")?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("pbs.twimg.com")
        || !parsed.path().starts_with("/profile_images/")
    {
        return Err(format!("izin verilmeyen avatar adresi: {url}"));
    }
    let response = client
        .get(parsed)
        .timeout(Duration::from_secs(3))
        .header("user-agent", super::USER_AGENT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| format!("indirilemedi: {err}"))?;
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let bytes = crate::utils::read_limited_bytes(response, MAX_BYTES as usize).await?;
    Ok((bytes, mime))
}

/// Avatarı X'teki gibi daire içine alır: köşeler saydam, kenar yumuşatılmış PNG.
fn round_png(bytes: &[u8], mime: &str) -> Result<Vec<u8>, String> {
    let mut pixmap = match mime {
        "image/png" => tiny_skia::Pixmap::decode_png(bytes).map_err(|err| err.to_string())?,
        "image/jpeg" => decode_jpeg(bytes)?,
        other => return Err(format!("desteklenmeyen tür {other}")),
    };
    let (width, height) = (pixmap.width() as f32, pixmap.height() as f32);
    let radius = width.min(height) / 2.0;
    let (cx, cy) = (width / 2.0, height / 2.0);
    let row = pixmap.width() as usize;
    for (index, pixel) in pixmap.pixels_mut().iter_mut().enumerate() {
        let x = (index % row) as f32 + 0.5 - cx;
        let y = (index / row) as f32 + 0.5 - cy;
        // Kenarda bir piksellik geçiş: dairenin içi 1, dışı 0.
        let coverage = (radius - x.hypot(y) + 0.5).clamp(0.0, 1.0);
        if coverage < 1.0 {
            let scale = |channel: u8| (f32::from(channel) * coverage).round() as u8;
            *pixel = tiny_skia::PremultipliedColorU8::from_rgba(
                scale(pixel.red()),
                scale(pixel.green()),
                scale(pixel.blue()),
                scale(pixel.alpha()),
            )
            .ok_or("piksel ölçeklenemedi")?;
        }
    }
    pixmap.encode_png().map_err(|err| err.to_string())
}

/// JPEG'i opak bir `Pixmap`'e çözer. 256 KiB'lık dosya da dev boyut taşıyabilir: sınırlanır.
fn decode_jpeg(bytes: &[u8]) -> Result<tiny_skia::Pixmap, String> {
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder =
        zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), options);
    decoder.decode_headers().map_err(|err| format!("{err:?}"))?;
    let (width, height) = decoder.dimensions().ok_or("JPEG boyutu yok")?;
    if width > 1024 || height > 1024 {
        return Err(format!("avatar çok büyük: {width}x{height}"));
    }
    let rgb = decoder.decode().map_err(|err| format!("{err:?}"))?;
    let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32).ok_or("boş JPEG")?;
    for (pixel, rgb) in pixmap.pixels_mut().iter_mut().zip(rgb.as_chunks::<3>().0) {
        let [red, green, blue] = *rgb;
        *pixel = tiny_skia::ColorU8::from_rgba(red, green, blue, 255).premultiply();
    }
    Ok(pixmap)
}

/// Testlerde ağ olmadan önbelleğe avatar koyar.
#[cfg(test)]
pub(super) fn remember(url: &str, id: u64) {
    insert(
        emoji_name(url).expect("test adresi kimlik taşır"),
        EmojiId::new(id),
    );
}

fn insert(name: String, id: EmojiId) {
    if let Ok(mut state) = STATE.lock() {
        state.emojis.insert(name, id);
    }
}

/// Yeniden başlatmadan önce yüklenmiş avatar emojilerini bir kez okur.
async fn load_existing(http: &Http) -> Result<(), String> {
    if STATE.lock().map_err(|err| err.to_string())?.loaded {
        return Ok(());
    }
    let emojis = http
        .get_application_emojis()
        .await
        .map_err(|err| err.to_string())?;
    let mut state = STATE.lock().map_err(|err| err.to_string())?;
    state.emojis.extend(
        emojis
            .into_iter()
            .filter(|emoji| emoji.name.starts_with(PREFIX))
            .map(|emoji| (emoji.name, emoji.id)),
    );
    state.loaded = true;
    Ok(())
}

/// Sınır doluysa en çok paylaşılan hesaplara ait olmayan en eski avatar emojisini siler.
///
/// Sınır aşıldıkça siler: yükleme silmeden önce yapıldığı için başarısız bir silme bir emoji
/// fazlalık bırakır; döngü onu bir sonraki yüklemede temizler (yoksa fazlalık birikip Discord'un
/// 2000 sınırında yüklemeleri kalıcı olarak durdururdu). İlk hatada döner.
async fn evict_oldest(http: &Http) -> Result<(), String> {
    let over = || -> Result<bool, String> {
        Ok(STATE.lock().map_err(|err| err.to_string())?.emojis.len() > LIMIT)
    };
    if !over()? {
        return Ok(());
    }
    let pinned: HashSet<String> =
        crate::store::blocking(|| crate::store::pinned_avatar_emojis(PINNED))
            .await
            .into_iter()
            .collect();
    while over()? {
        let oldest = {
            let state = STATE.lock().map_err(|err| err.to_string())?;
            oldest_entry(&state.emojis, &pinned)
        };
        let Some((name, id)) = oldest else {
            return Ok(());
        };
        // 404: emoji Portal'dan elle silinmiş; kayıt düşer, yoksa her silme aynı emojide takılırdı.
        match http.delete_application_emoji(id).await {
            Err(err) if !crate::converters::tracking::is_not_found(&err) => {
                return Err(err.to_string());
            }
            _ => {}
        }
        STATE
            .lock()
            .map_err(|err| err.to_string())?
            .emojis
            .remove(&name);
    }
    Ok(())
}

fn oldest_entry(
    emojis: &HashMap<String, EmojiId>,
    pinned: &HashSet<String>,
) -> Option<(String, EmojiId)> {
    emojis
        .iter()
        .filter(|(name, _)| !pinned.contains(*name))
        .min_by_key(|(_, id)| **id)
        .map(|(name, id)| (name.clone(), *id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_profile_image_id() {
        let base = "https://pbs.twimg.com/profile_images/1866000000000000000";
        let name = emoji_name(&format!("{base}/abc_200x200.jpg")).unwrap();
        assert_eq!(name, "xav_1866000000000000000");
        assert!(name.len() <= 32);
        assert_eq!(Some(name), emoji_name(&format!("{base}/abc_normal.jpg")));
        assert_ne!(
            emoji_name("https://pbs.twimg.com/profile_images/1/a.jpg"),
            emoji_name("https://pbs.twimg.com/profile_images/2/a.jpg")
        );
        for url in [
            "https://pbs.twimg.com/profile_images/a.jpg",
            "https://pbs.twimg.com/profile_images/12x/a.jpg",
            "https://pbs.twimg.com/profile_images//a.jpg",
            "https://pbs.twimg.com/media/1/a.jpg",
        ] {
            assert_eq!(emoji_name(url), None, "{url}");
        }
    }

    #[test]
    fn only_visible_x_cards_without_a_ready_emoji_are_pending() {
        // Süreç geneli önbellek: yalnızca bu teste ait adres kullanılır.
        let url = "https://pbs.twimg.com/profile_images/7/pending_test.jpg";
        let mut author = super::super::model::Author::new("Ad", "ad");
        author.avatar = Some(url.to_string());
        let mut post = BuiltinPost::new(Platform::Twitter, "https://x.com/ad/status/1", author);
        let missing = |post: &BuiltinPost| !pending_urls(&shown_avatars(post)).is_empty();
        assert!(missing(&post));
        assert_eq!(shown_avatars(&post)[0].0, "ad");
        post.sensitive = true;
        assert!(!missing(&post), "gizli kart avatar yüklemez");
        post.sensitive = false;
        post.platform = Platform::Bluesky;
        assert!(!missing(&post), "yalnızca X");
        post.platform = Platform::Twitter;
        remember(url, 7);
        assert!(!missing(&post), "emoji hazırsa yükleme yok");
    }

    #[test]
    fn a_hidden_post_hides_the_avatars_below_it() {
        let post_with = |url: &str| {
            let mut author = super::super::model::Author::new("Ad", "ad");
            author.avatar = Some(url.to_string());
            BuiltinPost::new(Platform::Twitter, "https://x.com/ad/status/1", author)
        };
        let mut post = post_with("https://pbs.twimg.com/profile_images/5/main.jpg");
        post.quote = Some(Box::new(post_with(
            "https://pbs.twimg.com/profile_images/5/quote.jpg",
        )));
        assert_eq!(shown_avatars(&post).len(), 2);
        post.quote.as_mut().unwrap().sensitive = true;
        assert_eq!(
            shown_avatars(&post).len(),
            1,
            "gizli alıntının avatarı yüklenmez"
        );
        post.sensitive = true;
        assert!(shown_avatars(&post).is_empty());
    }

    #[test]
    fn avatars_are_cut_into_a_circle() {
        let mut square = tiny_skia::Pixmap::new(48, 48).unwrap();
        square.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        let png = round_png(&square.encode_png().unwrap(), "image/png").unwrap();
        let round = tiny_skia::Pixmap::decode_png(&png).unwrap();
        let alpha = |x: u32, y: u32| round.pixel(x, y).unwrap().alpha();
        assert_eq!(alpha(0, 0), 0, "köşe saydam");
        assert_eq!(alpha(47, 47), 0, "karşı köşe saydam");
        assert_eq!(alpha(24, 24), 255, "merkez opak");
        assert!(
            alpha(24, 0) > 240,
            "kenarın ortası dairenin içinde (yumuşatma payı)"
        );
        assert!(round_png(b"GIF89a", "image/gif").is_err());
    }

    #[tokio::test]
    async fn only_x_profile_images_are_downloaded() {
        let client = reqwest::Client::new();
        for url in [
            "http://pbs.twimg.com/profile_images/1/a.jpg",
            "https://pbs.twimg.com.evil.example/profile_images/1/a.jpg",
            "https://pbs.twimg.com/media/a.jpg",
            "https://127.0.0.1/profile_images/1/a.jpg",
        ] {
            let err = download(&client, url).await.unwrap_err();
            assert!(err.contains("izin verilmeyen"), "{url}: {err}");
        }
    }

    #[test]
    fn oldest_entry_is_the_smallest_snowflake() {
        let emojis = HashMap::from([
            ("xav_b".to_string(), EmojiId::new(30)),
            ("xav_a".to_string(), EmojiId::new(10)),
            ("xav_c".to_string(), EmojiId::new(20)),
        ]);
        assert_eq!(
            oldest_entry(&emojis, &HashSet::new()),
            Some(("xav_a".to_string(), EmojiId::new(10)))
        );
        // En çok paylaşılan hesabın emojisi en eski olsa da silinmez.
        let pinned = HashSet::from(["xav_a".to_string()]);
        assert_eq!(
            oldest_entry(&emojis, &pinned),
            Some(("xav_c".to_string(), EmojiId::new(20)))
        );
    }
}
