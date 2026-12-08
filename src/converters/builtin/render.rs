//! Medya planlama ve indirme katmanı (kart **yalnızca** Components V2 olarak gönderilir).
//!
//! Gönderinin medyası (video/görsel/GIF) bütçelerle paralel indirilir; indirilen dosyalar
//! `attachment://` referansıyla kartın **Media Gallery** bileşenine bağlanır. Klasik
//! `CreateEmbed` düzeni kaldırılmıştır.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serenity::all::CreateAttachment;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::{debug, warn};

use super::media::{self, DISCORD_FILE_LIMIT};
use super::{BuiltinPost, Media, MediaKind};
use crate::settings::{EngineSettings, SensitiveMode};

/// Per-send source/channel inputs used to derive spoiler presentation.
///
/// This is deliberately pure data: channel discovery happens in the message flow, while
/// deciding whether a post (or a quoted post) is hidden is deterministic and testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisibilityDecision {
    pub hide_sensitive: bool,
    pub hide_source_spoiler: bool,
    pub hide_manual_spoiler: bool,
}

impl VisibilityDecision {
    /// Builds the decision for one post. `channel_nsfw == None` means that channel metadata is
    /// unknown (including DMs), and therefore cannot opt sensitive content into visibility.
    pub fn for_post(
        post: &BuiltinPost,
        manual_spoiler: bool,
        mode: SensitiveMode,
        channel_nsfw: Option<bool>,
    ) -> Self {
        let hide_sensitive = post.sensitive
            && match mode {
                SensitiveMode::HideAlways => true,
                SensitiveMode::AllowInNsfw => channel_nsfw != Some(true),
            };
        Self {
            hide_sensitive,
            // Source spoilers are intentionally independent from NSFW mode. A source author
            // explicitly asked for a click-to-reveal spoiler, so NSFW channels never unhide it.
            hide_source_spoiler: post.source_spoiler,
            hide_manual_spoiler: manual_spoiler,
        }
    }

    pub fn hidden(self) -> bool {
        self.hide_sensitive || self.hide_source_spoiler || self.hide_manual_spoiler
    }
}

/// Clones a fetched post for one send and applies effective hidden state to every quote.
/// Cached `Arc<BuiltinPost>` entries remain immutable and retain source metadata.
pub fn apply_visibility(
    post: &BuiltinPost,
    manual_spoiler: bool,
    mode: SensitiveMode,
    channel_nsfw: Option<bool>,
) -> BuiltinPost {
    let decision = VisibilityDecision::for_post(post, manual_spoiler, mode, channel_nsfw);
    let mut visible = post.clone();
    visible.sensitive = decision.hidden();
    visible.quote = post
        .quote
        .as_deref()
        .map(|quote| Box::new(apply_visibility(quote, false, mode, channel_nsfw)));
    visible
}

/// Video **birleştirme** bütçesi.
///
/// Kart "anında" görünmelidir; yalnızca sesi ayrı akışta gelen platformlarda (Reddit) video
/// indirilip sesiyle birleştirilir ve bu iş bütçeyi aşarsa video kartta uzak bağlantıyla
/// (sessiz) oynar. Diğer tüm medya **hiç indirilmez** — CDN bağlantısı yeterlidir.
pub const VIDEO_MERGE_BUDGET: Duration = Duration::from_millis(5_000);

/// Videosu **ayrı ses akışıyla** sunulan platformlar (Reddit): video ve ses ayrı medya
/// playlist'lerinde gelir, sesli oynatma ancak ikisi indirilip tek MP4'e birleştirilerek
/// mümkündür. Bu yüzden bu platformlarda video indirme **medya yöntemi ayarından bağımsız**
/// olarak zorunludur (görseller ayarı izlemeye devam eder).
///
/// Spotify önizlemesi MP3'tür ve kartta oynamaz; kapakla tek MP4'e çevrilip ek olarak
/// gönderilir (bkz. `spotify_video`).
///
/// Twitch klibinin MP4 adresi ~24 saat geçerli bir imza taşır: dosya olarak eklenir ki
/// imza süresi dolunca eski mesajlarda video kaybolmasın (sığmazsa imzalı adres oynar).
fn video_requires_download(platform_key: &str) -> bool {
    matches!(platform_key, "reddit" | "spotify" | "twitch")
}

/// Ayarlardan türetilen render davranışı (**tek mod: doğrudan**).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderOptions {
    /// Video **zorunlu** indirilir (platform gereği): Reddit'te ses ayrı akışta tutulduğu
    /// için kart içi video ancak video+ses birleştirilerek sesli oynar.
    pub video_requires_download: bool,
    pub max_images: u8,
    pub max_video_mb: u8,
    /// Hedef kanaldaki dosya başına Discord sınırı (bayt); bilinmiyorsa varsayılan.
    pub file_limit: u64,
    pub show_metrics: bool,
    pub show_timestamp: bool,
    pub show_community_note: bool,
    pub show_quote: bool,
}

