//! Twitch clip: read from the GraphQL endpoint used by Twitch's web player.
//!
//! The official Helix API does not return the clip's video address, so a single query goes to
//! `gql.twitch.tv` with the site's own client id. It returns the clip's details and a signed MP4
//! address (`sig` + `token`, valid for ~20 h). The card goes out right away with the signed
//! address; the video is downloaded in the background and attached, so players in old messages
//! survive the expiry (see `keep_video`). The endpoint is undocumented: if the query fails the
//! page's generic preview is used.

use crate::locale::Lang;
use serde::Deserialize;
use serde_json::json;
use tracing::debug;

use super::components::{link_button, row, section, separator, small_thumbnail, text};
use super::render::{escape_markdown, format_count};
use super::{
    Author, BuiltinPost, CustomCard, Media, MediaKind, REQUEST_TIMEOUT, USER_AGENT, preview,
};
use crate::converters::parser::{ParsedPost, Platform};

const GQL_URL: &str = "https://gql.twitch.tv/gql";
/// Public client id of the Twitch website (no session needed).
const WEB_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
const TWITCH: &str = "https://www.twitch.tv";
/// Twitch purple (`0x9146FF`).
const TWITCH_PURPLE: u32 = 0x9146FF;
/// Highest resolution played on the card: a 60 s clip in 720p measured at most ~19 MB (2026-12, 20
/// clips) and fits Discord's 20 MB limit; 1080p is ~2-3 times larger.
const MAX_QUALITY: u32 = 720;

/// Clip details and playback access in one query. Inline rather than persisted: Twitch changes the
/// hashes of its persisted queries now and then.
const CLIP_QUERY: &str = r#"query($slug: ID!) {
  clip(slug: $slug) {
    slug title viewCount createdAt durationSeconds
    thumbnailURL(width: 480, height: 272)
    broadcaster { login displayName profileImageURL(width: 150) }
    curator { displayName }
    game { displayName }
    video { id }
    videoOffsetSeconds
    videoQualities { quality sourceURL }
    playbackAccessToken(params: {platform: "web", playerBackend: "mediaplayer", playerType: "site"}) {
      signature value
    }
  }
}"#;

#[derive(Debug, Deserialize)]
struct GqlResponse {
    data: Option<GqlData>,
}

