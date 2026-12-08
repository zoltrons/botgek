//! Twitter / X gönderi verisi.
//!
//! - **FxTwitter** (`api.fxtwitter.com`): ana kaynak. Tam metin, medya, ilk seviye alıntı,
//!   görüntülenme, topluluk notu; dil ekli uç (`/tr`) X'in Grok çevirisini verir.
//! - **VxTwitter** (`api.vxtwitter.com`): tek yedek. Fx gecikir ya da hata verirse veriyi, Fx
//!   çeviri döndürmezse çeviriyi tamamlar. `/dönüştür kaynak:vx` ile ana kaynak yapılabilir.
//!   Uzun gönderilerde metni keser ve görüntülenme vermez; bu yüzden yedektir.

use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use tracing::{debug, warn};

use super::media::card_image_url;
use super::preview::meta_value;
use super::translate::needs_translation;
use super::{
    Author, BuiltinPost, LinkPreview, Media, MediaKind, Stats, Translation, parse_timestamp,
    strip_trailing_media_links,
};
use crate::converters::parser::{ParsedPost, Platform};
use crate::settings::EngineSettings;

const FXTWITTER_URL: &str = "https://api.fxtwitter.com";
const VXTWITTER_URL: &str = "https://api.vxtwitter.com";

static TWEET_URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:twitter\.com|x\.com)/([A-Za-z0-9_]{1,20})/status/(\d{1,25})")
        .expect("geçerli tweet regex")
});
static URL_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s<>()\[\]]+").expect("geçerli URL regex"));
/// Varyant URL'sindeki çözünürlük: `.../vid/640x360/...`.
static VARIANT_SIZE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/(\d{2,5})x(\d{2,5})/").expect("geçerli çözünürlük regex"));

/// Ana kaynağa tanınan süre; dolarsa hazır yedek veri kartı götürür (Fx sıcak ~0,3 sn, soğuk ~0,9 sn).
const PRIMARY_PATIENCE: Duration = Duration::from_millis(800);
/// Çeviri gereken gönderide dil ekli yanıta tanınan süre (Fx `/tr` ~0,5-0,8 sn).
const TRANSLATION_BUDGET: Duration = Duration::from_millis(1_200);
/// Harici link kartı kartı asla bekletmemeli.
const LINK_PREVIEW_TIMEOUT: Duration = Duration::from_millis(500);
/// Kart gönderildikten sonraki istekler (iplik, üst gönderi, geç çeviri) kritik yolda değil.
const ENRICH_TIMEOUT: Duration = Duration::from_millis(4_000);
const TITLE_LIMIT: usize = 180;
const DESCRIPTION_LIMIT: usize = 400;
/// GIF servisi kare kare çevirir: 1080p kaynak Discord'da gömülemeyen dev dosya üretir.
const GIF_TARGET_SHORT_SIDE: u64 = 480;
const OWN_HOSTS: [&str; 4] = ["x.com", "twitter.com", "t.co", "twimg.com"];
const TRAILING_PUNCTUATION: [char; 6] = ['.', ',', ';', ':', '!', '?'];

/// Çekilen X gönderisi.
pub struct Fetched {
    pub post: BuiltinPost,
    /// `false`: yedek veri ya da eksik çeviri; sonraki paylaşım ana kaynağı yeniden dener.
    pub cacheable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Fx,
    Vx,
}

/// Tek gönderi için kaynaklara giden isteklerin ortak bağlamı.
struct Request<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    id: &'a str,
    engine: &'a EngineSettings,
}

impl Source {
    /// `language` verilirse dil ekli (çevirili) uç kullanılır.
    async fn get(self, req: &Request<'_>, language: Option<&str>) -> Result<BuiltinPost, String> {
        let Request {
            client,
            url,
            id,
            engine,
        } = *req;
        let suffix = language.map(|lang| format!("/{lang}")).unwrap_or_default();
        match self {
            Self::Fx => {
                let response: FxResponse =
                    super::get_json(client, &format!("{FXTWITTER_URL}/i/status/{id}{suffix}"))
                        .await?;
                if response.code.is_some_and(|code| code != 200) {
                    return Err(format!(
                        "fxtwitter gönderiyi döndürmedi ({id}, kod {:?}): {}",
                        response.code, response.message
                    ));
                }
                let tweet = response
                    .tweet
                    .ok_or_else(|| format!("fxtwitter yanıtında gönderi yok: {id}"))?;
                let mut post = fx_to_post(&tweet, url, engine);
                hide_reply_mentions(&mut post);
                Ok(post)
            }
            Self::Vx => {
                // vx yoldaki kullanıcı adını yalnızca biçim için ister; her segment çalışır.
                let handle = TWEET_URL_REGEX
                    .captures(url)
                    .map_or("i".to_string(), |caps| caps[1].to_string());
                let tweet: VxTweet = super::get_json(
                    client,
                    &format!("{VXTWITTER_URL}/{handle}/status/{id}{suffix}"),
                )
                .await?;
                if tweet.tweet_id.is_none() {
                    return Err(format!("vxtwitter yanıtında gönderi kimliği yok: {id}"));
                }
                Ok(vx_to_post(&tweet, url, engine))
            }
        }
    }
}