impl RenderOptions {
    /// Platforma göre uyarlanmış render seçenekleri.
    ///
    /// Kart tek modda çalışır: **hiçbir medya indirilmez** (görseller/GIF'ler CDN
    /// bağlantısıyla kartın içinde gösterilir). **İstisnalar** sesi ayrı akışta gelen
    /// Reddit videosu ve Spotify önizlemesidir ([`Self::video_requires_download`]).
    pub fn from_engine(engine: &EngineSettings, platform_key: &str) -> Self {
        Self {
            video_requires_download: video_requires_download(platform_key),
            // Components V2 galerisi 10 öğeye kadar destekler.
            max_images: super::v2::MEDIA_GALLERY_LIMIT as u8,
            max_video_mb: engine.max_video_mb,
            file_limit: DISCORD_FILE_LIMIT,
            show_metrics: engine.show_metrics,
            show_timestamp: engine.show_timestamp,
            show_community_note: engine.show_community_note,
            show_quote: engine.show_quote,
        }
    }

    /// Video indirme üst sınırı. Zipline açıksa video Discord'a yüklenmez: hedefin Discord
    /// sınırı yerine barındırma sınırı ([`super::zipline::MAX_BYTES`]) geçerlidir.
    pub fn max_video_bytes(&self) -> u64 {
        let limit = if super::zipline::domain().is_some() {
            super::zipline::MAX_BYTES
        } else {
            self.file_limit
        };
        (self.max_video_mb as u64 * 1024 * 1024).min(limit)
    }

    /// Discord'a ek olarak gönderilebilecek video üst sınırı: ayar ne olursa olsun hedefin
    /// Discord sınırını aşmaz.
    pub fn max_attachment_bytes(&self) -> u64 {
        (self.max_video_mb as u64 * 1024 * 1024).min(self.file_limit)
    }

    /// Dosya Discord'a ek olarak gönderilebilir mi (Zipline başarısızsa daha büyük video inmiş
    /// olabilir; sınırı aşan ek gönderimi tümden düşürürdü).
    pub fn fits_attachment(&self, len: usize) -> bool {
        len as u64 <= self.max_attachment_bytes()
    }
}

/// İndirme planı (**tek mod: doğrudan**): hangi medya kartın içinde gösterilecek.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaPlan {
    /// Kartta gösterilecek görsel URL'leri (CDN bağlantısı; indirilmez).
    pub remote_images: Vec<String>,
    /// Kartın içinde oynayacak video URL'i.
    pub video: Option<String>,
    /// Animasyonlu GIF kaynakları (X: sessiz mp4) → kartta gerçek `.gif` olarak gösterilir.
    pub gifs: Vec<String>,
}

/// Medya indirme sonucu.
#[derive(Debug, Clone, Default)]
pub struct ResolvedMedia {
    /// Embed'de gösterilecek görseller (`attachment://...` veya uzak URL).
    pub images: Vec<String>,
    /// Mesaja eklenecek dosyalar.
    pub attachments: Vec<CreateAttachment>,
    /// Botun ürettiği video: ek olarak gönderildiyse `attachment://` referansı, Zipline'a
    /// yüklendiyse herkese açık adresi.
    pub attached_video: Option<String>,
    /// Video eklenemediyse doğrudan bağlantı (mesaj metnine yazılır).
    pub video_link: Option<String>,
    /// Ekler gönderilene dek bellekte durur; yuva bu değerle birlikte serbest kalır.
    pub(super) memory_slot: Option<Arc<OwnedSemaphorePermit>>,
}

/// Aynı anda bellekte tutulabilecek medya eki bütçesi (MiB). Bir ek gönderim sırasında iki kopya
/// (dosya + multipart gövde) tutar: 100 MiB ~200 MB eder, 256 MB sınırına sığar. Kart üst sınırı
/// kadar yer ayırır; yer yoksa beklemez, uzak bağlantıya düşer.
const MEDIA_BUDGET_MIB: usize = 100;
static MEDIA_SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MEDIA_BUDGET_MIB)));