#[derive(Debug, Deserialize)]
struct GqlData {
    clip: Option<Clip>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Clip {
    slug: String,
    title: String,
    view_count: Option<u64>,
    created_at: Option<String>,
    duration_seconds: Option<u64>,
    #[serde(rename = "thumbnailURL")]
    thumbnail_url: Option<String>,
    broadcaster: Option<Broadcaster>,
    curator: Option<Named>,
    game: Option<Named>,
    video: Option<Vod>,
    video_offset_seconds: Option<u64>,
    #[serde(default)]
    video_qualities: Vec<Quality>,
    playback_access_token: Option<AccessToken>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Broadcaster {
    login: String,
    display_name: String,
    #[serde(rename = "profileImageURL")]
    profile_image_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Named {
    display_name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Vod {
    id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Quality {
    quality: String,
    #[serde(rename = "sourceURL")]
    source_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct AccessToken {
    signature: String,
    value: String,
}

/// Fetches a Twitch clip and turns it into a card.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let Some(slug) = clip_slug(&parsed.original_url) else {
        return preview::fetch(parsed, Platform::Twitch).await;
    };
    match fetch_clip(client, &slug).await {
        Ok(clip) => clip_post(&clip, lang),
        Err(reason) => {
            debug!("Twitch GQL clip unreadable, falling back to the generic preview: {reason}");
            preview::fetch(parsed, Platform::Twitch).await
        }
    }
}

/// `https://clips.twitch.tv/{slug}` (the parser's canonical form) → slug.
fn clip_slug(url: &str) -> Option<String> {
    let slug = url
        .strip_prefix("https://clips.twitch.tv/")?
        .split(['/', '?', '#'])
        .next()?;
    let valid = (1..=100).contains(&slug.len())
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    valid.then(|| slug.to_string())
}

async fn fetch_clip(client: &reqwest::Client, slug: &str) -> Result<Clip, String> {
    let response = client
        .post(GQL_URL)
        .header("client-id", WEB_CLIENT_ID)
        .header("user-agent", USER_AGENT)
        .json(&json!({ "query": CLIP_QUERY, "variables": { "slug": slug } }))
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Twitch GQL request failed: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("Twitch GQL returned {}", response.status()));
    }
    let body = super::read_limited_text(response, GQL_URL).await?;
    let parsed: GqlResponse = serde_json::from_str(&body)
        .map_err(|e| format!("Twitch GQL response could not be parsed: {e}"))?;
    parsed
        .data
        .and_then(|data| data.clip)
        .ok_or_else(|| format!("Twitch clip not found: {slug}"))
}

/// Signed MP4 for the card: the highest quality up to 720p. Without the signature the CDN returns
/// 401, so without an access token there is no video.
fn video_url(clip: &Clip) -> Option<String> {
    let token = clip.playback_access_token.as_ref()?;
    let source = clip
        .video_qualities
        .iter()
        .filter_map(|q| Some((q.quality.parse::<u32>().ok()?, q.source_url.as_str())))
        .filter(|(height, url)| *height <= MAX_QUALITY && url.starts_with("https://"))
        .max_by_key(|(height, _)| *height)
        .map(|(_, url)| url)?;
    Some(format!(
        "{source}?sig={}&token={}",
        urlencoding::encode(&token.signature),
        urlencoding::encode(&token.value)
    ))
}

fn clip_url(clip: &Clip) -> String {
    format!("https://clips.twitch.tv/{}", clip.slug)
}

/// Link to the clip's moment in the broadcast (VOD) it was taken from.
fn vod_url(clip: &Clip) -> Option<String> {
    let id = clip.video.as_ref().map(|vod| vod.id.as_str())?;
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let offset = clip.video_offset_seconds.unwrap_or(0);
    Some(format!(
        "{TWITCH}/videos/{id}?t={}h{}m{}s",
        offset / 3600,
        offset / 60 % 60,
        offset % 60
    ))
}

fn channel_url(login: &str) -> Option<String> {
    let valid = !login.is_empty()
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then(|| format!("{TWITCH}/{login}"))
}

fn duration_label(seconds: u64, lang: Lang) -> String {
    let (minute, second) = lang.pick(("dk", "sn"), ("min", "s"));
    match (seconds / 60, seconds % 60) {
        (0, s) => format!("{s} {second}"),
        (m, 0) => format!("{m} {minute}"),
        (m, s) => format!("{m} {minute} {s} {second}"),
    }
}

pub(super) fn https(url: Option<&String>) -> Option<&str> {
    url.map(String::as_str)
        .filter(|url| url.starts_with("https://"))
}

fn clip_post(clip: &Clip, lang: Lang) -> Result<BuiltinPost, String> {
    let title = clip.title.trim();
    if title.is_empty() {
        return Err(format!("Twitch clip title unreadable: {}", clip.slug));
    }
    let broadcaster = clip.broadcaster.as_ref();
    let mut author = Author::new(
        broadcaster.map_or("Twitch", |b| b.display_name.as_str()),
        broadcaster.map_or("", |b| b.login.as_str()),
    );
    author.avatar = broadcaster
        .and_then(|b| https(b.profile_image_url.as_ref()))
        .map(str::to_string);
    author.profile_url = broadcaster.and_then(|b| channel_url(&b.login));

    let mut post = BuiltinPost::new(Platform::Twitch, clip_url(clip), author);
    post.title = Some(title.to_string());
    post.text = title.to_string();
    post.created_at = clip.created_at.as_deref().and_then(super::parse_timestamp);
    post.stats.views = clip.view_count;
    post.extra_label = clip.game.as_ref().map(|game| game.display_name.clone());
    if let Some(url) = video_url(clip) {
        post.media.push(Media {
            alt: None,
            kind: MediaKind::Video,
            url,
            poster: https(clip.thumbnail_url.as_ref()).map(str::to_string),
            width: None,
            height: None,
            duration: clip.duration_seconds,
        });
    }
    let clipper = clip.curator.as_ref().map(|user| user.display_name.as_str());
    let vod = vod_url(clip);
    post.custom_card = Some(clip_card(
        &post,
        clip.duration_seconds,
        clipper,
        vod.as_deref(),
        TWITCH_PURPLE,
        lang,
    ));
    Ok(post)
}

/// Clip card (Twitch and Kick): title + broadcaster/game, a detail line and link buttons. The video
/// goes right below the title when sending (see `v2`).
pub(super) fn clip_card(
    post: &BuiltinPost,
    duration: Option<u64>,
    clipper: Option<&str>,
    vod: Option<&str>,
    accent: u32,
    lang: Lang,
) -> CustomCard {
    let url = post.url.as_str();
    let title = post.title.as_deref().unwrap_or_default();
    let mut header = format!("### [{}]({url})", escape_markdown(title));
    let mut byline = Vec::new();
    if !post.author.handle.is_empty() {
        let name = escape_markdown(&post.author.name);
        byline.push(match &post.author.profile_url {
            Some(channel) => format!("[{name}]({channel})"),
            None => name,
        });
    }
    if let Some(game) = &post.extra_label {
        byline.push(escape_markdown(game));
    }
    if !byline.is_empty() {
        header.push_str(&format!("\n-# {}", byline.join(" · ")));
    }

    let mut details = Vec::new();
    if let Some(views) = post.stats.views {
        let label = lang.pick("izlenme", if views == 1 { "view" } else { "views" });
        details.push(format!("{} {label}", format_count(views)));
    }
    if let Some(seconds) = duration.filter(|s| *s > 0) {
        details.push(duration_label(seconds, lang));
    }
    if let Some(ts) = post.created_at {
        details.push(format!("<t:{ts}:D>"));
    }
    if let Some(clipper) = clipper {
        let label = lang.pick("Klipleyen:", "Clipped by");
        details.push(format!("{label} {}", escape_markdown(clipper)));
    }

    let mut children = vec![text(header)];
    if !details.is_empty() {
        children.push(text(format!("-# {}", details.join(" · "))));
    }
    // A Section needs an accessory: without an avatar it is the clip link.
    let accessory = match post.author.avatar.as_deref() {
        Some(avatar) => small_thumbnail(avatar, lang.pick("Yayıncı avatarı", "Streamer avatar")),
        None => link_button(post.platform.display_name(), url, None),
    };

    let mut buttons = vec![link_button(lang.pick("Klibi aç", "Open clip"), url, None)];
    let channel_label = lang.pick("Kanal", "Channel");
    let vod_label = lang.pick("Yayında izle", "Watch in stream");
    match (post.author.profile_url.as_deref(), vod) {
        (Some(channel), Some(video)) => buttons.push(super::components::overflow_links(vec![
            (channel_label, channel),
            (vod_label, video),
        ])),
        (Some(channel), None) => buttons.push(link_button(channel_label, channel, None)),
        (None, Some(video)) => buttons.push(link_button(vod_label, video, None)),
        (None, None) => {}
    }

    CustomCard {
        embed: None,
        buttons: Vec::new(),
        components: vec![
            section(children, accessory),
            separator(true, 1),
            row(buttons),
        ],
        accent_color: Some(accent),
        video_components: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::{components::THUMBNAIL, render};

    /// Sample shortened from a live GQL response.
    const CLIP_JSON: &str = r#"{"data":{"clip":{
        "slug":"TangentialBillowingJalapenoYee-ccA2oB1pEYh4CHWJ","title":"F Shroud",
        "viewCount":563389,"createdAt":"2023-06-02T11:41:50Z","durationSeconds":28,
        "thumbnailURL":"https://static-cdn.jtvnw.net/thumb-1920x1080.jpg",
        "broadcaster":{"login":"shroud","displayName":"shroud","profileImageURL":"https://static-cdn.jtvnw.net/shroud-150x150.png"},
        "curator":{"displayName":"Pato_Bolado"},"game":{"displayName":"Diablo IV"},
        "video":{"id":"1835200464"},"videoOffsetSeconds":48930,
        "videoQualities":[
            {"quality":"1080","sourceURL":"https://cdn.example/1080/index.mp4"},
            {"quality":"720","sourceURL":"https://cdn.example/720/index.mp4"},
            {"quality":"480","sourceURL":"https://cdn.example/480/index.mp4"}],
        "playbackAccessToken":{"signature":"abc123","value":"{\"expires\":1792998710}"}}}}"#;