/// Düz ve (otomatik çeviri açıksa) dil ekli yanıt paralel istenir: dil yanıttan önce bilinmez.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    engine: &EngineSettings,
) -> Result<Fetched, String> {
    let url = parsed.original_url.as_str();
    let id =
        extract_tweet_id(url).ok_or_else(|| format!("Twitter kimliği çözümlenemedi: {url}"))?;
    let req = Request {
        client,
        url,
        id: &id,
        engine,
    };
    let (primary, fallback) = if engine.x_alternative_source {
        (Source::Vx, Source::Fx)
    } else {
        (Source::Fx, Source::Vx)
    };
    let target = engine.translation_target.as_str();
    let acquired = acquire(
        engine,
        primary.get(&req, None),
        engine
            .auto_translate
            .then(|| primary.get(&req, Some(target))),
        fallback.get(&req, None),
    );
    let mut fetched = tokio::time::timeout(super::FETCH_FIRST_DATA_BUDGET, acquired)
        .await
        .map_err(|_| format!("X verisi zamanında gelmedi: {id}"))??;
    attach_link_preview(&mut fetched.post).await;
    fetched.post.thread_lookup = looks_like_thread(&fetched.post);
    Ok(fetched)
}

/// Kaynak yanıtlarını birleştirir; ağdan bağımsızdır. Dil ekli yanıt düz yanıtın üst kümesidir:
/// önce gelirse doğrudan kullanılır. Çeviri gerekmiyorsa beklenmez; gerekiyorsa
/// [`TRANSLATION_BUDGET`] dolana dek.
async fn acquire(
    engine: &EngineSettings,
    primary: impl Future<Output = Result<BuiltinPost, String>>,
    translated: Option<impl Future<Output = Result<BuiltinPost, String>>>,
    fallback: impl Future<Output = Result<BuiltinPost, String>>,
) -> Result<Fetched, String> {
    let deadline = tokio::time::Instant::now() + TRANSLATION_BUDGET;
    let done = |(post, from_fallback): (BuiltinPost, bool)| Fetched {
        cacheable: !from_fallback && !translation_missing(&post, engine),
        post,
    };
    let first = first_data(primary, fallback);
    tokio::pin!(first);
    let Some(translated) = translated else {
        return first.await.map(done);
    };
    tokio::pin!(translated);
    let first = tokio::select! {
        biased;
        result = &mut first => result,
        result = &mut translated => return match result {
            Ok(post) => Ok(done((post, false))),
            Err(err) => {
                debug!("Dil ekli X isteği başarısız: {err}");
                first.await.map(done)
            }
        },
    };
    match first {
        Ok(first) if !translation_missing(&first.0, engine) => Ok(done(first)),
        Ok(first) => {
            if let Ok(Ok(post)) = tokio::time::timeout_at(deadline, translated).await {
                return Ok(done((post, false)));
            }
            debug!(
                "X çevirisi bütçede gelmedi, kart çevirisiz gidiyor: {}",
                first.0.url
            );
            Ok(done(first))
        }
        Err(err) => translated
            .await
            .map(|post| done((post, false)))
            .map_err(|tr_err| format!("{err} | {tr_err}")),
    }
}

/// İlk kullanılabilir veri; ikinci değer sonucun yedekten gelip gelmediği. İkisi baştan paralel
/// yürür: [`PRIMARY_PATIENCE`] dolana dek ana kaynak beklenir, sonra ilk başarılı yanıt kazanır.
async fn first_data(
    primary: impl Future<Output = Result<BuiltinPost, String>>,
    fallback: impl Future<Output = Result<BuiltinPost, String>>,
) -> Result<(BuiltinPost, bool), String> {
    let deadline = tokio::time::Instant::now() + PRIMARY_PATIENCE;
    tokio::pin!(primary);
    tokio::pin!(fallback);
    let (mut main, mut backup) = (None, None);
    loop {
        match (main.take(), backup.take()) {
            (Some(Ok(post)), _) => return Ok((post, false)),
            (Some(Err(err)), Some(result)) => {
                warn!("X ana kaynağı başarısız, yedek kullanılıyor: {err}");
                return result
                    .map(|post| (post, true))
                    .map_err(|fb_err| format!("{err} | {fb_err}"));
            }
            (None, Some(Ok(post))) if tokio::time::Instant::now() >= deadline => {
                return Ok((post, true));
            }
            pending => (main, backup) = pending,
        }
        tokio::select! {
            biased;
            result = &mut primary, if main.is_none() => main = Some(result),
            result = &mut fallback, if backup.is_none() => backup = Some(result),
            () = tokio::time::sleep_until(deadline), if tokio::time::Instant::now() < deadline => {}
        }
    }
}

