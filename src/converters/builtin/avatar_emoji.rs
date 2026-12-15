//! X kartında yazar adının önünde emoji boyutunda profil resmi.
//!
//! Discord metne resim koymaz; tek minik yol, avatarı botun **uygulama emojisi** olarak
//! yükleyip `<:xav_…:id>` diye yazmaktır. Yükleme kartı beklemez: [`start`] arka planda başlatır,
//! yetişmezse kart avatarsız gider, zenginleştirme ([`settle`]) avatarı sonradan ekler.
//!
//! Hız sınırı: aynı anda tek yükleme yapılır, meşgulse o kart avatarsız kalır (kuyruk yok).
//! Discord 429 dönerse serenity bekleyip yeniden dener; bu yalnızca emoji rotasını yavaşlatır,
//! mesaj gönderimini değil.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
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
/// Kart gönderildikten sonra avatarı tamamlamak için en uzun bekleme.
const SETTLE: Duration = Duration::from_secs(15);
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

/// Avatar adresinden emoji adı. shortcut: `DefaultHasher` Rust sürümleri arasında kararlı
/// değil; derleyici güncellenince avatarlar bir kez yeniden yüklenir, eskiler sırayla silinir.
fn emoji_name(url: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    without_size(url).hash(&mut hasher);
    format!("{PREFIX}{:016x}", hasher.finish())
}

/// X avatar adresinin boyut eki (`_normal`, `_200x200` …) atılmış hâli: FxTwitter ve vxTwitter
/// aynı resmi farklı boyutlarda verir, ikisi aynı emojiye düşmeli.
fn without_size(url: &str) -> String {
    let (stem, ext) = url.rsplit_once('.').unwrap_or((url, ""));
    let Some((base, size)) = stem.rsplit_once('_') else {
        return url.to_string();
    };
    let sized = matches!(size, "normal" | "bigger" | "mini")
        || size.split_once('x').is_some_and(|(w, h)| {
            [w, h]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
    if sized && !ext.contains('/') {
        format!("{base}.{ext}")
    } else {
        url.to_string()
    }
}

/// Önbellekteki avatar emojisi (`<:ad:id>`); yoksa `None`. Ağ çağrısı yapmaz.
pub fn cached(url: &str) -> Option<String> {
    let name = emoji_name(url);
    let id = *STATE.lock().ok()?.emojis.get(&name)?;
    Some(format!("<:{name}:{id}>"))
}

/// Kart zincirindeki gönderiler: gönderi, alıntısı ve iç içe alıntı.
fn chain(post: &BuiltinPost) -> impl Iterator<Item = &BuiltinPost> {
    std::iter::successors(Some(post), |post| post.quote.as_deref()).take(3)
}

/// Kartta görünecek X avatarları: gizli bir gönderi kendisini ve altındaki alıntıları gizler.
fn shown_avatars(post: &BuiltinPost) -> Vec<String> {
    if post.platform != Platform::Twitter {
        return Vec::new();
    }
    chain(post)
        .take_while(|post| !post.sensitive)
        .filter_map(|post| post.author.avatar.clone())
        .collect()
}

/// Bu kart için yüklenmesi gereken avatarlar: görünecek, önbellekte yok, yakında başarısız olmamış.
fn pending_urls(post: &BuiltinPost) -> Vec<String> {
    let mut urls = shown_avatars(post);
    urls.retain(|url| cached(url).is_none() && !FAILED.contains_key(&emoji_name(url)));
    urls.dedup();
    urls
}

/// Zincirdeki bütün avatar emojileri önbellekte hazır mı?
pub fn ready(post: &BuiltinPost) -> bool {
    chain(post)
        .filter_map(|post| post.author.avatar.as_deref())
        .all(|url| cached(url).is_some())
}

/// Kart en az bir avatarı eksik çizilecek mi (avatar var ama emojisi henüz hazır değil)?
pub fn missing(post: &BuiltinPost) -> bool {
    !pending_urls(post).is_empty()
}

/// Yüklemeyi ayrı görevde başlatır: bekleme süresi dolsa da POST yarıda kesilmez (kesilseydi
/// Discord'da kaydı tutulmayan bir emoji kalabilirdi).
fn spawn_upload(
    http: Arc<Http>,
    client: reqwest::Client,
    url: String,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(err) = upload(&http, &client, &url).await {
            warn!("Avatar emojisi yüklenemedi ({url}): {err}");
        }
    })
}

/// Kartın avatarlarını (gönderi ve alıntılar) arka planda sırayla yüklemeye başlar; kartı hiç
/// bekletmez. Kart hazırlanırken biten avatar karta girer, kalanı [`settle`] sonradan ekler.
/// Yükleme slotu meşgulse başlamaz: eksikleri yine [`settle`] tamamlar.
pub fn start(http: Arc<Http>, client: &reqwest::Client, post: &BuiltinPost) {
    let urls = pending_urls(post);
    if urls.is_empty() {
        return;
    }
    let client = client.clone();
    tokio::spawn(async move {
        for url in urls {
            let Ok(permit) = UPLOAD.try_acquire() else {
                return;
            };
            let _ = spawn_upload(http.clone(), client.clone(), url, permit).await;
        }
    });
}