/// Gönderi medyasını indirme planına çevirir.
///
/// Gönderiye **hiç medya eklenmemişse** (alıntılayan kişi görsel/video eklemediyse) alıntı
/// **zincirindeki** ilk medya plana alınır: önce alıntılanan gönderi, o da medyasızsa onun
/// alıntısı (3 seviyeye kadar). X'in kendi kartı da böyle yapar: alıntılayan medya
/// eklemediyse alıntının (veya alıntının alıntısının) videosu kartın içinde oynar.
pub fn plan_media(post: &BuiltinPost, options: &RenderOptions) -> MediaPlan {
    let mut plan = MediaPlan::default();
    let max_images = options.max_images as usize;

    for media in &post.media {
        push_media(&mut plan, media, max_images);
    }

    let mut next = post.quote.as_deref();
    while let Some(candidate) = next {
        // A quote hidden by the per-send visibility decision must not leak its media into
        // the parent card's fallback gallery. The quote remains in the model so its text can
        // still be rendered as a spoiler, but its media is not promoted to the main gallery.
        if !options.show_quote
            || !plan_is_empty(&plan)
            || candidate.sensitive
            || candidate.source_spoiler
        {
            break;
        }
        for media in &candidate.media {
            push_media(&mut plan, media, max_images);
        }
        next = candidate.quote.as_deref();
    }

    // Link kartı (X'in link önizlemesi): gönderide gösterilecek medya yoksa önizleme görseli
    // galeriye eklenir. İndirilmez: `og:image` adresi doğrudan gösterilir.
    if max_images > 0
        && plan_is_empty(&plan)
        && let Some(image) = post
            .link_preview
            .as_ref()
            .filter(|preview| !preview.is_empty())
            .and_then(|preview| preview.image.as_deref())
    {
        plan.remote_images.push(image.to_string());
    }

    plan
}

/// Planda gösterilecek medya var mı?
fn plan_is_empty(plan: &MediaPlan) -> bool {
    plan.video.is_none() && plan.gifs.is_empty() && plan.remote_images.is_empty()
}

/// Tek bir medyayı plana ekler: GIF'ler ayrı tutulur, ilk video kazanır, görseller
/// `max_images` ile sınırlanır.
fn push_media(plan: &mut MediaPlan, media: &Media, max_images: usize) {
    // Animasyonlu GIF: sessiz mp4 olarak indirilir ve gerçek `.gif`'e çevrilir
    // (video oynatıcısı çıkmasın diye video alanına konmaz).
    // Ancak servis yalnızca belirli platformları (örn. Twitter) destekler;
    // dönüştürülemeyen (Reddit vb.) mp4 formatındaki GIF'ler video olarak işlenir
    // ki kartta kırık görsel yerine oynatılabilir bir video çıksın.
    if media.kind == MediaKind::Gif && media::gif_convert_url(&media.url).is_some() {
        if plan.gifs.len() < max_images {
            plan.gifs.push(media.url.clone());
        }
        return;
    }
    // Servisin desteklemediği GIF (örn. Reddit i.redd.it/*.mp4): video olarak devam et.

    if media.is_video() {
        if plan.video.is_none() {
            plan.video = Some(media.url.clone());
        }
        return;
    }

    if plan.remote_images.len() >= max_images {
        return;
    }
    plan.remote_images.push(media.url.clone());
}

/// Planı uygular: **hiçbir medya indirilmez** (görseller/GIF'ler CDN bağlantısıyla kartta
/// gösterilir). **Tek istisna** sesi ayrı akışta gelen Reddit videosudur: sesli oynatma için
/// video+ses birleştirilir ve sonuç mesaja **ek** olarak gönderilir; bütçe dolarsa video
/// kartta uzak bağlantıyla (sessiz) oynar. Spotify önizlemesi de aynı yoldan kapakla MP4'e
/// çevrilir; üretilemezse Spotify kartı uzak bağlantıyı kullanmaz (bkz. `v2::build_payload`).
pub async fn resolve_media(
    client: &reqwest::Client,
    post: &BuiltinPost,
    plan: &MediaPlan,
    options: &RenderOptions,
) -> ResolvedMedia {
    let mut resolved = direct_media(plan);
    attach_card_files(post, &mut resolved);
    let pixiv = post.platform == crate::converters::parser::Platform::Pixiv;
    let video_url = plan
        .video
        .as_ref()
        .filter(|_| options.video_requires_download);
    if !pixiv && video_url.is_none() {
        return resolved;
    }
    let reserve = if pixiv {
        PIXIV_IMAGE_LIMIT * super::pixiv::MAX_PAGES as u64
    } else {
        options.max_video_bytes()
    }
    .div_ceil(1024 * 1024) as u32;
    resolved.memory_slot = MEDIA_SLOTS
        .clone()
        .try_acquire_many_owned(reserve)
        .ok()
        .map(Arc::new);
    if pixiv {
        if resolved.memory_slot.is_some() {
            attach_pixiv_images(post, &mut resolved).await;
        } else {
            for url in &mut resolved.images {
                if let Some(mirror) = super::pixiv::mirror(url) {
                    *url = mirror;
                }
            }
        }
    }
    if let Some(video_url) = video_url {
        attach_video(client, post, video_url, options, &mut resolved).await;
    }
    if resolved.attachments.is_empty() {
        resolved.memory_slot = None;
    }
    resolved
}