/// Gönderide ya da görünür alıntısında çevrilmesi gereken ama çevrilmemiş metin var mı?
fn translation_missing(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    let missing = |post: &BuiltinPost| {
        post.translation.is_none()
            && !post.text.trim().is_empty()
            && needs_translation(
                post.language.as_deref(),
                &engine.translation_target,
                engine.translate_english,
            )
    };
    engine.auto_translate
        && (missing(post) || (engine.show_quote && post.quote.as_deref().is_some_and(missing)))
}

/// Medyasız, alıntısız gönderide X gibi metindeki harici bağlantının kartını ekler.
async fn attach_link_preview(post: &mut BuiltinPost) {
    if !post.media.is_empty() || post.quote.is_some() {
        return;
    }
    let Some(url) = external_link(&post.text) else {
        return;
    };
    let Some(preview) = fetch_link_preview(&url).await else {
        return;
    };
    // Kart başlığı zaten bu adrese bağlı: sondaki çıplak adres tekrar olur.
    if let Some(rest) = strip_trailing_link(&post.text, &url) {
        post.text = rest;
    }
    post.link_preview = Some(preview);
}

/// Yalnızca yazarın kendi tweet'ine yanıtı iplik sayılır.
fn looks_like_thread(post: &BuiltinPost) -> bool {
    post.reply_to.as_deref().is_some_and(|parent| {
        parent
            .author
            .handle
            .eq_ignore_ascii_case(post.author.handle.trim())
    })
}

/// Kart gönderildikten sonra paralel çözülen ek veri: iplik konumu, üst gönderinin metni, geç
/// çeviri. Eklenecek bir şey yoksa `None`.
pub async fn enrich(
    client: &reqwest::Client,
    post: &BuiltinPost,
    engine: &EngineSettings,
) -> Option<BuiltinPost> {
    if !needs_enrichment(post, engine) {
        return None;
    }
    let id = extract_tweet_id(&post.url)?;
    let parent_id = post
        .reply_to
        .as_deref()
        .filter(|parent| parent_missing(parent))
        .and_then(|parent| extract_tweet_id(&parent.url));
    let (parent, position, translated) = tokio::join!(
        async { parent_post(client, parent_id.as_deref()?, engine).await },
        async {
            post.thread_lookup
                .then_some(thread_position(client, &id).await)
        },
        async {
            if !translation_missing(post, engine) {
                return None;
            }
            let req = Request {
                client,
                url: &post.url,
                id: &id,
                engine,
            };
            let target = Some(engine.translation_target.as_str());
            resolve_late_translation(
                post,
                engine,
                Source::Fx.get(&req, target),
                Source::Vx.get(&req, target),
            )
            .await
        }
    );
    let mut enriched = translated.unwrap_or_else(|| post.clone());
    if let Some(parent) = parent {
        enriched.reply_to = Some(Box::new(parent));
    }
    // Başarısız istek işareti açık bırakır: önbellekteki gönderi sonraki paylaşımda yeniden dener.
    if let Some(Some(position)) = position {
        enriched.thread_lookup = false;
        enriched.thread_position = position.or(post.thread_position);
    }
    Some(enriched)
}

pub fn needs_enrichment(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    post.thread_lookup
        || post.reply_to.as_deref().is_some_and(parent_missing)
        || translation_missing(post, engine)
}

/// İki çeviri kaynağını yarıştırır; eksik çeviriyi tamamlayan ilk yanıtta durur. Hiçbir çeviri
/// eklenmezse `None`. Ağdan bağımsızdır.
async fn resolve_late_translation(
    post: &BuiltinPost,
    engine: &EngineSettings,
    fx: impl Future<Output = Result<BuiltinPost, String>>,
    vx: impl Future<Output = Result<BuiltinPost, String>>,
) -> Option<BuiltinPost> {
    tokio::pin!(fx);
    tokio::pin!(vx);
    let mut merged = post.clone();
    let race = async {
        let (mut fx_live, mut vx_live) = (true, true);
        while fx_live || vx_live {
            let result = tokio::select! {
                biased;
                result = &mut fx, if fx_live => { fx_live = false; result }
                result = &mut vx, if vx_live => { vx_live = false; result }
            };
            match result {
                Ok(candidate) => apply_translation_from(&mut merged, &candidate, engine),
                Err(err) => debug!("Arka plan X çevirisi başarısız: {err}"),
            }
            if !translation_missing(&merged, engine) {
                break;
            }
        }
    };
    if tokio::time::timeout(ENRICH_TIMEOUT, race).await.is_err() {
        debug!("Arka plan X çevirisi zamanında gelmedi: {}", post.url);
    }
    let quote_translation = |p: &BuiltinPost| p.quote.as_ref().map(|q| q.translation.clone());
    (merged.translation != post.translation
        || quote_translation(&merged) != quote_translation(post))
    .then_some(merged)
}