/// Kart gönderildikten sonra (zenginleştirme): eksik avatarları sırayla en fazla [`SETTLE`]
/// kadar bekler/yükler. En az biri artık hazırsa `true` (kart düzenlenmeli).
pub async fn settle(http: Arc<Http>, client: &reqwest::Client, post: &BuiltinPost) -> bool {
    // Gizlilik kararı kanal ayarlı kartta verildi; `post` ham kaynaktır, burada yeniden bakılmaz.
    let mut urls: Vec<String> = chain(post)
        .filter_map(|post| post.author.avatar.clone())
        .filter(|url| cached(url).is_none())
        .collect();
    urls.dedup();
    if urls.is_empty() {
        return false;
    }
    let work = async {
        for url in &urls {
            let Ok(permit) = UPLOAD.acquire().await else {
                return;
            };
            if cached(url).is_none() && !FAILED.contains_key(&emoji_name(url)) {
                let _ = spawn_upload(http.clone(), client.clone(), url.clone(), permit).await;
            }
        }
    };
    let _ = tokio::time::timeout(SETTLE, work).await;
    urls.iter().any(|url| cached(url).is_some())
}

async fn upload(http: &Http, client: &reqwest::Client, url: &str) -> Result<(), String> {
    load_existing(http).await?;
    if cached(url).is_some() {
        return Ok(());
    }
    let name = emoji_name(url);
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
    // Yer, indirme başarılı olduktan sonra açılır: bozuk avatar sağlam bir emojiyi sildirmesin.
    evict_oldest(http).await?;
    let body = serde_json::json!({ "name": name, "image": image });
    let emoji = http
        .create_application_emoji(&body)
        .await
        .map_err(|err| fail(err.to_string()))?;
    debug!("Avatar emojisi yüklendi: {name}");
    insert(name, emoji.id);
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
    insert(emoji_name(url), EmojiId::new(id));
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

/// Sınır doluysa en eski avatar emojisini siler.
async fn evict_oldest(http: &Http) -> Result<(), String> {
    let oldest = {
        let state = STATE.lock().map_err(|err| err.to_string())?;
        if state.emojis.len() < LIMIT {
            return Ok(());
        }
        oldest_entry(&state.emojis)
    };
    let Some((name, id)) = oldest else {
        return Ok(());
    };
    http.delete_application_emoji(id)
        .await
        .map_err(|err| err.to_string())?;
    if let Ok(mut state) = STATE.lock() {
        state.emojis.remove(&name);
    }
    Ok(())
}

fn oldest_entry(emojis: &HashMap<String, EmojiId>) -> Option<(String, EmojiId)> {
    emojis
        .iter()
        .min_by_key(|(_, id)| **id)
        .map(|(name, id)| (name.clone(), *id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_fit_discord_rules_and_are_stable() {
        let name = emoji_name("https://pbs.twimg.com/profile_images/1/a_200x200.jpg");
        assert_eq!(name.len(), 20);
        assert!(name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
        assert_eq!(
            name,
            emoji_name("https://pbs.twimg.com/profile_images/1/a_200x200.jpg")
        );
        assert_ne!(
            name,
            emoji_name("https://pbs.twimg.com/profile_images/2/b.jpg")
        );
    }

    #[test]
    fn size_variants_share_one_emoji() {
        let base = "https://pbs.twimg.com/profile_images/1/abc";
        let name = emoji_name(&format!("{base}_normal.jpg"));
        assert_eq!(name, emoji_name(&format!("{base}_200x200.jpg")));
        assert_eq!(name, emoji_name(&format!("{base}.jpg")));
        assert_ne!(name, emoji_name(&format!("{base}_x1.jpg")));
        assert_eq!(
            without_size("https://a.b/my_photo.png"),
            "https://a.b/my_photo.png"
        );
    }

    #[test]
    fn only_visible_x_cards_without_a_ready_emoji_are_pending() {
        // Süreç geneli önbellek: yalnızca bu teste ait adres kullanılır.
        let url = "https://pbs.twimg.com/profile_images/7/pending_test.jpg";
        let mut author = super::super::model::Author::new("Ad", "ad");
        author.avatar = Some(url.to_string());
        let mut post = BuiltinPost::new(Platform::Twitter, "https://x.com/ad/status/1", author);
        assert!(missing(&post));
        post.sensitive = true;
        assert!(!missing(&post), "gizli kart avatar beklemez");
        post.sensitive = false;
        post.platform = Platform::Bluesky;
        assert!(!missing(&post), "yalnızca X");
        post.platform = Platform::Twitter;
        remember(url, 7);
        assert!(!missing(&post), "emoji hazırsa kart avatarla çizilir");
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
            oldest_entry(&emojis),
            Some(("xav_a".to_string(), EmojiId::new(10)))
        );
    }
}