/// Kart sonradan düzenlenirken (zenginleştirme) yeni kartın ürettiği ekler eklenmiş medya.
pub fn with_card_files(base: &ResolvedMedia, post: &BuiltinPost) -> ResolvedMedia {
    let mut resolved = base.clone();
    attach_card_files(post, &mut resolved);
    resolved
}

/// Özel kartın bellekte ürettiği ekler (Steam fiyat grafiği): indirme yoktur, küçük oldukları
/// için bellek yuvası ayrılmaz.
fn attach_card_files(post: &BuiltinPost, resolved: &mut ResolvedMedia) {
    let Some(card) = post.custom_card.as_ref() else {
        return;
    };
    for file in &card.files {
        resolved.attachments.push(CreateAttachment::bytes(
            file.bytes.to_vec(),
            file.name.clone(),
        ));
    }
}

/// Videoyu ek olarak indirmeyi dener; bellek yuvası yoksa ya da indirilemezse uzak yedeğe düşer.
async fn attach_video(
    client: &reqwest::Client,
    post: &BuiltinPost,
    video_url: &str,
    options: &RenderOptions,
    resolved: &mut ResolvedMedia,
) {
    // `download_video`: Reddit videolarında video+ses birleştirmesini, Spotify önizlemesinde
    // kapak+ses MP4 üretimini dener (ffmpeg'siz). Spotify için kapak, medyanın posteridir.
    let max_bytes = options.max_video_bytes();
    let poster = post
        .media
        .iter()
        .find(|media| media.url == video_url)
        .and_then(|media| media.poster.clone());
    let file = if resolved.memory_slot.is_some() {
        let client = client.clone();
        let url = video_url.to_string();
        let handle = tokio::spawn(async move {
            media::download_video(&client, &url, poster.as_deref(), max_bytes).await
        });
        within(VIDEO_MERGE_BUDGET, handle).await
    } else {
        debug!("Medya bellek yuvaları dolu, video indirilmiyor: {video_url}");
        None
    };

    let Some(file) = file else {
        // İndirilemedi ya da bütçe doldu: video kartın içinde uzak bağlantıyla (sessiz) oynar.
        debug!(
            "Video ek olarak indirilemedi (bütçe {} ms), uzak bağlantı kullanılıyor: {video_url}",
            VIDEO_MERGE_BUDGET.as_millis()
        );
        return;
    };
    // Zipline açıksa video oraya yüklenir ve kart onun adresinden oynar (Discord'a ek
    // yüklemekten çok daha hızlı); yükleme başarısızsa ek yoluna düşülür.
    if super::zipline::domain().is_some() {
        match super::zipline::upload(client, &file).await {
            Ok(url) => {
                resolved.attached_video = Some(url);
                resolved.video_link = None;
                return;
            }
            Err(err) => warn!("Video Zipline'a yüklenemedi, ek olarak denenecek: {err}"),
        }
    }
    if !options.fits_attachment(file.bytes.len()) {
        debug!(
            "Video Discord ek sınırını aşıyor ({} bayt), uzak bağlantı kullanılıyor: {video_url}",
            file.bytes.len()
        );
        return;
    }
    let name = attachment_name(&file.filename, post.sensitive);
    resolved
        .attachments
        .push(media::to_attachment(file, post.sensitive));
    resolved.attached_video = Some(format!("attachment://{name}"));
    // Video artık kartın içinde (ek olarak) oynar: uzak bağlantıya gerek yok.
    resolved.video_link = None;
}

/// Medyayı **hiç indirmeden** karta bağlar (kartın tek modu).
///
/// - Görseller: CDN'in hafif `large` varyantı (kart anında yüklenir).
/// - Video: veri aşamasında seçilen mp4 varyantı kartın içinde oynar.
/// - GIF: vxTwitter gifconvert servisi → gerçek animasyonlu görsel olarak kartta oynar.
///
/// Hiçbir ağ isteği yapılmaz: bu yüzden medya fazı ~0 ms'dir ve Discord'a dosya yüklenmez.
pub fn direct_media(plan: &MediaPlan) -> ResolvedMedia {
    let mut resolved = ResolvedMedia {
        // Video kartın içinde oynar (medya galerisinin ilk öğesi).
        video_link: plan.video.clone(),
        ..ResolvedMedia::default()
    };

    resolved.images.extend(
        plan.remote_images
            .iter()
            .map(|url| media::card_image_url(url)),
    );
    resolved
        .images
        .extend(plan.gifs.iter().map(|url| remote_gif_url(url)));

    resolved
}