/// `candidate` çevirisini yalnızca eksik alanlara (kök ve/veya alıntı) kopyalar.
fn apply_translation_from(
    target: &mut BuiltinPost,
    candidate: &BuiltinPost,
    engine: &EngineSettings,
) {
    let copy = |target: &mut BuiltinPost, candidate: &BuiltinPost| {
        if target.translation.is_none()
            && candidate.translation.is_some()
            && !candidate.text.trim().is_empty()
        {
            target.text.clone_from(&candidate.text);
            target.translation.clone_from(&candidate.translation);
        }
    };
    copy(target, candidate);
    // vx yanıt bilgisini vermez: çevirisi baştaki bahsetmeleri geri getirmesin.
    hide_reply_mentions(target);
    // Link kartı adresi taşıyor: çeviriyle sondaki çıplak adres geri dönmesin.
    if target.link_preview.is_some()
        && let Some(url) = external_link(&target.text)
        && let Some(rest) = strip_trailing_link(&target.text, &url)
    {
        target.text = rest;
    }
    if engine.show_quote
        && let (Some(target), Some(candidate)) =
            (target.quote.as_deref_mut(), candidate.quote.as_deref())
    {
        copy(target, candidate);
    }
}

/// Kaynak üst gönderinin yalnızca kimliğini verdi.
fn parent_missing(parent: &BuiltinPost) -> bool {
    parent.text.trim().is_empty() && parent.media.is_empty()
}

async fn parent_post(
    client: &reqwest::Client,
    id: &str,
    engine: &EngineSettings,
) -> Option<BuiltinPost> {
    let url = format!("https://x.com/i/status/{id}");
    let req = Request {
        client,
        url: &url,
        id,
        engine,
    };
    let mut parent = tokio::time::timeout(ENRICH_TIMEOUT, Source::Fx.get(&req, None))
        .await
        .ok()?
        .inspect_err(|err| debug!("Yanıtlanan X gönderisi alınamadı ({id}): {err}"))
        .ok()?;
    // Bağlam yalnızca bir seviye.
    parent.reply_to = None;
    parent.quote = None;
    Some(parent)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxThread {
    thread: Vec<FxThreadItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxThreadItem {
    id: String,
}

/// `None`: istek başarısız (sonraki paylaşım yeniden dener). `Some(None)`: iplik tek gönderi.
async fn thread_position(client: &reqwest::Client, id: &str) -> Option<Option<(u32, u32)>> {
    let url = format!("{FXTWITTER_URL}/2/thread/{id}");
    let thread: FxThread = tokio::time::timeout(ENRICH_TIMEOUT, super::get_json(client, &url))
        .await
        .ok()?
        .inspect_err(|err| debug!("X iplik konumu alınamadı ({id}): {err}"))
        .ok()?;
    Some(position_in(
        thread.thread.iter().map(|item| item.id.as_str()),
        id,
    ))
}

/// 1 tabanlı konum ve toplam; liste tek öğeliyse `None`.
fn position_in<'a>(ids: impl Iterator<Item = &'a str>, id: &str) -> Option<(u32, u32)> {
    let ids: Vec<&str> = ids.collect();
    let index = ids.iter().position(|item| *item == id)?;
    (ids.len() > 1).then(|| (index as u32 + 1, ids.len() as u32))
}

async fn fetch_link_preview(url: &str) -> Option<LinkPreview> {
    let (target, html) = tokio::time::timeout(LINK_PREVIEW_TIMEOUT, super::safe_http::preview(url))
        .await
        .ok()?
        .inspect_err(|err| debug!("Link önizlemesi alınamadı ({url}): {err}"))
        .ok()?;
    build_link_preview(&target, &html)
}

/// Üçüncü taraf OG etiketleri Markdown'a güvenli hale getirilir; hedef adres yüzde kodlanır ki
/// sayfa sahte maskeli bağlantı enjekte edemesin. `og:url` doğrulanmış adresin yerini alamaz.
fn build_link_preview(target: &str, html: &str) -> Option<LinkPreview> {
    let page = url::Url::parse(target).ok()?;
    let graph = super::opengraph::parse_open_graph(html);
    let preview = LinkPreview {
        site_name: meta_value(graph.site_name, 80)
            .or_else(|| host_label(target))
            .map(|site| super::preview::escape_preview_markdown(&site)),
        title: meta_value(graph.title, TITLE_LIMIT).map(|title| super::preview::plain_text(&title)),
        description: meta_value(graph.description, DESCRIPTION_LIMIT)
            .map(|text| super::preview::escape_preview_markdown(&text)),
        image: graph.image.and_then(|raw| link_preview_image(&page, &raw)),
        url: super::preview::link_url(&page),
    };
    (!preview.is_empty()).then_some(preview)
}

/// Göreli ya da kırpılmış görsel adresi Discord'un tüm kartı 400 ile reddetmesine yol açar.
fn link_preview_image(page: &url::Url, raw: &str) -> Option<String> {
    let image = page.join(raw.trim()).ok()?;
    (matches!(image.scheme(), "http" | "https")
        && image.host_str().is_some()
        && image.as_str().len() <= 2048)
        .then(|| image.to_string())
}

/// Metin `url` ile bitiyorsa adres atılmış metin; eşleşme tam sözcük olmalı.
fn strip_trailing_link(text: &str, url: &str) -> Option<String> {
    let rest = text
        .trim_end()
        .trim_end_matches(TRAILING_PUNCTUATION)
        .strip_suffix(url)?;
    (rest.is_empty() || rest.ends_with(char::is_whitespace)).then(|| rest.trim_end().to_string())
}

/// Metindeki ilk X dışı bağlantı.
fn external_link(text: &str) -> Option<String> {
    URL_REGEX
        .find_iter(text)
        .map(|found| found.as_str().trim_end_matches(TRAILING_PUNCTUATION))
        .find(|url| {
            url::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(|host| !is_own_host(host)))
                .unwrap_or(false)
        })
        .map(str::to_string)
}

