//! Media planning and download layer (the card is sent **only** as Components V2).
//!
//! The post's media (video/image/GIF) are resolved in parallel within time budgets; downloaded
//! files are linked to the card's **Media Gallery** as `attachment://` references.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serenity::all::CreateAttachment;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::debug;

use super::media::{self, DISCORD_FILE_LIMIT};
use super::{BuiltinPost, Media, MediaKind};
use crate::locale::Lang;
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
    visible.reply_to = post
        .reply_to
        .as_deref()
        .map(|parent| Box::new(apply_visibility(parent, false, mode, channel_nsfw)));
    visible
}

/// Budget for **merging** a video.
///
/// The card should appear instantly. Only platforms with a separate audio stream (Reddit) have
/// their video downloaded and merged with its sound; past this budget the video plays in the card
/// from the remote link (silent). All other media are **never downloaded**: the CDN link is enough.
pub const VIDEO_MERGE_BUDGET: Duration = Duration::from_millis(5_000);

/// Platforms whose video comes with a **separate audio stream** (Reddit): playback with sound
/// requires downloading both and merging them into one MP4, so the video download is mandatory
/// here, **regardless of the media method setting** (images still follow it).
///
/// The Spotify preview is an MP3 and does not play on a card; it is turned into an MP4 with the
/// cover and attached (see `spotify_video`).
///
/// Facebook's MP4 address is signed and expires; the file is attached so old cards keep playing.
/// The same holds for Twitch, but its card does not wait: the video is added later
/// ([`keeps_video`]).
fn video_requires_download(platform_key: &str) -> bool {
    matches!(platform_key, "reddit" | "spotify" | "facebook")
}

/// The card goes out right away with the remote video address, which is not permanent (Twitch: ~20
/// h; Kick: a third-party service): the video is downloaded in the background and attached to the
/// card.
pub fn keeps_video(platform: crate::converters::parser::Platform) -> bool {
    use crate::converters::parser::Platform;
    matches!(platform, Platform::Twitch | Platform::Kick)
}

/// Size limit of a video attached in the background: even in a boosted server it must not use up
/// the shared memory budget ([`MEDIA_BUDGET_MIB`]) and block the videos users are waiting for.
const KEPT_VIDEO_MAX_BYTES: u64 = 25 * 1024 * 1024;
/// Maximum wait for the video in the background or in Apps → Refresh.
const KEPT_VIDEO_BUDGET: Duration = Duration::from_secs(15);

/// Render behavior derived from the settings (**single mode: direct**).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each bool is a separate server setting, toggled independently"
)]
pub struct RenderOptions {
    /// The video **must** be downloaded (platform requirement): Reddit keeps audio in a separate
    /// stream, so an in-card video has sound only after merging.
    pub video_requires_download: bool,
    /// Maximum wait for the download.
    pub video_budget: Duration,
    pub max_images: u8,
    pub max_video_mb: u8,
    /// Discord's per-file limit in the target channel (bytes); the default if unknown.
    pub file_limit: u64,
    pub show_metrics: bool,
    pub show_timestamp: bool,
    pub show_community_note: bool,
    pub show_quote: bool,
    /// Language of the card texts.
    pub lang: Lang,
}

impl RenderOptions {
    /// Render options adapted to the platform.
    ///
    /// The card has a single mode: **no media are downloaded** (images/GIFs are shown from their
    /// CDN links). The **exceptions** are Reddit videos with separate audio and the Spotify preview
    /// ([`Self::video_requires_download`]).
    pub fn from_engine(engine: &EngineSettings, platform_key: &str) -> Self {
        Self {
            video_requires_download: video_requires_download(platform_key),
            video_budget: VIDEO_MERGE_BUDGET,
            // The Components V2 gallery supports up to 10 items.
            max_images: super::v2::MEDIA_GALLERY_LIMIT as u8,
            max_video_mb: engine.max_video_mb,
            file_limit: DISCORD_FILE_LIMIT,
            show_metrics: engine.show_metrics,
            show_timestamp: engine.show_timestamp,
            show_community_note: engine.show_community_note,
            show_quote: engine.show_quote,
            lang: engine.lang,
        }
    }

