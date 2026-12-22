//! TikTok post: read from the `__UNIVERSAL_DATA_FOR_REHYDRATION__` data that the server embeds in
//! the post page (author, description, counts, date and playable MP4 options). If the page is
//! unreadable an error is returned and the original message stays; TikTok's oEmbed endpoint only
//! returns a player embed now and is no fallback (2026-12).
//!
//! The video CDN serves the addresses on the page only with that request's `tt_chain_token` cookie,
//! which Discord cannot send. The card therefore plays the video remotely from fxTikTok
//! ([`FXTIKTOK_VIDEO`]), which redirects to a signed CDN address without a cookie: the bot does not
//! download or upload the video.

use crate::locale::Lang;
use serde::Deserialize;

use super::{Author, BuiltinPost, Media, MediaKind, REQUEST_TIMEOUT, Stats, USER_AGENT};
use crate::converters::parser::{ParsedPost, Platform};

const TIKTOK: &str = "https://www.tiktok.com";
/// fxTikTok (github.com/okdargy/fxtiktok): returns a 302 to a playable MP4 for `<id>`.
const FXTIKTOK_VIDEO: &str = "https://tnktok.com/generate/video/";

/// Fetches a TikTok post and turns it into card data.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    // If the link has a numeric id, warm the fxTikTok redirect in the background, so Discord does
    // not wait seconds for a cold tnktok.com response during WebhookExecute.
    if let Some(id) = video_id_from_url(&parsed.original_url) {
        warm_fxtiktok(client, &id);
    }
    // A direct `/photo/` link returns an empty page: the first request goes to the `/video/` page.
    let url = photo_as_video(&parsed.original_url);
    fetch_page(client, url.as_deref().unwrap_or(&parsed.original_url), lang).await
}