/// Alt alan adları da sayılır (`mobile.twitter.com`, `pbs.twimg.com`).
fn is_own_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    OWN_HOSTS.iter().any(|own| {
        host.strip_suffix(own)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    })
}

/// Site adı bildirmeyen sayfa için yedek etiket: `https://www.bbc.com/x` → `bbc.com`.
fn host_label(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.trim_start_matches("www.");
    (!host.is_empty() && !is_own_host(host)).then(|| host.to_string())
}

/// Boş görünen ad kullanıcı adına düşer.
fn x_author(name: Option<&str>, handle: &str, avatar: Option<String>, verified: bool) -> Author {
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(handle);
    let mut author = Author::new(name, handle);
    author.avatar = avatar;
    author.verified = verified;
    author.profile_url = (!handle.is_empty()).then(|| format!("https://x.com/{handle}"));
    author
}

/// Kaynaklar üst gönderinin yalnızca kullanıcı adını ve kimliğini verir.
fn reply_parent(handle: Option<&str>, id: Option<&str>) -> Option<Box<BuiltinPost>> {
    let handle = handle.map(str::trim).filter(|handle| !handle.is_empty())?;
    let url = status_url(Some(handle), id?)?;
    Some(Box::new(BuiltinPost::new(
        Platform::Twitter,
        url,
        x_author(None, handle, None, false),
    )))
}

