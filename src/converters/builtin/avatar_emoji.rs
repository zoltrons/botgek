//! X kartında yazar adının önünde emoji boyutunda profil resmi.
//!
//! Discord metne resim koymaz; tek minik yol, avatarı botun **uygulama emojisi** olarak
//! yükleyip `<:xav_…:id>` diye yazmaktır. Yükleme kartı beklemez: [`warm`] kısa bir süre
//! bekler, yetişmezse kart avatarsız gider ve sonraki kartlar önbellekten alır.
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
/// Kartın avatar için bekleyeceği en uzun süre.
const WAIT: Duration = Duration::from_millis(1200);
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
    url: String,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _permit = permit;
        if let Err(err) = upload(&http, &url).await {
            warn!("Avatar emojisi yüklenemedi ({url}): {err}");
        }
    })
}

/// Kartın avatarlarını (gönderi ve alıntılar) sırayla emoji olarak hazırlar; toplamda en fazla
/// [`WAIT`] kadar bekler. Yükleme slotu meşgulse beklemez: eksikleri [`settle`] sonradan tamamlar.
pub async fn warm(http: Arc<Http>, post: &BuiltinPost) {
    let urls = pending_urls(post);
    let work = async {
        for url in urls {
            let Ok(permit) = UPLOAD.try_acquire() else {
                return;
            };
            let _ = spawn_upload(http.clone(), url, permit).await;
        }
    };
    let _ = tokio::time::timeout(WAIT, work).await;
}

/// Kart gönderildikten sonra (zenginleştirme): eksik avatarları sırayla en fazla [`SETTLE`]
/// kadar bekler/yükler. En az biri artık hazırsa `true` (kart düzenlenmeli).
pub async fn settle(http: Arc<Http>, post: &BuiltinPost) -> bool {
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
                let _ = spawn_upload(http.clone(), url.clone(), permit).await;
            }
        }
    };
    let _ = tokio::time::timeout(SETTLE, work).await;
    urls.iter().any(|url| cached(url).is_some())
}

async fn upload(http: &Http, url: &str) -> Result<(), String> {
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
    let file = super::media::download(url, MAX_BYTES)
        .await
        .ok_or_else(|| fail("indirilemedi".into()))?;
    if !matches!(
        file.mime.as_str(),
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    ) {
        return Err(fail(format!("desteklenmeyen tür {}", file.mime)));
    }
    let image = format!(
        "data:{};base64,{}",
        file.mime,
        base64::engine::general_purpose::STANDARD.encode(&file.bytes)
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