/// Extracts the numeric post id from a `…/video/<id>` or `…/photo/<id>` path.
fn video_id_from_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    let mut segments = url.path_segments()?;
    while let Some(seg) = segments.next() {
        if matches!(seg, "video" | "photo") {
            let id = segments.next()?;
            if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// Warms the fxTikTok video redirect without holding up the critical path.
fn warm_fxtiktok(client: &reqwest::Client, id: &str) {
    let client = client.clone();
    let url = format!("{FXTIKTOK_VIDEO}{id}");
    tokio::spawn(async move {
        let _ = client
            .head(&url)
            .header("user-agent", USER_AGENT)
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await;
    });
}

/// The post page is requested with the bot's own User-Agent: with a browser identity TikTok's WAF
/// returns a challenge page. Short links (`vm.tiktok.com`, `/t/`) reach the post through redirects.
async fn fetch_page(
    client: &reqwest::Client,
    url: &str,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let (final_url, html) = fetch_html(client, url).await?;
    let item = match item_from_html(&html) {
        Ok(item) => item,
        // The `/photo/` page has no post data; the `/video/` page of the same post does.
        Err(reason) => {
            let video_url = photo_as_video(&final_url).ok_or(reason)?;
            item_from_html(&fetch_html(client, &video_url).await?.1)?
        }
    };
    item_post(&item, lang)
}

/// `…/@user/photo/<id>` → `…/@user/video/<id>` (the query is dropped).
fn photo_as_video(url: &str) -> Option<String> {
    let mut url = url::Url::parse(url).ok()?;
    let path = url.path().replacen("/photo/", "/video/", 1);
    if path == url.path() {
        return None;
    }
    url.set_path(&path);
    url.set_query(None);
    Some(url.into())
}

/// Fetches the page; returns the final address after redirects and the HTML.
async fn fetch_html(client: &reqwest::Client, url: &str) -> Result<(String, String), String> {
    let response = client
        .get(url)
        .header("user-agent", USER_AGENT)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("TikTok request failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("TikTok returned {}", response.status()));
    }
    if super::https_url_on(response.url().as_str(), &["tiktok.com"]).is_none() {
        return Err("TikTok redirect left the platform".into());
    }
    let final_url = response.url().to_string();
    let html = super::read_limited_text(response, url).await?;
    Ok((final_url, html))
}

fn image(url: String) -> Media {
    Media {
        alt: None,
        kind: MediaKind::Image,
        url,
        poster: None,
        width: None,
        height: None,
        duration: None,
    }
}

// Page data (`webapp.video-detail`)

#[derive(Debug, Deserialize)]
struct Rehydration {
    #[serde(rename = "__DEFAULT_SCOPE__")]
    scope: Scope,
}

#[derive(Debug, Deserialize)]
struct Scope {
    #[serde(rename = "webapp.video-detail")]
    detail: Option<Detail>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Detail {
    #[serde(default)]
    status_code: i64,
    item_info: Option<ItemInfo>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemInfo {
    item_struct: Item,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    #[serde(default)]
    desc: String,
    create_time: Option<Count>,
    author: ItemAuthor,
    stats: Option<TikTokStats>,
    stats_v2: Option<TikTokStats>,
    video: Option<ItemVideo>,
    image_post: Option<ImagePost>,
    music: Option<ItemMusic>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ItemMusic {
    title: Option<String>,
    author_name: Option<String>,
}

impl ItemMusic {
    /// Footer label: `🎵 Sound name · Artist` (markdown-escaped, short).
    fn label(&self) -> Option<String> {
        let clean = |value: &Option<String>| {
            value
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let title = clean(&self.title)?;
        let text = match clean(&self.author_name) {
            Some(author) if !title.contains(&author) => format!("{title} · {author}"),
            _ => title,
        };
        Some(format!(
            "🎵 {}",
            super::render::escape_markdown(&crate::utils::truncate_chars(&text, 60))
        ))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemAuthor {
    unique_id: String,
    #[serde(default)]
    nickname: String,
    #[serde(default)]
    verified: bool,
    avatar_medium: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ItemVideo {
    cover: Option<String>,
    duration: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
struct ImagePost {
    #[serde(default)]
    images: Vec<PostImage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_field_names,
    reason = "the field names mirror the external API's JSON keys"
)]
struct PostImage {
    #[serde(rename = "imageURL")]
    image_url: Option<TikTokAddress>,
    image_width: Option<u32>,
    image_height: Option<u32>,
}

fn item_from_html(html: &str) -> Result<Item, String> {
    const START: &str =
        r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">"#;
    let start = html.find(START).ok_or("no TikTok page data")? + START.len();
    let end = html[start..]
        .find("</script>")
        .ok_or("TikTok page data is not closed")?;
    let data: Rehydration = serde_json::from_str(&html[start..start + end])
        .map_err(|e| format!("TikTok page data could not be parsed: {e}"))?;
    let detail = data.scope.detail.ok_or("no TikTok post detail")?;
    if detail.status_code != 0 {
        return Err(format!(
            "TikTok post could not be opened (status {})",
            detail.status_code
        ));
    }
    detail
        .item_info
        .map(|info| info.item_struct)
        .ok_or_else(|| "TikTok post not found".into())
}

fn item_post(item: &Item, lang: Lang) -> Result<BuiltinPost, String> {
    let handle = item.author.unique_id.trim();
    if handle.is_empty() || item.id.is_empty() || !item.id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("the TikTok post has no author/id".into());
    }
    let name = item.author.nickname.trim();
    let mut author = Author::new(if name.is_empty() { handle } else { name }, handle);
    author.verified = item.author.verified;
    author.avatar = item
        .author
        .avatar_medium
        .clone()
        .filter(|url| allowed_tiktok_url(url));
    author.profile_url = Some(format!("{TIKTOK}/@{}", urlencoding::encode(handle)));

    let is_photo = item.image_post.is_some();
    let kind = if is_photo { "photo" } else { "video" };
    let url = format!(
        "{TIKTOK}/@{}/{kind}/{}",
        urlencoding::encode(handle),
        item.id
    );
    let mut post = BuiltinPost::new(Platform::TikTok, url, author);
    post.text = super::preview::escape_preview_markdown(&item.desc);
    post.created_at = item.create_time.as_ref().and_then(Count::as_i64);

    // `statsV2` has the counts as strings and is not bound to 32 bits; otherwise `stats`.
    let count = |pick: fn(&TikTokStats) -> Option<&Count>| {
        [item.stats_v2.as_ref(), item.stats.as_ref()]
            .into_iter()
            .flatten()
            .find_map(|stats| pick(stats).and_then(Count::as_u64))
    };
    post.stats = Stats {
        replies: count(|s| s.comment_count.as_ref()).unwrap_or(0),
        reposts: count(|s| s.share_count.as_ref()).unwrap_or(0),
        likes: count(|s| s.digg_count.as_ref()).unwrap_or(0),
        quotes: 0,
        views: count(|s| s.play_count.as_ref()),
    };
    // The card already shows that a video is a video; the label names the sound instead.
    let music = item.music.as_ref().and_then(ItemMusic::label);
    let photo = lang.pick("Fotoğraf", "Photo");
    post.extra_label = match (is_photo, music) {
        (true, Some(music)) => Some(format!("{photo} • {music}")),
        (true, None) => Some(photo.into()),
        (false, music) => music,
    };

    if let Some(photos) = &item.image_post {
        post.media.extend(
            photos
                .images
                .iter()
                .filter_map(|photo| {
                    Some(Media {
                        alt: None,
                        width: photo.image_width,
                        height: photo.image_height,
                        ..image(photo.image_url.as_ref()?.first_url()?)
                    })
                })
                .take(10),
        );
    } else if let Some(video) = &item.video {
        let poster = video.cover.clone().filter(|url| allowed_tiktok_url(url));
        match video.duration.filter(|d| *d > 0) {
            Some(duration) => post.media.push(Media {
                alt: None,
                kind: MediaKind::Video,
                url: format!("{FXTIKTOK_VIDEO}{}", item.id),
                poster,
                width: video.width,
                height: video.height,
                duration: Some(duration),
            }),
            None => post.media.extend(poster.map(image)),
        }
    }
    if post.text.is_empty() && post.media.is_empty() {
        return Err("the TikTok post is empty".into());
    }
    Ok(post)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Count {
    Number(u64),
    Text(String),
}

impl Count {
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Number(value) => Some(*value),
            Self::Text(value) => value.trim().parse().ok(),
        }
    }

    fn as_i64(&self) -> Option<i64> {
        self.as_u64().and_then(|value| i64::try_from(value).ok())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_field_names,
    reason = "the field names mirror the external API's JSON keys"
)]
struct TikTokStats {
    #[serde(alias = "diggCount")]
    digg_count: Option<Count>,
    #[serde(alias = "commentCount")]
    comment_count: Option<Count>,
    #[serde(alias = "shareCount")]
    share_count: Option<Count>,
    #[serde(alias = "playCount")]
    play_count: Option<Count>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct TikTokAddress {
    #[serde(alias = "urlList")]
    url_list: Vec<String>,
}

impl TikTokAddress {
    fn first_url(&self) -> Option<String> {
        self.url_list
            .iter()
            .find(|url| allowed_tiktok_url(url))
            .cloned()
    }
}

fn allowed_tiktok_url(raw: &str) -> bool {
    super::https_url_on(
        raw,
        &["tiktok.com", "tiktokcdn.com", "ibytedtos.com", "musical.ly"],
    )
    .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn music_label_is_escaped_short_and_not_repetitive() {
        let music = |title: &str, author: &str| ItemMusic {
            title: Some(title.into()),
            author_name: Some(author.into()),
        };
        assert_eq!(
            music("Espresso", "Sabrina Carpenter").label().as_deref(),
            Some("🎵 Espresso · Sabrina Carpenter")
        );
        assert_eq!(
            music("original sound - scout2015", "scout2015")
                .label()
                .as_deref(),
            Some("🎵 original sound - scout2015")
        );
        assert_eq!(
            music("*star*", "").label().as_deref(),
            Some("🎵 \\*star\\*")
        );
        assert_eq!(ItemMusic::default().label(), None);
    }

    #[test]
    fn only_tiktok_https_addresses_are_accepted() {
        assert!(allowed_tiktok_url("https://v16.tiktokcdn.com/video.mp4"));
        assert!(!allowed_tiktok_url("http://v16.tiktokcdn.com/video.mp4"));
        // The parser treats `\` as a path separator: the real host is 169.254.169.254.
        assert!(!allowed_tiktok_url(
            "https://169.254.169.254\\.tiktokcdn.com/video.mp4"
        ));
        assert!(!allowed_tiktok_url(
            "https://user@v16.tiktokcdn.com/video.mp4"
        ));
        assert!(!allowed_tiktok_url("https://nottiktok.com/video.mp4"));
    }

    /// `__UNIVERSAL_DATA_FOR_REHYDRATION__` shortened from a live page.
    const PAGE: &str = r#"<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">{"__DEFAULT_SCOPE__":{"webapp.video-detail":{"statusCode":0,"itemInfo":{"itemStruct":{
        "id":"6718335390845095173","desc":"Scramble up ur name *now* #foryoupage","createTime":"1564234358",
        "author":{"uniqueId":"scout2015","nickname":"Scout, Suki & Stella","verified":true,"avatarMedium":"https://p16-common-sign.tiktokcdn.com/avt.jpeg"},
        "stats":{"diggCount":35200,"shareCount":1517,"commentCount":5486,"playCount":159600},
        "statsV2":{"diggCount":"35201","shareCount":"1517","commentCount":"5486","playCount":"159600"},
        "video":{"playAddr":"https://v16-webapp-prime.tiktok.com/video/default/","cover":"https://p16-common-sign.tiktokcdn.com/cover.jpg","duration":10,"width":576,"height":1024,
            "bitrateInfo":[
                {"Bitrate":2240963,"CodecType":"h264","PlayAddr":{"DataSize":"2953029","Width":576,"Height":1024,"UrlList":["https://v16-webapp-prime.tiktok.com/video/540/"]}},
                {"Bitrate":9000000,"CodecType":"h264","PlayAddr":{"DataSize":"99000000","Width":1080,"Height":1920,"UrlList":["https://v16-webapp-prime.tiktok.com/video/huge/"]}},
                {"Bitrate":3000000,"CodecType":"h265_hvc1","PlayAddr":{"DataSize":"2004627","Width":720,"Height":1280,"UrlList":["https://v16-webapp-prime.tiktok.com/video/hevc/"]}},
                {"Bitrate":992286,"CodecType":"h264","PlayAddr":{"DataSize":"1307586","Width":576,"Height":1024,"UrlList":["https://evil.example/lowest/"]}}]}
    }}}}}</script>"#;

    #[test]
    fn page_item_becomes_a_full_card_with_a_remote_fxtiktok_video() {
        let post = item_post(&item_from_html(PAGE).unwrap(), Lang::Tr).unwrap();
        assert_eq!(
            post.url,
            "https://www.tiktok.com/@scout2015/video/6718335390845095173"
        );
        assert_eq!(post.author.name, "Scout, Suki & Stella");
        assert_eq!(post.author.handle, "scout2015");
        assert!(post.author.verified);
        assert_eq!(post.text, "Scramble up ur name \\*now\\* #foryoupage");
        assert_eq!(post.created_at, Some(1_564_234_358));
        assert_eq!(post.stats.likes, 35_201, "statsV2 takes precedence");
        assert_eq!(post.stats.replies, 5_486);
        assert_eq!(post.stats.reposts, 1_517);
        assert_eq!(post.stats.views, Some(159_600));
        assert_eq!(post.media.len(), 1);
        let video = &post.media[0];
        assert!(video.is_video());
        assert_eq!(
            video.url,
            "https://tnktok.com/generate/video/6718335390845095173"
        );
        assert_eq!((video.width, video.height), (Some(576), Some(1024)));
        assert_eq!(
            video.poster.as_deref(),
            Some("https://p16-common-sign.tiktokcdn.com/cover.jpg")
        );
        assert_eq!(video.duration, Some(10));
    }

    #[test]
    fn photo_page_url_is_retried_as_video_page() {
        assert_eq!(
            photo_as_video("https://www.tiktok.com/@flora/photo/7708955805491531040?_r=1&_t=x")
                .as_deref(),
            Some("https://www.tiktok.com/@flora/video/7708955805491531040")
        );
        assert_eq!(
            photo_as_video("https://www.tiktok.com/@flora/video/7708955805491531040"),
            None
        );
    }

    #[test]
    fn missing_or_failed_detail_is_an_error() {
        assert!(item_from_html("<html></html>").is_err());
        let failed = PAGE.replace(r#""statusCode":0"#, r#""statusCode":10204"#);
        assert!(item_from_html(&failed).is_err());
    }

    #[tokio::test]
    #[ignore = "requires live TikTok access; run explicitly"]
    async fn live_tiktok_photo_short_link_becomes_a_card() {
        let parsed = ParsedPost {
            platform: Platform::TikTok,
            original_url: "https://vt.tiktok.com/ZSptsf7Wc".into(),
            is_spoiler: false,
            user_comment: None,
        };
        let post = fetch(&reqwest::Client::new(), &parsed, Lang::Tr)
            .await
            .expect("the post must be read");
        assert!(post.url.contains("/photo/"), "{}", post.url);
        assert!(!post.media.is_empty() && post.media.iter().all(|m| !m.is_video()));
    }

    #[tokio::test]
    #[ignore = "requires live TikTok access; run explicitly"]
    async fn live_tiktok_video_downloads_through_fxtiktok() {
        let url = "https://www.tiktok.com/@scout2015/video/6718335390845095173".to_string();
        let parsed = ParsedPost {
            platform: Platform::TikTok,
            original_url: url.clone(),
            is_spoiler: false,
            user_comment: None,
        };
        let post = fetch(&reqwest::Client::new(), &parsed, Lang::Tr)
            .await
            .expect("the post must be read");
        println!("{post:#?}");
        let video = post.media.first().expect("there must be media");
        assert!(video.is_video(), "expected a video");
        let file = super::super::media::download_video(
            &reqwest::Client::new(),
            &video.url,
            None,
            super::super::media::DISCORD_FILE_LIMIT,
        )
        .await
        .expect("the video must be downloaded through fxTikTok");
        assert!(file.mime.starts_with("video/"), "{}", file.mime);
    }
}