/// Kimlik sayısal olmalı; biçime uymayan kullanıcı adı yerine X'in `i` yolu kullanılır.
fn status_url(handle: Option<&str>, id: &str) -> Option<String> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let handle = handle
        .filter(|handle| {
            !handle.is_empty()
                && handle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .unwrap_or("i");
    Some(format!("https://x.com/{handle}/status/{id}"))
}

fn canonical_x_url(url: &str) -> String {
    url.replace("://twitter.com/", "://x.com/")
}

/// Her kaynakta aynı yuvarlama: 13,65 sn'lik video her yerde "0:14".
fn duration_secs(millis: u64) -> u64 {
    millis.div_ceil(1000)
}

fn extract_tweet_id(url: &str) -> Option<String> {
    TWEET_URL_REGEX
        .captures(url)
        .map(|caps| caps[2].to_string())
}

/// Metindeki tweet bağlantısı; bot kartında önce `[Link](...)` satırı aranır (alıntı başlığı
/// ondan önce gelir). fxtwitter/vxtwitter/fixupx alan adları da eşleşir.
pub fn find_tweet_url(text: &str) -> Option<String> {
    text.split("[Link](")
        .skip(1)
        .filter_map(|rest| rest.split(')').next())
        .find_map(|link| TWEET_URL_REGEX.captures(link))
        .or_else(|| TWEET_URL_REGEX.captures(text))
        .map(|caps| format!("https://x.com/{}/status/{}", &caps[1], &caps[2]))
}

/// `/gif-yap` sonucu bulunamadığında nedeni.
#[derive(Debug, PartialEq, Eq)]
pub enum GifError {
    /// Gönderi okunamadı (silinmiş, gizli, servis hatası).
    Unreadable(String),
    /// FxEmbed GIF servisi yanıt vermiyor ve gönderideki videoların vx yedeği yok.
    ServiceDown,
}

/// FxEmbed GIF servisinin ayakta olup olmadığına bakılan süre. Dönüşüm uzun sürebilir: süre
/// dolarsa servis çalışıyor sayılır, yalnızca hata yanıtı (ör. 530) yedeğe geçirir.
const GIF_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// `/gif-yap`: tweet'in (yoksa alıntının) videoları için 480p kaynaklı FxEmbed GIF bağlantıları.
/// FxEmbed GIF servisi hata verirse X GIF'leri vxTwitter'ın AVIF dönüştürücüsüne düşer.
pub async fn gif_links(client: &reqwest::Client, url: &str) -> Result<Vec<String>, GifError> {
    let id = extract_tweet_id(url).ok_or_else(|| {
        GifError::Unreadable("Geçerli bir X/Twitter gönderi bağlantısı değil.".into())
    })?;
    let response: FxResponse = super::get_json(client, &format!("{FXTWITTER_URL}/i/status/{id}"))
        .await
        .map_err(GifError::Unreadable)?;
    let tweet = response
        .tweet
        .ok_or_else(|| GifError::Unreadable(format!("fxtwitter yanıtında gönderi yok: {id}")))?;
    let mut videos = gif_sources(&tweet);
    if videos.is_empty()
        && let Some(quote) = tweet.quote.as_deref()
    {
        videos = gif_sources(quote);
    }
    let Some(first) = videos
        .first()
        .and_then(|video| super::media::fx_gif_url(video))
    else {
        return Ok(Vec::new());
    };
    let fx_up = fx_gif_service_up(client, &first).await;
    pick_gif_links(&videos, fx_up)
}

/// FxEmbed ayaktaysa onun GIF'leri; değilse X GIF'lerinin vx AVIF'leri, o da yoksa hata.
fn pick_gif_links(videos: &[String], fx_up: bool) -> Result<Vec<String>, GifError> {
    if fx_up {
        return Ok(videos
            .iter()
            .filter_map(|video| super::media::fx_gif_url(video))
            .collect());
    }
    let vx: Vec<String> = videos
        .iter()
        .filter_map(|video| super::media::vx_gif_url(video))
        .collect();
    if vx.is_empty() {
        Err(GifError::ServiceDown)
    } else {
        Ok(vx)
    }
}

async fn fx_gif_service_up(client: &reqwest::Client, link: &str) -> bool {
    match client.get(link).timeout(GIF_PROBE_TIMEOUT).send().await {
        Ok(response) => response.status().is_success(),
        Err(err) if err.is_timeout() => true,
        Err(err) => {
            debug!("FxEmbed GIF servisine ulaşılamadı: {err}");
            false
        }
    }
}

/// GIF'e çevrilecek videoların kaynak mp4'leri (`video.twimg.com`): her video için 480p'ye en
/// yakın sürüm. Çevrilemeyen video sayılmaz: yalnızca onu taşıyan tweet'te alıntıya bakılır.
fn gif_sources(tweet: &FxTweet) -> Vec<String> {
    tweet
        .media
        .videos
        .iter()
        .filter_map(|video| {
            mp4s(video)
                .min_by_key(|format| gif_variant_rank(format))
                .and_then(|format| format.url.as_deref())
                .or(video.url.as_deref())
                .filter(|url| super::media::fx_gif_url(url).is_some())
                .map(str::to_string)
        })
        .collect()
}

/// Küçük sıra daha iyi: kısa kenarı 480'i aşmayan en büyük, yoksa üstündeki en küçük; boyutu
/// bilinmeyende en düşük bit hızı.
fn gif_variant_rank(format: &FxFormat) -> (u8, u64) {
    let size = match (format.width, format.height) {
        (Some(width), Some(height)) => Some((u64::from(width), u64::from(height))),
        _ => format.url.as_deref().and_then(|url| {
            let caps = VARIANT_SIZE_REGEX.captures(url)?;
            Some((caps[1].parse().ok()?, caps[2].parse().ok()?))
        }),
    };
    match size.map(|(width, height)| width.min(height)) {
        Some(short) if short <= GIF_TARGET_SHORT_SIDE => (0, GIF_TARGET_SHORT_SIDE - short),
        Some(short) => (1, short),
        None => (2, format.bitrate.unwrap_or(u64::MAX)),
    }
}

/// Kaynağın çevirisini uygular. Yalnızca çevrilmesi gereken dilde ve X'in kendi (Grok) çevirisi
/// kabul edilir; FxEmbed'in yedek DeepL çevirisi yok sayılır.
fn apply_translation(
    post: &mut BuiltinPost,
    text: Option<&str>,
    source: Option<&str>,
    engine: &EngineSettings,
) {
    let text = text.map(str::trim).filter(|text| !text.is_empty());
    if let Some(text) = text
        && needs_translation(
            post.language.as_deref(),
            &engine.translation_target,
            engine.translate_english,
        )
    {
        post.text = strip_trailing_media_links(text);
        post.translation = Some(Translation {
            source: source.map(str::to_string).or_else(|| post.language.clone()),
        });
    }
}

fn non_empty(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

// ===================================== FxTwitter =====================================

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxResponse {
    code: Option<u16>,
    message: String,
    tweet: Option<FxTweet>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxTweet {
    id: Option<String>,
    url: Option<String>,
    text: String,
    lang: Option<String>,
    created_at: Option<String>,
    created_timestamp: Option<i64>,
    author: FxAuthor,
    likes: u64,
    retweets: u64,
    replies: u64,
    quotes: u64,
    views: Option<u64>,
    possibly_sensitive: bool,
    community_note: Option<FxText>,
    media: FxMedia,
    quote: Option<Box<FxTweet>>,
    translation: Option<FxTranslation>,
    replying_to: Option<String>,
    replying_to_status: Option<String>,
    /// X Makalesi: metin yalnızca makale adresidir, içerik buradadır.
    article: Option<FxArticle>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxAuthor {
    name: Option<String>,
    screen_name: String,
    avatar_url: Option<String>,
    verification: FxVerification,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxVerification {
    verified: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxText {
    text: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxArticle {
    id: Option<String>,
    title: Option<String>,
    preview_text: Option<String>,
    cover_media: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxMedia {
    all: Vec<FxMediaItem>,
    photos: Vec<FxMediaItem>,
    videos: Vec<FxMediaItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxMediaItem {
    #[serde(rename = "type")]
    kind: String,
    url: Option<String>,
    thumbnail_url: Option<String>,
    #[serde(rename = "altText")]
    alt_text: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    /// Saniye (ondalıklı).
    duration: Option<f64>,
    formats: Vec<FxFormat>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxFormat {
    url: Option<String>,
    container: Option<String>,
    bitrate: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxTranslation {
    text: Option<String>,
    source_lang: Option<String>,
    /// X'in kendi çevirisi `grok`; FxEmbed yedeği `deepl` gibi başka bir değer.
    provider: Option<String>,
}

fn fx_to_post(tweet: &FxTweet, fallback_url: &str, engine: &EngineSettings) -> BuiltinPost {
    let author = &tweet.author;
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        canonical_x_url(tweet.url.as_deref().unwrap_or(fallback_url)),
        x_author(
            author.name.as_deref(),
            &author.screen_name,
            author.avatar_url.clone(),
            author.verification.verified,
        ),
    );
    post.text = strip_trailing_media_links(&tweet.text);
    post.language = non_empty(tweet.lang.as_deref());
    post.created_at = tweet
        .created_timestamp
        .or_else(|| tweet.created_at.as_deref().and_then(parse_timestamp));
    post.stats = Stats {
        replies: tweet.replies,
        reposts: tweet.retweets,
        likes: tweet.likes,
        quotes: tweet.quotes,
        views: tweet.views,
    };
    post.sensitive = tweet.possibly_sensitive;
    post.community_note = tweet
        .community_note
        .as_ref()
        .and_then(|note| non_empty(note.text.as_deref()));
    let items = if tweet.media.all.is_empty() {
        tweet
            .media
            .photos
            .iter()
            .chain(&tweet.media.videos)
            .collect::<Vec<_>>()
    } else {
        tweet.media.all.iter().collect()
    };
    post.media = items.into_iter().filter_map(fx_media).collect();
    post.link_preview = tweet.article.as_ref().and_then(fx_article_preview);
    post.reply_to = reply_parent(
        tweet.replying_to.as_deref(),
        tweet.replying_to_status.as_deref(),
    );
    post.quote = tweet.quote.as_deref().and_then(|quoted| {
        let url = quoted
            .url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .map(canonical_x_url)
            .or_else(|| status_url(Some(&quoted.author.screen_name), quoted.id.as_deref()?))?;
        Some(Box::new(fx_to_post(quoted, &url, engine)))
    });
    fx_translation(&mut post, tweet.translation.as_ref(), engine);
    post
}

/// Yanıtın başındaki `@kullanıcı` dizisi X'te gösterilmez; kimin yanıtlandığını kartın
/// "Yanıtlanan" satırı söyler. Yalnızca ana gönderide: alıntı bloğunda o satır yoktur.
fn hide_reply_mentions(post: &mut BuiltinPost) {
    if post.reply_to.is_some() {
        post.text = strip_reply_mentions(&post.text);
    }
}

/// Baştaki `@kullanıcı` dizisini atar; yalnızca bahsetmeden oluşan metin olduğu gibi kalır.
fn strip_reply_mentions(text: &str) -> String {
    let mut rest = text.trim_start();
    while let Some(after) = rest.strip_prefix('@') {
        let len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let tail = &after[len..];
        // "@bungie's": bahsetme cümlenin parçası, kalır.
        if len == 0 || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            break;
        }
        rest = tail.trim_start();
    }
    if rest.is_empty() {
        text.to_string()
    } else {
        rest.to_string()
    }
}

/// FxEmbed X çevirisi yoksa kendi yedeğine (DeepL) düşer; yalnızca X'in Grok çevirisi kabul edilir.
fn fx_translation(
    post: &mut BuiltinPost,
    translation: Option<&FxTranslation>,
    engine: &EngineSettings,
) {
    let Some(translation) = translation else {
        return;
    };
    let provider = translation
        .provider
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if provider.contains("grok") || provider == "xai" || provider == "x-ai" {
        apply_translation(
            post,
            translation.text.as_deref(),
            translation.source_lang.as_deref(),
            engine,
        );
    } else {
        debug!(
            "Çeviri Grok'tan gelmedi ({provider:?}), kullanılmıyor: {}",
            post.url
        );
    }
}

/// X Makalesi, X arayüzündeki gibi başlık, özet ve kapaklı link kartı olur.
fn fx_article_preview(article: &FxArticle) -> Option<LinkPreview> {
    let page = url::Url::parse(&format!(
        "https://x.com/i/article/{}",
        article.id.as_deref()?
    ))
    .ok()?;
    let cover = article
        .cover_media
        .as_ref()
        .and_then(|cover| cover.pointer("/media_info/original_img_url")?.as_str());
    let preview = LinkPreview {
        site_name: Some("X Makalesi".to_string()),
        title: meta_value(article.title.clone(), TITLE_LIMIT)
            .map(|t| super::preview::plain_text(&t)),
        description: meta_value(article.preview_text.clone(), DESCRIPTION_LIMIT)
            .map(|text| super::preview::escape_preview_markdown(&text)),
        image: cover.and_then(|raw| link_preview_image(&page, raw)),
        url: super::preview::link_url(&page),
    };
    (!preview.is_empty()).then_some(preview)
}

fn mp4s(item: &FxMediaItem) -> impl Iterator<Item = &FxFormat> {
    item.formats
        .iter()
        .filter(|format| format.container.as_deref() == Some("mp4"))
}

fn fx_media(item: &FxMediaItem) -> Option<Media> {
    let url = item.url.as_deref()?;
    let (kind, url) = match item.kind.as_str() {
        // Görsel CDN'den tam çözünürlükle (name=orig) gelir.
        "photo" => (MediaKind::Image, card_image_url(url)),
        // Video indirilmez, CDN'den oynar: Discord limiti yok, en yüksek bit hızı seçilir.
        "video" => (
            MediaKind::Video,
            mp4s(item)
                .max_by_key(|format| format.bitrate.unwrap_or(0))
                .and_then(|format| format.url.clone())
                .unwrap_or_else(|| url.to_string()),
        ),
        // GIF servisi adresi `tweet_video` mp4'ünden türetilir.
        "gif" => (MediaKind::Gif, url.to_string()),
        _ => return None,
    };
    Some(Media {
        alt: item.alt_text.clone(),
        kind,
        url,
        poster: item.thumbnail_url.clone(),
        width: item.width,
        height: item.height,
        duration: item
            .duration
            .filter(|seconds| seconds.is_finite())
            .map(|seconds| duration_secs((seconds.max(0.0) * 1000.0).round() as u64)),
    })
}

// ===================================== VxTwitter =====================================

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxTweet {
    #[serde(rename = "tweetID")]
    tweet_id: Option<String>,
    #[serde(rename = "tweetURL")]
    tweet_url: Option<String>,
    text: String,
    user_name: Option<String>,
    user_screen_name: String,
    user_profile_image_url: Option<String>,
    date_epoch: Option<i64>,
    likes: u64,
    retweets: u64,
    replies: u64,
    lang: Option<String>,
    possibly_sensitive: bool,
    media_extended: Vec<VxMedia>,
    qrt: Option<Box<VxTweet>>,
    #[serde(rename = "communityNote")]
    community_note: Option<String>,
    /// Yalnızca X'in Grok çevirisiyle dolar; sağlayıcı kontrolü gerekmez.
    translation: Option<VxTranslation>,
    /// Saf retweet: vx gerçek içeriği buraya koyar, dış metni boşaltır.
    retweet: Option<Box<VxTweet>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxMedia {
    url: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    size: VxSize,
    thumbnail_url: Option<String>,
    duration_millis: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxSize {
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxTranslation {
    text: Option<String>,
    source_language: Option<String>,
}

fn vx_to_post(tweet: &VxTweet, fallback_url: &str, engine: &EngineSettings) -> BuiltinPost {
    if let Some(inner) = tweet.retweet.as_deref() {
        let mut post = vx_to_post(inner, fallback_url, engine);
        post.quote = None;
        return post;
    }
    let handle = tweet.user_screen_name.as_str();
    let url = non_empty(tweet.tweet_url.as_deref())
        .or_else(|| status_url(Some(handle), tweet.tweet_id.as_deref()?))
        .unwrap_or_else(|| fallback_url.to_string());
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        url,
        x_author(
            tweet.user_name.as_deref(),
            handle,
            tweet.user_profile_image_url.clone(),
            false,
        ),
    );
    post.text = strip_trailing_media_links(&super::unescape_html(&tweet.text));
    post.language = non_empty(tweet.lang.as_deref());
    post.created_at = tweet.date_epoch;
    post.stats = Stats {
        replies: tweet.replies,
        reposts: tweet.retweets,
        likes: tweet.likes,
        quotes: 0,
        views: None,
    };
    post.sensitive = tweet.possibly_sensitive;
    post.media = tweet.media_extended.iter().filter_map(vx_media).collect();
    post.quote = tweet
        .qrt
        .as_deref()
        .map(|quote| Box::new(vx_to_post(quote, "", engine)));
    post.community_note = non_empty(tweet.community_note.as_deref());
    if let Some(translation) = &tweet.translation {
        let text = translation.text.as_deref().map(super::unescape_html);
        apply_translation(
            &mut post,
            text.as_deref(),
            translation.source_language.as_deref(),
            engine,
        );
    }
    post
}

fn vx_media(item: &VxMedia) -> Option<Media> {
    let url = item.url.clone()?;
    let kind = match item.kind.as_deref() {
        Some("video") => MediaKind::Video,
        Some("gif") => MediaKind::Gif,
        Some("image") | None => MediaKind::Image,
        Some(other) => {
            debug!("Bilinmeyen vx medya türü atlandı ({other}): {url}");
            return None;
        }
    };
    Some(Media {
        alt: None,
        kind,
        url,
        poster: item.thumbnail_url.clone(),
        width: item.size.width,
        height: item.size.height,
        duration: item.duration_millis.map(duration_secs),
    })
}

#[cfg(test)]
mod tests;