    /// Options that turn a non-permanent video address ([`keeps_video`]) into a file.
    pub fn keeping_video(&self) -> Self {
        Self {
            video_requires_download: true,
            video_budget: KEPT_VIDEO_BUDGET,
            file_limit: self.file_limit.min(KEPT_VIDEO_MAX_BYTES),
            ..self.clone()
        }
    }

    /// Limit for downloading a video and uploading it to Discord: never above the target's file
    /// limit, whatever the setting.
    pub fn max_video_bytes(&self) -> u64 {
        (self.max_video_mb as u64 * 1024 * 1024).min(self.file_limit)
    }
}

/// Download plan (**single mode: direct**): which media are shown on the card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaPlan {
    /// Image URLs shown on the card (CDN links; not downloaded).
    pub remote_images: Vec<String>,
    /// URL of the video that plays on the card.
    pub video: Option<String>,
    /// Animated GIF sources (X: silent mp4) → shown on the card as a real `.gif`.
    pub gifs: Vec<String>,
}

/// Result of the media download.
#[derive(Debug, Clone, Default)]
pub struct ResolvedMedia {
    /// Images shown in the embed (`attachment://...` or remote URL).
    pub images: Vec<String>,
    /// Files to attach to the message.
    pub attachments: Vec<CreateAttachment>,
    /// `attachment://` reference of the video the bot downloaded or produced.
    pub attached_video: Option<String>,
    /// Direct link if the video could not be attached (written into the message text).
    pub video_link: Option<String>,
    /// Attachments stay in memory until sent; the slot is released together with this value.
    pub(super) memory_slot: Option<Arc<OwnedSemaphorePermit>>,
}

/// Budget for media attachments held in memory at once (MiB). While sending, an attachment exists
/// twice (file + multipart body): 100 MiB makes ~200 MB, which fits the 256 MB limit. A card
/// reserves its upper limit; with no room it does not wait but falls back to the remote link.
const MEDIA_BUDGET_MIB: usize = 100;
static MEDIA_SLOTS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MEDIA_BUDGET_MIB)));

/// Turns the post's media into a download plan.
///
/// If the post has **no media at all**, the first media in the quote **chain** are used: the quoted
/// post, or, if it has none either, its own quote (up to 3 levels). X's card does the same: the
/// quote's (or nested quote's) video plays in the card.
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

    // Link card (X's link preview): if the post has no media to show, the preview image goes into
    // the gallery. Not downloaded: the `og:image` address is shown directly.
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

/// Does the plan contain media to show?
fn plan_is_empty(plan: &MediaPlan) -> bool {
    plan.video.is_none() && plan.gifs.is_empty() && plan.remote_images.is_empty()
}