/// Dosya eki olarak indirilemeyen veya doğrudan moddaki GIF'in uzak bağlantısı:
/// vxTwitter gifconvert servisi (`gifconvert.vxtwitter.com`) varsa animasyonlu AVIF
/// bağlantısı kullanılır (kartta animasyonlu görsel gibi oynar), yoksa orijinal bağlantı korunur.
pub fn remote_gif_url(url: &str) -> String {
    media::gif_convert_url(url).unwrap_or_else(|| url.to_string())
}

/// Tek Pixiv görseli için indirme sınırı. Discord sınırı ek başınadır; bu değer belleği korur.
const PIXIV_IMAGE_LIMIT: u64 = 5 * 1024 * 1024;

/// Pixiv görselleri yalnızca Pixiv Referer'ıyla verilir ve Discord bu başlığı gönderemez;
/// Referer istemeyen ayna da önbelleğinde olmayan görseli Discord'un bekleme süresinden geç
/// verir. Görseller bu yüzden paralel indirilip mesaja ek olarak konur. Bütçe içinde
/// indirilemeyen görsel aynadan gösterilir.
async fn attach_pixiv_images(post: &BuiltinPost, resolved: &mut ResolvedMedia) {
    let deadline = tokio::time::Instant::now() + VIDEO_MERGE_BUDGET;
    let handles: Vec<_> = resolved
        .images
        .iter()
        .map(|url| {
            let url = url.clone();
            tokio::spawn(async move {
                let headers = super::pixiv::image_headers(&url)?;
                media::download_with(&url, PIXIV_IMAGE_LIMIT, &headers).await
            })
        })
        .collect();
    let urls = std::mem::take(&mut resolved.images);
    for (url, handle) in urls.into_iter().zip(handles) {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(file) = within(remaining, handle).await {
            let name = attachment_name(&file.filename, post.sensitive);
            resolved
                .attachments
                .push(media::to_attachment(file, post.sensitive));
            resolved.images.push(format!("attachment://{name}"));
        } else {
            debug!("Pixiv görseli indirilemedi, aynadan gösteriliyor: {url}");
            resolved
                .images
                .push(super::pixiv::mirror(&url).unwrap_or(url));
        }
    }
}

/// Bir indirme görevini **süre bütçesi** içinde bekler. Bütçe dolarsa görev iptal edilir
/// (yarıda kalan indirme ağ trafiğini de tüketmez) ve `None` döner; çağıran taraf uzak
/// bağlantıya düşerek kartı yine anında gönderir.
async fn within<T>(budget: Duration, mut handle: tokio::task::JoinHandle<Option<T>>) -> Option<T> {
    match tokio::time::timeout(budget, &mut handle).await {
        Ok(Ok(value)) => value,
        // Görev panikledi: dönüşüm bozulmaz, medya uzak bağlantıya düşer.
        Ok(Err(_)) => None,
        Err(_) => {
            handle.abort();
            None
        }
    }
}

/// 999 → `999`, 1_234 → `1.2K`, 12_000 → `12K`, 1_500_000 → `1.5M`
pub fn format_count(value: u64) -> String {
    fn scaled(value: u64, divisor: f64, suffix: &str) -> String {
        let text = format!("{:.1}", value as f64 / divisor);
        let text = text.trim_end_matches(".0").to_string();
        format!("{text}{suffix}")
    }

    // Üst sınırlar yuvarlamayı hesaba katar: 999_950 "1000K" değil "1M" yazılır.
    match value {
        0..=999 => value.to_string(),
        1_000..=999_949 => scaled(value, 1_000.0, "K"),
        999_950..=999_949_999 => scaled(value, 1_000_000.0, "M"),
        _ => scaled(value, 1_000_000_000.0, "B"),
    }
}