    fn sample() -> Clip {
        let parsed: GqlResponse = serde_json::from_str(CLIP_JSON).unwrap();
        parsed.data.unwrap().clip.unwrap()
    }

    fn contents(card: &CustomCard) -> String {
        serde_json::to_string(&card.components).unwrap()
    }

    #[test]
    fn slug_comes_from_the_canonical_clip_url() {
        assert_eq!(
            clip_slug("https://clips.twitch.tv/Ab_C-123").as_deref(),
            Some("Ab_C-123")
        );
        assert_eq!(
            clip_slug("https://clips.twitch.tv/Ab_C-123?tt_content=x").as_deref(),
            Some("Ab_C-123")
        );
        assert_eq!(clip_slug("https://www.twitch.tv/shroud"), None);
        assert_eq!(clip_slug("https://clips.twitch.tv/"), None);
        assert_eq!(clip_slug("https://clips.twitch.tv/a%2F..%2Fb"), None);
    }

    #[test]
    fn video_is_the_signed_720p_mp4() {
        let url = video_url(&sample()).unwrap();
        assert_eq!(
            url,
            "https://cdn.example/720/index.mp4?sig=abc123&token=%7B%22expires%22%3A1792998710%7D"
        );

        let mut unsigned = sample();
        unsigned.playback_access_token = None;
        assert_eq!(
            video_url(&unsigned),
            None,
            "an unsigned address returns 401"
        );

        let mut only_1080 = sample();
        only_1080.video_qualities.retain(|q| q.quality == "1080");
        assert_eq!(video_url(&only_1080), None);
    }