/// Adds one media item to the plan: GIFs are kept apart, the first video wins, images are limited
/// by `max_images`.
fn push_media(plan: &mut MediaPlan, media: &Media, max_images: usize) {
    // Animated GIF: a silent mp4 turned into a real `.gif` (kept out of the video field so that no
    // video player appears). The service supports only certain platforms (e.g. Twitter); mp4 GIFs
    // it cannot convert (Reddit etc.) are treated as videos, giving a playable video instead of a
    // broken image.
    if media.kind == MediaKind::Gif && media::gif_convert_url(&media.url).is_some() {
        if plan.gifs.len() < max_images {
            plan.gifs.push(media.url.clone());
        }
        return;
    }
    // A GIF the service does not support (e.g. Reddit i.redd.it/*.mp4): continue as a video.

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

/// Applies the plan: **no media are downloaded** (images/GIFs are shown from their CDN links). The
/// exceptions are Reddit videos, whose separate audio is merged in and the result **attached**
/// (past the budget the video plays from the remote link, silent), and the Spotify preview, which
/// becomes an MP4 with the cover; if that fails the Spotify card does not use the remote link (see
/// `v2::build_payload`).
pub async fn resolve_media(
    client: &reqwest::Client,
    post: &BuiltinPost,
    plan: &MediaPlan,
    options: &RenderOptions,
) -> ResolvedMedia {
    let mut resolved = direct_media(plan);
    let Some(video_url) = plan
        .video
        .as_ref()
        .filter(|_| options.video_requires_download)
    else {
        return resolved;
    };
    let reserve = options.max_video_bytes().div_ceil(1024 * 1024) as u32;
    resolved.memory_slot = MEDIA_SLOTS
        .clone()
        .try_acquire_many_owned(reserve)
        .ok()
        .map(Arc::new);
    attach_video(client, post, video_url, options, &mut resolved).await;
    if resolved.attachments.is_empty() {
        resolved.memory_slot = None;
    }
    resolved
}

/// Tries to download the video as an attachment; without a memory slot or on failure falls back to
/// the remote link.
async fn attach_video(
    client: &reqwest::Client,
    post: &BuiltinPost,
    video_url: &str,
    options: &RenderOptions,
    resolved: &mut ResolvedMedia,
) {
    // `download_video`: tries video+audio merging for Reddit and the cover+audio MP4 for a Spotify
    // preview (without ffmpeg). For Spotify the cover is the media's poster.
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
        within(options.video_budget, handle).await
    } else {
        debug!("Media memory slots are full, not downloading the video: {video_url}");
        None
    };

    let Some(file) = file else {
        // Download failed or budget exhausted: the video plays in the card from the remote link
        // (silent).
        debug!(
            "Video could not be downloaded as an attachment (budget {} ms), using the remote link: {video_url}",
            options.video_budget.as_millis()
        );
        return;
    };
    let name = attachment_name(&file.filename, post.sensitive);
    resolved
        .attachments
        .push(media::to_attachment(file, post.sensitive));
    resolved.attached_video = Some(format!("attachment://{name}"));
    // The video now plays in the card as an attachment: no remote link needed.
    resolved.video_link = None;
}