/// Kullanıcı kaynaklı metinlerde Discord markdown'ını etkisiz hâle getirir.
///
/// **`_` kaçırılmaz:** Discord (CommonMark) **kelime içindeki** alt çizgileri vurgu
/// başlatıcı saymaz; `world_record_egg` gibi kullanıcı adları olduğu gibi görünür.
/// Kaçırıldığında kart, kullanıcı adında olmayan bir `\` gösteriyordu
/// (`world\_record\_egg`).
pub fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '*' | '~' | '`' | '|' | '>' | '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Spoiler dosyalarında `attachment://` referansının gerçek dosya adını verir.
fn attachment_name(filename: &str, spoiler: bool) -> String {
    if spoiler {
        format!("SPOILER_{filename}")
    } else {
        filename.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::{Author, LinkPreview, Media, MediaKind};
    use crate::converters::parser::Platform;
    use crate::settings::EngineSettings;

    fn options() -> RenderOptions {
        RenderOptions::from_engine(&EngineSettings::default(), "twitter")
    }

    fn image(url: &str) -> Media {
        Media {
            alt: None,
            kind: MediaKind::Image,
            url: url.to_string(),
            poster: None,
            width: Some(1200),
            height: Some(800),
            duration: None,
        }
    }

    fn video(url: &str, poster: &str) -> Media {
        Media {
            alt: None,
            kind: MediaKind::Video,
            url: url.to_string(),
            poster: Some(poster.to_string()),
            width: Some(1280),
            height: Some(720),
            duration: Some(30),
        }
    }

    fn gif(url: &str) -> Media {
        Media {
            alt: None,
            kind: MediaKind::Gif,
            url: url.to_string(),
            poster: Some("https://cdn/poster.jpg".to_string()),
            width: Some(540),
            height: Some(370),
            duration: None,
        }
    }

    fn sample_post() -> BuiltinPost {
        let mut post = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/kullanici/status/1",
            Author::new("Ad", "kullanici"),
        );
        post.text = "merhaba dünya".to_string();
        post
    }

    #[test]
    fn only_reddit_spotify_and_twitch_require_a_video_download() {
        let engine = EngineSettings::default();
        assert!(
            RenderOptions::from_engine(&engine, "reddit").video_requires_download,
            "Reddit: ses ayrı akışta → video zorunlu indirilir"
        );
        assert!(
            RenderOptions::from_engine(&engine, "spotify").video_requires_download,
            "Spotify: MP3 önizleme kapakla MP4'e çevrilir"
        );
        assert!(
            RenderOptions::from_engine(&engine, "twitch").video_requires_download,
            "Twitch: imzalı adresin süresi dolar → dosya olarak eklenir"
        );
        for platform in ["twitter", "instagram", "bluesky", "tiktok"] {
            assert!(
                !RenderOptions::from_engine(&engine, platform).video_requires_download,
                "{platform}: indirme yok"
            );
        }
    }

    #[test]
    fn plan_keeps_first_video_and_limits_images() {
        let mut post = sample_post();
        post.media = vec![
            image("https://cdn/1.jpg"),
            video("https://cdn/v1.mp4", "https://cdn/v1.jpg"),
            video("https://cdn/v2.mp4", "https://cdn/v2.jpg"),
            image("https://cdn/2.jpg"),
            image("https://cdn/3.jpg"),
        ];
        let mut options = options();
        options.max_images = 2;

        let plan = plan_media(&post, &options);
        assert_eq!(
            plan.video.as_deref(),
            Some("https://cdn/v1.mp4"),
            "ilk video kazanır"
        );
        assert_eq!(
            plan.remote_images,
            vec![
                "https://cdn/1.jpg".to_string(),
                "https://cdn/2.jpg".to_string()
            ],
            "görseller `max_images` ile sınırlanır ve bağlantı olarak kalır"
        );
    }

    #[test]
    fn gifs_are_planned_separately_from_videos() {
        let mut post = sample_post();
        post.media = vec![gif("https://video.twimg.com/tweet_video/x.mp4")];

        let plan = plan_media(&post, &options());
        assert_eq!(plan.gifs.len(), 1, "GIF'ler ayrı tutulur");
        assert!(plan.video.is_none(), "GIF video alanına konmaz");
    }

    #[test]
    fn quote_media_is_used_when_the_post_has_none() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.media = vec![video("https://cdn/q.mp4", "https://cdn/q.jpg")];
        post.quote = Some(Box::new(quote));

        let plan = plan_media(&post, &options());
        assert_eq!(plan.video.as_deref(), Some("https://cdn/q.mp4"));
    }

    #[test]
    fn direct_media_never_downloads_anything() {
        let mut post = sample_post();
        post.media = vec![
            image("https://cdn/1.jpg"),
            gif("https://video.twimg.com/tweet_video/x.mp4"),
            video("https://cdn/v1.mp4", "https://cdn/v1.jpg"),
        ];
        let plan = plan_media(&post, &options());
        let resolved = direct_media(&plan);

        assert!(resolved.attachments.is_empty(), "Discord'a dosya yüklenmez");
        assert!(resolved.attached_video.is_none());
        assert_eq!(resolved.video_link.as_deref(), Some("https://cdn/v1.mp4"));
        assert_eq!(
            resolved.images,
            vec![
                "https://cdn/1.jpg".to_string(),
                "https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2Fx.mp4".to_string(),
            ],
            "görsel CDN bağlantısı + GIF servisi bağlantısı"
        );
    }

    #[tokio::test]
    async fn non_reddit_videos_are_not_downloaded() {
        let client = reqwest::Client::new();
        let mut post = sample_post();
        post.media = vec![video("https://cdn/v1.mp4", "https://cdn/v1.jpg")];
        let options = options();
        let plan = plan_media(&post, &options);

        let resolved = resolve_media(&client, &post, &plan, &options).await;
        assert!(resolved.attachments.is_empty(), "indirme yok");
        assert_eq!(resolved.video_link.as_deref(), Some("https://cdn/v1.mp4"));
    }

    /// Yuvalar doluyken video belleğe alınmaz, uzak bağlantıya düşülür; yuva boşalınca geri gelir.
    #[tokio::test]
    async fn full_media_slots_fall_back_to_the_remote_link() {
        let held = MEDIA_SLOTS
            .clone()
            .acquire_many_owned(MEDIA_BUDGET_MIB as u32)
            .await
            .unwrap();
        let client = reqwest::Client::new();
        let mut post = sample_post();
        post.platform = Platform::Twitch;
        post.media = vec![video("https://cdn/v1.mp4", "https://cdn/v1.jpg")];
        let options = RenderOptions::from_engine(&EngineSettings::default(), "twitch");
        let plan = plan_media(&post, &options);

        let resolved = resolve_media(&client, &post, &plan, &options).await;
        assert!(resolved.attachments.is_empty());
        assert_eq!(resolved.video_link.as_deref(), Some("https://cdn/v1.mp4"));

        drop(held);
        assert_eq!(MEDIA_SLOTS.available_permits(), MEDIA_BUDGET_MIB);
    }

    #[test]
    fn video_size_limit_never_exceeds_discord_limit() {
        let mut options = options();
        options.max_video_mb = u8::MAX;
        assert_eq!(options.max_video_bytes(), DISCORD_FILE_LIMIT);
        options.file_limit = 100 * 1024 * 1024;
        assert_eq!(options.max_video_bytes(), 100 * 1024 * 1024);
        options.max_video_mb = 8;
        assert_eq!(options.max_video_bytes(), 8 * 1024 * 1024);
    }

    /// Zipline başarısızken inen büyük video ek olarak gönderilmez.
    #[test]
    fn oversized_video_is_not_attached() {
        let mut options = options();
        options.max_video_mb = u8::MAX;
        let limit = DISCORD_FILE_LIMIT as usize;
        assert!(options.fits_attachment(limit));
        assert!(!options.fits_attachment(limit + 1));
        options.max_video_mb = 8;
        assert!(!options.fits_attachment(8 * 1024 * 1024 + 1));
    }

    #[test]
    fn counts_and_markdown_are_formatted_for_discord() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(1_234), "1.2K");
        assert_eq!(format_count(2_500_000), "2.5M");
        assert_eq!(
            escape_markdown("**kalın** [link]"),
            "\\*\\*kalın\\*\\* \\[link\\]"
        );
        assert_eq!(escape_markdown("normal metin"), "normal metin");
        // Discord kelime içi `_`yi vurgu saymaz: kaçış eklenirse kartta `\` görünür.
        assert_eq!(escape_markdown("world_record_egg"), "world_record_egg");
    }

    #[test]
    fn link_preview_image_is_planned_only_for_media_less_posts() {
        let options = options();
        let mut post = sample_post();
        post.link_preview = Some(link_preview(Some("https://cdn.example.com/onizleme.jpg")));

        assert_eq!(
            plan_media(&post, &options).remote_images,
            vec!["https://cdn.example.com/onizleme.jpg".to_string()],
            "medyasız gönderide önizleme görseli galeriye girer"
        );

        // Gönderi kendi medyasını taşıyorsa link kartı görseli plana alınmaz.
        post.media = vec![image("https://cdn/1.jpg")];
        assert_eq!(
            plan_media(&post, &options).remote_images,
            vec!["https://cdn/1.jpg".to_string()]
        );
    }

    #[test]
    fn link_preview_without_image_leaves_the_plan_untouched() {
        let options = options();
        let mut post = sample_post();
        post.link_preview = Some(link_preview(None));

        let plan = plan_media(&post, &options);
        assert!(
            plan.remote_images.is_empty(),
            "görsel yoksa galeri boş kalır"
        );
        assert!(plan_is_empty(&plan));
    }

    #[test]
    fn visibility_matrix_keeps_nsfw_mode_and_spoilers_distinct() {
        let mut post = sample_post();
        post.sensitive = true;

        let hidden =
            VisibilityDecision::for_post(&post, false, SensitiveMode::HideAlways, Some(true));
        assert!(hidden.hidden());

        let visible =
            VisibilityDecision::for_post(&post, false, SensitiveMode::AllowInNsfw, Some(true));
        assert!(
            !visible.hidden(),
            "NSFW metadata is allowed in a known NSFW channel"
        );

        let safe =
            VisibilityDecision::for_post(&post, false, SensitiveMode::AllowInNsfw, Some(false));
        assert!(safe.hidden());
        let unknown = VisibilityDecision::for_post(&post, false, SensitiveMode::AllowInNsfw, None);
        assert!(unknown.hidden(), "unknown metadata fails closed");

        post.sensitive = false;
        post.source_spoiler = true;
        assert!(
            VisibilityDecision::for_post(&post, false, SensitiveMode::AllowInNsfw, Some(true),)
                .hidden(),
            "source spoilers are always hidden"
        );
        assert!(
            apply_visibility(&post, false, SensitiveMode::AllowInNsfw, Some(true)).sensitive,
            "source spoiler remains hidden even in NSFW channels"
        );
        assert!(
            apply_visibility(&post, true, SensitiveMode::AllowInNsfw, Some(true)).sensitive,
            "manual spoilers remain hidden in NSFW channels"
        );
    }

    #[test]
    fn visibility_applies_to_quotes_and_prevents_hidden_quote_media_fallback() {
        let mut post = sample_post();
        let mut quote = sample_post();
        quote.text = "gizli alıntı".to_string();
        quote.sensitive = true;
        quote.media = vec![image("https://cdn/hidden.jpg")];
        post.quote = Some(Box::new(quote));

        let visible = apply_visibility(&post, false, SensitiveMode::AllowInNsfw, Some(false));
        assert!(visible.quote.as_deref().unwrap().sensitive);
        let plan = plan_media(&visible, &options());
        assert!(
            plan_is_empty(&plan),
            "hidden quote media must not enter parent gallery"
        );

        let mut nested = sample_post();
        nested.media = vec![image("https://cdn/nested.jpg")];
        let mut post_with_nested = post;
        post_with_nested.quote.as_mut().unwrap().quote = Some(Box::new(nested));
        let filtered = apply_visibility(
            &post_with_nested,
            false,
            SensitiveMode::AllowInNsfw,
            Some(false),
        );
        assert!(plan_is_empty(&plan_media(&filtered, &options())));
    }

    #[test]
    fn spoiler_attachment_reference_matches_the_uploaded_filename() {
        let filename = attachment_name("video.mp4", true);
        assert_eq!(filename, "SPOILER_video.mp4");
        let attachment = media::to_attachment(
            media::MediaFile {
                bytes: vec![1, 2, 3],
                filename: "video.mp4".to_string(),
                mime: "video/mp4".to_string(),
            },
            true,
        );
        assert_eq!(attachment.filename, filename);
    }

    /// Örnek link kartı (X'in harici bağlantı önizlemesi).
    fn link_preview(image: Option<&str>) -> LinkPreview {
        LinkPreview {
            url: "https://example.com/haber".to_string(),
            title: Some("Haber başlığı".to_string()),
            description: Some("Kısa açıklama".to_string()),
            image: image.map(str::to_string),
            site_name: Some("example.com".to_string()),
        }
    }

    #[tokio::test]
    async fn pixiv_images_that_cannot_be_downloaded_fall_back_to_the_mirror() {
        let mut post = sample_post();
        post.platform = Platform::Pixiv;
        // Pixiv görseli olmayan adres indirilmez; aynası da olmadığı için olduğu gibi kalır.
        let mut resolved = ResolvedMedia {
            images: vec![
                "https://i.pximg.net/img-master/a b.jpg".to_string(),
                "https://cdn.example/x.jpg".to_string(),
            ],
            ..ResolvedMedia::default()
        };
        attach_pixiv_images(&post, &mut resolved).await;
        assert!(resolved.attachments.is_empty());
        assert_eq!(
            resolved.images,
            [
                "https://i.pximg.net/img-master/a b.jpg",
                "https://cdn.example/x.jpg"
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires live Pixiv access; run explicitly"]
    async fn live_pixiv_images_are_attached() {
        let mut post = sample_post();
        post.platform = Platform::Pixiv;
        let mut resolved = ResolvedMedia {
            images: (0..4)
                .map(|page| {
                    format!(
                        "https://i.pximg.net/img-master/img/2026/10/24/00/01/14/151194171_p{page}_master1200.jpg"
                    )
                })
                .collect(),
            ..ResolvedMedia::default()
        };
        let started = std::time::Instant::now();
        attach_pixiv_images(&post, &mut resolved).await;
        println!("{:?} {:?}", started.elapsed(), resolved.images);
        assert_eq!(resolved.attachments.len(), 4);
        assert!(
            resolved
                .images
                .iter()
                .all(|url| url.starts_with("attachment://"))
        );
    }
}