    #[test]
    fn clip_becomes_a_playable_card() {
        let post = clip_post(&sample(), Lang::Tr).unwrap();
        assert_eq!(post.platform, Platform::Twitch);
        assert_eq!(
            post.url,
            "https://clips.twitch.tv/TangentialBillowingJalapenoYee-ccA2oB1pEYh4CHWJ"
        );
        assert_eq!(post.author.name, "shroud");
        assert_eq!(
            post.author.profile_url.as_deref(),
            Some("https://www.twitch.tv/shroud")
        );
        assert_eq!(post.stats.views, Some(563_389));
        assert_eq!(post.extra_label.as_deref(), Some("Diablo IV"));
        assert_eq!(post.created_at, Some(1_685_706_110));
        assert_eq!(post.media.len(), 1);
        assert!(post.media[0].is_video());
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://static-cdn.jtvnw.net/thumb-1920x1080.jpg")
        );

        let card = post.custom_card.unwrap();
        assert_eq!(card.accent_color, Some(TWITCH_PURPLE));
        assert_eq!(
            card.components[2]["components"][1]["groups"][0]["components"][1]["label"],
            "Yayında izle"
        );
        let text = contents(&card);
        assert!(
            text.contains("### [F Shroud](https://clips.twitch.tv/"),
            "{text}"
        );
        assert!(
            text.contains("-# [shroud](https://www.twitch.tv/shroud) · Diablo IV"),
            "{text}"
        );
        assert!(
            text.contains("563.4K izlenme · 28 sn · <t:1685706110:D> · Klipleyen: Pato_Bolado"),
            "{text}"
        );
        assert!(
            text.contains("https://www.twitch.tv/videos/1835200464?t=13h35m30s"),
            "{text}"
        );
        assert_eq!(card.components[0]["accessory"]["type"], THUMBNAIL);
        assert_eq!(card.components[0]["accessory"]["size"], 4);
    }

    #[test]
    fn english_card_has_no_turkish_labels() {
        let text = contents(&clip_post(&sample(), Lang::En).unwrap().custom_card.unwrap());
        for label in [
            "563.4K views · 28 s · <t:1685706110:D> · Clipped by Pato_Bolado",
            "Streamer avatar",
            "Open clip",
            "Channel",
            "Watch in stream",
        ] {
            assert!(text.contains(label), "{label}: {text}");
        }
        for turkish in ["izlenme", " sn", "Klip", "Kanal", "Yayın"] {
            assert!(!text.contains(turkish), "{turkish}: {text}");
        }
        assert_eq!(duration_label(75, Lang::En), "1 min 15 s");
    }

    #[test]
    fn empty_title_is_an_error() {
        let mut clip = sample();
        clip.title = "  ".into();
        assert!(clip_post(&clip, Lang::Tr).is_err());
    }

    #[tokio::test]
    #[ignore = "requires live Twitch access; run explicitly"]
    async fn live_clip_has_signed_video() {
        let client = reqwest::Client::new();
        let clip = fetch_clip(&client, "TangentialBillowingJalapenoYee-ccA2oB1pEYh4CHWJ")
            .await
            .expect("the clip must be read");
        assert_eq!(clip.broadcaster.as_ref().unwrap().login, "shroud");
        let url = video_url(&clip).expect("signed video address");
        assert!(url.contains("?sig="), "{url}");

        // After the card is sent: the video is downloaded and attached to the card as a file.
        let post = clip_post(&clip, Lang::Tr).unwrap();
        let engine = crate::settings::EngineSettings::default();
        let options = render::RenderOptions::from_engine(&engine, "twitch");
        let plan = render::plan_media(&post, &options);
        let first = render::resolve_media(&client, &post, &plan, &options).await;
        assert_eq!(first.video_link, Some(url), "the first send does not wait");
        let kept = render::resolve_media(&client, &post, &plan, &options.keeping_video()).await;
        assert_eq!((kept.attachments.len(), kept.video_link), (1, None));
        assert!(kept.attached_video.is_some());
    }
}