/// Links the media to the card **without downloading** (the card's only mode).
///
/// - Images: the CDN's light `large` variant (the card loads instantly).
/// - Video: the mp4 variant picked in the data phase plays in the card.
/// - GIF: vxTwitter's gifconvert service → plays in the card as a real animated image.
///
/// No network request is made, so the media phase takes ~0 ms and no file is uploaded to Discord.
pub fn direct_media(plan: &MediaPlan) -> ResolvedMedia {
    let mut resolved = ResolvedMedia {
        // The video plays in the card (first item of the media gallery).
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

/// Remote link of a GIF that is not downloaded: vxTwitter's gifconvert service
/// (`gifconvert.vxtwitter.com`) supplies an animated AVIF link that plays like an animated image;
/// otherwise the original link is kept.
pub fn remote_gif_url(url: &str) -> String {
    media::gif_convert_url(url).unwrap_or_else(|| url.to_string())
}

/// Waits for a download task within a **time budget**. Past the budget the task is cancelled (so it
/// uses no more traffic) and `None` is returned; the caller falls back to the remote link.
async fn within<T>(budget: Duration, mut handle: tokio::task::JoinHandle<Option<T>>) -> Option<T> {
    match tokio::time::timeout(budget, &mut handle).await {
        Ok(Ok(value)) => value,
        // The task panicked: the conversion goes on, the media fall back to the remote link.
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

    // The limits account for rounding: 999_950 is written "1M", not "1000K".
    match value {
        0..=999 => value.to_string(),
        1_000..=999_949 => scaled(value, 1_000.0, "K"),
        999_950..=999_949_999 => scaled(value, 1_000_000.0, "M"),
        _ => scaled(value, 1_000_000_000.0, "B"),
    }
}

/// Neutralizes Discord markdown in user-supplied text.
///
/// **`_` is not escaped:** Discord (CommonMark) does not treat underscores **inside a word** as
/// emphasis, so usernames like `world_record_egg` show as is. Escaping them put a stray `\` on the
/// card (`world\_record\_egg`).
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

/// Actual file name of the `attachment://` reference for spoiler files.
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
            "https://x.com/user/status/1",
            Author::new("Ad", "user"),
        );
        post.text = "hello world".to_string();
        post
    }

    #[test]
    fn a_kept_video_never_takes_the_whole_memory_budget() {
        let mut options = options();
        options.max_video_mb = 100;
        options.file_limit = 100 * 1024 * 1024;
        let kept = options.keeping_video();
        assert!(kept.video_requires_download);
        assert_eq!(kept.max_video_bytes(), KEPT_VIDEO_MAX_BYTES);
        options.file_limit = DISCORD_FILE_LIMIT;
        assert_eq!(
            options.keeping_video().max_video_bytes(),
            DISCORD_FILE_LIMIT
        );
    }

    #[test]
    fn only_some_platforms_require_a_video_download() {
        let engine = EngineSettings::default();
        assert!(
            RenderOptions::from_engine(&engine, "reddit").video_requires_download,
            "Reddit: audio in a separate stream → the video must be downloaded"
        );
        assert!(
            RenderOptions::from_engine(&engine, "spotify").video_requires_download,
            "Spotify: the MP3 preview becomes an MP4 with the cover"
        );
        assert!(RenderOptions::from_engine(&engine, "facebook").video_requires_download);
        for platform in [
            "twitter",
            "instagram",
            "bluesky",
            "tiktok",
            "twitch",
            "kick",
        ] {
            assert!(
                !RenderOptions::from_engine(&engine, platform).video_requires_download,
                "{platform}: no download"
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
            "the first video wins"
        );
        assert_eq!(
            plan.remote_images,
            vec![
                "https://cdn/1.jpg".to_string(),
                "https://cdn/2.jpg".to_string()
            ],
            "images are limited by `max_images` and stay links"
        );
    }

    #[test]
    fn gifs_are_planned_separately_from_videos() {
        let mut post = sample_post();
        post.media = vec![gif("https://video.twimg.com/tweet_video/x.mp4")];

        let plan = plan_media(&post, &options());
        assert_eq!(plan.gifs.len(), 1, "GIFs are kept apart");
        assert!(
            plan.video.is_none(),
            "a GIF does not go into the video field"
        );
    }

    #[test]
    fn quote_media_is_used_when_the_post_has_none() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Other", "diger"),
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

        assert!(
            resolved.attachments.is_empty(),
            "no file is uploaded to Discord"
        );
        assert!(resolved.attached_video.is_none());
        assert_eq!(resolved.video_link.as_deref(), Some("https://cdn/v1.mp4"));
        assert_eq!(
            resolved.images,
            vec![
                "https://cdn/1.jpg".to_string(),
                "https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2Fx.mp4".to_string(),
            ],
            "image CDN link + GIF service link"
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
        assert!(resolved.attachments.is_empty(), "no download");
        assert_eq!(resolved.video_link.as_deref(), Some("https://cdn/v1.mp4"));
    }

    /// With the slots full the video is not loaded into memory and falls back to the remote link;
    /// it returns once a slot frees up.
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

    #[test]
    fn counts_and_markdown_are_formatted_for_discord() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(1_234), "1.2K");
        assert_eq!(format_count(2_500_000), "2.5M");
        assert_eq!(
            escape_markdown("**bold** [link]"),
            "\\*\\*bold\\*\\* \\[link\\]"
        );
        assert_eq!(escape_markdown("plain text"), "plain text");
        // Discord does not treat an intra-word `_` as emphasis: an escape would show `\` on the
        // card.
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
            "without media the preview image goes into the gallery"
        );

        // If the post has its own media, the link card image is not planned.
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
            "without an image the gallery stays empty"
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
        quote.text = "hidden quote".to_string();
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

        // Replied-to parents follow the same sensitive visibility rule as quotes.
        let mut reply = sample_post();
        let mut parent = sample_post();
        parent.sensitive = true;
        reply.reply_to = Some(Box::new(parent));
        assert!(
            apply_visibility(&reply, false, SensitiveMode::AllowInNsfw, Some(false))
                .reply_to
                .as_deref()
                .unwrap()
                .sensitive
        );
        assert!(
            !apply_visibility(&reply, false, SensitiveMode::AllowInNsfw, Some(true))
                .reply_to
                .as_deref()
                .unwrap()
                .sensitive
        );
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

    /// Sample link card (X's external link preview).
    fn link_preview(image: Option<&str>) -> LinkPreview {
        LinkPreview {
            url: "https://example.com/haber".to_string(),
            title: Some("News title".to_string()),
            description: Some("Short description".to_string()),
            image: image.map(str::to_string),
            site_name: Some("example.com".to_string()),
        }
    }
}
