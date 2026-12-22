//! Instagram post data (native engine).
//!
//! Data comes from **two public** sources that need no login or API key, fetched in **parallel**
//! (total latency is that of one request):
//! - **Embed page** (`/{p|reel|tv}/{code}/embed/captioned/`): author username, verified mark,
//!   avatar, caption and like/comment counts. Instagram renders this page on the **server** (SSR)
//!   for non-browser User-Agents, so the bot uses one.
//! - **Post page** (`/{kind}/{code}/`): `og:title` (display name), `og:url` (username),
//!   `og:description` (likes/comments/date) and `og:image`.
//!
//! A third endpoint is used only when `INSTAGRAM_SESSIONID` is set: the app API
//! (`/api/v1/media/{pk}/info/`) supplies the video mp4 and carousel images. If all three are
//! useless (e.g. a login wall) an error is returned. Without a session Instagram does not include
//! the video/reel stream (mp4) in the page source, so the card shows the video's **cover frame**
//! and the post link gets a `Reel`/`Video` label.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;
use tracing::{debug, warn};

use super::opengraph::{self, OpenGraph};
use super::{
    Author, BuiltinPost, Media, MediaKind, Stats, month_number, parse_compact_count,
    parse_timestamp, unescape_html,
};
use crate::converters::parser::{ParsedPost, Platform};

/// Extracts kind + code from a permalink (`/p/`, `/reel/`, `/reels/`, `/tv/`).
static PERMALINK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"instagram\.com/(p|reel|reels|tv)/([A-Za-z0-9_-]+)")
        .expect("valid Instagram permalink regex")
});

static MEDIA_TYPE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)data-media-type="([A-Za-z]+)""#).expect("valid media kind regex")
});
static USERNAME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<span class="UsernameText">([^<]*)</span>"#).expect("valid username regex")
});
/// `alt="Instagram post shared by @user"` (fallback source of the username).
static ALT_USERNAME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)Instagram post shared by (?:&#0?64;|@)([A-Za-z0-9_.]+)")
        .expect("valid alt username regex")
});
static VERIFIED_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)class="UsernameText">[^<]*</span>\s*<i class="Sprite[^"]*VerifiedSprite"#)
        .expect("valid verified regex")
});
static AVATAR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)class="AvatarContainer".*?<img[^>]*\ssrc="([^"]+)""#)
        .expect("valid avatar regex")
});
static IMAGE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)EmbeddedMediaImage"[^>]*\ssrc="([^"]+)""#).expect("valid media image regex")
});
static LIKES_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)class="SocialProof">.{0,600}?([0-9][0-9.,]*[KkMmBb]?)\s*likes"#)
        .expect("valid like regex")
});
static COMMENTS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)View all ([0-9][0-9.,]*[KkMmBb]?) comments").expect("valid comment regex")
});
static CAPTION_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<div class="Caption">(.*?)<div class="CaptionComments""#)
        .expect("valid caption regex")
});
static CAPTION_FALLBACK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<div class="Caption">(.*?)<div class="Footer""#)
        .expect("valid fallback caption regex")
});
static CAPTION_USERNAME_TAG_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)<a class="CaptionUsername".*?</a>"#).expect("valid caption username regex")
});
static BR_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").expect("valid br regex"));
static ANCHOR_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<a[^>]*>(.*?)</a>").expect("valid anchor regex"));
static TAG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<[^>]+>").expect("valid tag regex"));

// OpenGraph description: `975K likes, 16K comments - user on August 26, 2022: "..."`.
static OG_LIKES_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)([0-9][0-9.,]*[KkMmBb]?)\s+likes").expect("valid og like regex")
});
static OG_COMMENTS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)([0-9][0-9.,]*[KkMmBb]?)\s+comments").expect("valid og comment regex")
});
static OG_DATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)\bon ([A-Za-z]+) ([0-9]{1,2}), ([0-9]{4}):").expect("valid og date regex")
});
static OG_URL_USERNAME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"instagram\.com/([A-Za-z0-9_.]+)/(?:p|reel|reels|tv)/").expect("valid og url regex")
});

// Session (sessionid) support
//
// Instagram does not give the reel/video stream (mp4) or the full set of carousel images to clients
// **without a login**: without a cookie `/api/v1/media/{pk}/info/` redirects to the login page, the
// embed page's `contextJSON` is `null` and the web GraphQL blocks non-browser clients. The mp4 is
// therefore fetched **only** if `INSTAGRAM_SESSIONID` is set; otherwise the card has the cover
// image + `Reel` label.

/// Shortcode alphabet: an Instagram media id (pk) is encoded in this base-64 alphabet.
const SHORTCODE_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
/// Endpoint bases of the app API (`/media/{pk}/info/`).
///
/// The primary path is the iOS app id + `i.instagram.com` (used by yt-dlp too); if it fails
/// silently, the web id + `www.instagram.com` is tried once.
const SESSION_API_BASES: [(&str, &str); 2] = [
    ("https://i.instagram.com/api/v1/media", "124024574287414"),
    ("https://www.instagram.com/api/v1/media", "936619743392459"),
];
/// Client identity the app API expects (mobile app User-Agent).
const SESSION_USER_AGENT: &str = "Instagram 273.0.0.16.70 (iPhone15,2; iOS 17_5_1; en_US; en-US; scale=3.00; 1290x2796; 470085518)";
/// Maximum body read for the session response (1 MB): plenty for the video list + caption.
const SESSION_MAX_BODY_BYTES: usize = 1024 * 1024;
/// **Total** time of the session attempts. They are sequential (endpoint × cookie form) and each
/// can take [`super::REQUEST_TIMEOUT`]; without a limit an unresponsive endpoint could hold the
/// card up four times over while the public sources were long ready.
const SESSION_TOTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
/// When every endpoint rejects the cookie in every form, the session path is skipped for this long:
/// a dead cookie would delay every Instagram card by ~2 s of sequential attempts.
const SESSION_REJECT_BACKOFF: std::time::Duration = std::time::Duration::from_secs(600);

/// Last successful attempt: (endpoint index, was the cookie decoded?). The next request tries it
/// first.
static SESSION_PREFERRED: std::sync::Mutex<Option<(usize, bool)>> = std::sync::Mutex::new(None);
/// When a rejected session path is tried again.
static SESSION_RETRY_AFTER: std::sync::Mutex<Option<std::time::Instant>> =
    std::sync::Mutex::new(None);

/// Media and enriching fields read from the session API.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SessionMedia {
    /// All media of the post: the video if there is one; for a carousel every item in order.
    media: Vec<Media>,
    username: Option<String>,
    full_name: Option<String>,
    avatar: Option<String>,
    is_verified: bool,
    caption: Option<String>,
    likes: Option<u64>,
    comments: Option<u64>,
    views: Option<u64>,
    taken_at: Option<i64>,
    /// `product_type == "clips"` → the post is a reel.
    is_reel: bool,
}

impl SessionMedia {
    /// Do the resolved media include a video?
    fn has_video(&self) -> bool {
        self.media.iter().any(Media::is_video)
    }
}

/// Converts an Instagram shortcode to the numeric media id (pk).
///
/// `BsOGulcndj-` → `1949525278281554174` (verified against `data-media-id` on Instagram's embed
/// page).
fn shortcode_to_pk(shortcode: &str) -> Option<u64> {
    if shortcode.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    for byte in shortcode.bytes() {
        let digit = SHORTCODE_ALPHABET.iter().position(|c| *c == byte)? as u64;
        value = value.checked_mul(64)?.checked_add(digit)?;
    }
    Some(value)
}

/// Fetches post data from the session API (only useful with a cookie).
///
/// Any error (invalid cookie, private post, network error, login redirect) returns `None`: the card
/// is still made from the public sources. All attempts together are limited by
/// [`SESSION_TOTAL_TIMEOUT`].
async fn fetch_session_media(
    client: &reqwest::Client,
    code: &str,
    sessionid: Option<&str>,
) -> Option<SessionMedia> {
    let token = sessionid.map(str::trim).filter(|t| !t.is_empty())?;
    let pk = shortcode_to_pk(code)?;
    if let Ok(session) =
        tokio::time::timeout(SESSION_TOTAL_TIMEOUT, try_session_bases(client, pk, token)).await
    {
        session
    } else {
        debug!(
            "Instagram session data did not arrive within {} s",
            SESSION_TOTAL_TIMEOUT.as_secs()
        );
        None
    }
}

/// Tries the endpoints in order, each with the raw and decoded form of the cookie. The last working
/// combination goes first; if the cookie is rejected everywhere, the session path is skipped for a
/// while.
async fn try_session_bases(client: &reqwest::Client, pk: u64, token: &str) -> Option<SessionMedia> {
    if SESSION_RETRY_AFTER
        .lock()
        .ok()?
        .is_some_and(|retry_after| std::time::Instant::now() < retry_after)
    {
        return None;
    }
    // A browser cookie may be encoded with `%3A`: both the raw and the decoded value are tried.
    let decoded = token.replace("%3A", ":").replace("%3a", ":");
    let preferred = *SESSION_PREFERRED.lock().ok()?;
    let attempts = session_attempt_order(preferred, decoded != token);

    let mut rejected_everywhere = true;
    let mut skipped_base = None;
    for (base_index, use_decoded) in attempts {
        if skipped_base == Some(base_index) {
            continue;
        }
        let (base, app_id) = SESSION_API_BASES[base_index];
        let url = format!("{base}/{pk}/info/");
        let cookie = format!("sessionid={}", if use_decoded { &decoded } else { token });
        let request = crate::telemetry::InFlight::start(crate::telemetry::HttpHost::Instagram);
        match session_attempt(client, &url, app_id, cookie).await {
            SessionAttempt::Found(session) => {
                request.success(0);
                if let Ok(mut slot) = SESSION_PREFERRED.lock() {
                    *slot = Some((base_index, use_decoded));
                }
                return Some(session);
            }
            SessionAttempt::Rejected => request.error(),
            // The cookie is valid but this endpoint has no post (deleted/private, or the silent
            // empty response of `i.instagram`): the other cookie form would give the same result,
            // so try the next endpoint.
            SessionAttempt::Missing => {
                request.success(0);
                rejected_everywhere = false;
                skipped_base = Some(base_index);
            }
            // If the endpoint is unreachable, the other cookie form gives the same result: next
            // endpoint.
            SessionAttempt::Unreachable => {
                request.error();
                rejected_everywhere = false;
                skipped_base = Some(base_index);
            }
        }
    }
    if rejected_everywhere {
        if let Ok(mut slot) = SESSION_RETRY_AFTER.lock() {
            *slot = Some(std::time::Instant::now() + SESSION_REJECT_BACKOFF);
        }
        warn!(
            "Instagram session cookie (INSTAGRAM_SESSIONID) rejected; not trying again for {} \
             min. It may have expired: renew it.",
            SESSION_REJECT_BACKOFF.as_secs() / 60
        );
        crate::alerts::notify(
            "instagram_session",
            "Instagram oturum çerezi (`INSTAGRAM_SESSIONID`) reddedildi; süresi dolmuş olabilir. \
             Yenileyene kadar reel'ler kapak karesiyle gösterilir."
                .to_string(),
        );
    }
    None
}

/// (endpoint index, decoded cookie) combinations to try: the last working one, then the default
/// order.
fn session_attempt_order(
    preferred: Option<(usize, bool)>,
    has_decoded: bool,
) -> Vec<(usize, bool)> {
    let mut order: Vec<(usize, bool)> = preferred.into_iter().collect();
    for base_index in 0..SESSION_API_BASES.len() {
        for use_decoded in [false, true] {
            if (use_decoded && !has_decoded) || order.contains(&(base_index, use_decoded)) {
                continue;
            }
            order.push((base_index, use_decoded));
        }
    }
    order
}

enum SessionAttempt {
    Found(SessionMedia),
    /// The endpoint rejected the cookie (login page, 401/403, redirect, unreadable body).
    Rejected,
    /// The cookie was accepted but no post came back (404 or JSON without media).
    Missing,
    /// Connection failed or timed out.
    Unreachable,
}

async fn session_attempt(
    client: &reqwest::Client,
    url: &str,
    app_id: &str,
    cookie: String,
) -> SessionAttempt {
    let response = client
        .get(url)
        .header("user-agent", SESSION_USER_AGENT)
        .header("x-ig-app-id", app_id)
        .header("x-ig-www-claim", "0")
        .header("x-asbd-id", "359341")
        .header("x-ig-capabilities", "3brTvw8=")
        .header("x-ig-connection-type", "WIFI")
        .header("accept", "*/*")
        .header("cookie", cookie)
        .timeout(super::REQUEST_TIMEOUT)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(err) => {
            debug!("Instagram session request failed ({url}): {err}");
            return SessionAttempt::Unreachable;
        }
    };
    let status = response.status();
    let body = if status.is_success() {
        read_body_limited(response, SESSION_MAX_BODY_BYTES).await
    } else {
        None
    };
    let attempt = classify_session_response(status, body.as_deref());
    if let SessionAttempt::Found(session) = &attempt {
        debug!(
            "Instagram session data received ({url}): {} media, video: {}",
            session.media.len(),
            session.has_video()
        );
    } else {
        debug!("Instagram session response unusable ({status}): {url}");
    }
    attempt
}

/// Turns the session response into a result. Only a response that shows a rejected cookie becomes
/// `Rejected`; the backoff (`SESSION_REJECT_BACKOFF`) looks at nothing else.
fn classify_session_response(status: reqwest::StatusCode, body: Option<&str>) -> SessionAttempt {
    if status == reqwest::StatusCode::NOT_FOUND {
        return SessionAttempt::Missing;
    }
    // Server errors and rate limits are temporary and unrelated to the cookie.
    if status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return SessionAttempt::Unreachable;
    }
    // Instagram returns 401/403 for an invalid cookie (the redirect to the login page is caught
    // below).
    if !status.is_success() {
        return SessionAttempt::Rejected;
    }
    // A body that is empty, larger than 1 MiB or not UTF-8 is unrelated to the cookie.
    let Some(body) = body else {
        return SessionAttempt::Missing;
    };
    // The login page an invalid cookie redirects to is HTML and does not parse as JSON.
    let Ok(json) = serde_json::from_str::<Value>(body) else {
        return SessionAttempt::Rejected;
    };
    match parse_session_media(&json) {
        Some(session) if !session.media.is_empty() => SessionAttempt::Found(session),
        // With an invalid cookie the app API can also return 200 + `login_required`.
        _ if json.get("require_login").and_then(Value::as_bool) == Some(true)
            || json.get("message").and_then(Value::as_str) == Some("login_required") =>
        {
            SessionAttempt::Rejected
        }
        _ => SessionAttempt::Missing,
    }
}

/// Reads the response body up to the limit as UTF-8 (`None` = empty/too large/invalid body).
async fn read_body_limited(response: reqwest::Response, max: usize) -> Option<String> {
    let body = crate::utils::read_limited_bytes(response, max).await.ok()?;
    String::from_utf8(body).ok()
}

/// Parses the app API response (`{"items":[…]}`); `None` without a post.
fn parse_session_media(json: &Value) -> Option<SessionMedia> {
    let item = json.get("items")?.as_array()?.first()?;

    // Carousel: every item goes into the gallery. A single post has only itself.
    let mut media: Vec<Media> = Vec::new();
    match item.get("carousel_media").and_then(Value::as_array) {
        Some(nodes) if !nodes.is_empty() => {
            for node in nodes {
                push_session_node(&mut media, node);
            }
        }
        _ => push_session_node(&mut media, item),
    }

    let user = item.get("user");
    Some(SessionMedia {
        media,
        username: string_field(user, "username"),
        full_name: string_field(user, "full_name"),
        avatar: string_field(user, "profile_pic_url"),
        is_verified: user
            .and_then(|u| u.get("is_verified"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        caption: item
            .get("caption")
            .and_then(|caption| caption.get("text"))
            .and_then(Value::as_str)
            .map(str::to_string),
        likes: item.get("like_count").and_then(Value::as_u64),
        comments: item.get("comment_count").and_then(Value::as_u64),
        // The view count field has different names depending on the version.
        views: [
            "play_count",
            "ig_play_count",
            "view_count",
            "video_view_count",
        ]
        .iter()
        .find_map(|key| item.get(*key).and_then(Value::as_u64)),
        taken_at: item.get("taken_at").and_then(Value::as_i64),
        is_reel: item
            .get("product_type")
            .and_then(Value::as_str)
            .is_some_and(|value| value == "clips"),
    })
}

/// Reads a non-empty text field from a JSON object.
fn string_field(parent: Option<&Value>, key: &str) -> Option<String> {
    parent
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.is_empty())
}

/// Adds a single media node (post or carousel item) to the list.
fn push_session_node(out: &mut Vec<Media>, node: &Value) {
    let poster = node.get("image_versions2").and_then(largest_candidate_url);
    let width = node
        .get("original_width")
        .and_then(Value::as_u64)
        .map(|value| value as u32);
    let height = node
        .get("original_height")
        .and_then(Value::as_u64)
        .map(|value| value as u32);

    if let Some(video) = session_video_url(node) {
        out.push(Media {
            alt: None,
            kind: MediaKind::Video,
            url: video,
            poster,
            width,
            height,
            duration: node
                .get("video_duration")
                .and_then(Value::as_f64)
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                // Same as other platforms: the duration is rounded up to whole seconds.
                .map(|seconds| seconds.ceil() as u64),
        });
    } else if let Some(image) = poster {
        out.push(Media {
            alt: node
                .get("accessibility_caption")
                .and_then(Value::as_str)
                .map(str::to_string),
            kind: MediaKind::Image,
            url: image,
            poster: None,
            width,
            height,
            duration: None,
        });
    }
}

/// Picks the highest-resolution mp4 from `video_versions`.
fn session_video_url(node: &Value) -> Option<String> {
    node.get("video_versions")?
        .as_array()?
        .iter()
        .max_by_key(|version| version.get("width").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|version| version.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|url| !url.is_empty())
}

/// Picks the highest-resolution image from `image_versions2.candidates`.
fn largest_candidate_url(image_versions: &Value) -> Option<String> {
    image_versions
        .get("candidates")?
        .as_array()?
        .iter()
        .max_by_key(|candidate| candidate.get("width").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|candidate| candidate.get("url"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|url| !url.is_empty())
}

/// Kind of the permalink. Instagram redirects `/reels/` to `/reel/`, so they are the same kind;
/// requests go straight to the canonical path (no extra redirect).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PostKind {
    Post,
    Reel,
    Tv,
}

impl PostKind {
    fn from_path(segment: &str) -> Option<Self> {
        match segment {
            "p" => Some(Self::Post),
            "reel" | "reels" => Some(Self::Reel),
            "tv" => Some(Self::Tv),
            _ => None,
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Post => "p",
            Self::Reel => "reel",
            Self::Tv => "tv",
        }
    }

    /// Does the link itself point at a video?
    fn is_video(self) -> bool {
        matches!(self, Self::Reel | Self::Tv)
    }
}

/// Fields extracted from the embed (SSR) page.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct EmbedData {
    media_type: Option<String>,
    username: Option<String>,
    verified: bool,
    avatar: Option<String>,
    caption: Option<String>,
    likes: Option<u64>,
    comments: Option<u64>,
    /// High-resolution image of the post (cover frame for a video).
    image: Option<String>,
}

impl EmbedData {
    /// Does the page really contain a post? (`false` for a login wall/empty page.)
    fn is_useful(&self) -> bool {
        self.username.is_some() || self.image.is_some() || self.caption.is_some()
    }
}

/// Fetches an Instagram post from the two public sources (embed + OpenGraph) and, if configured,
/// the session API in **parallel** and turns it into a card.
///
/// `instagram_sessionid` is needed only for the reel/video mp4 and the full set of carousel images;
/// without it no session request is made.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    instagram_sessionid: Option<&str>,
) -> Result<BuiltinPost, String> {
    let (kind, code) = parse_permalink(&parsed.original_url).ok_or_else(|| {
        format!(
            "Instagram permalink could not be resolved: {}",
            parsed.original_url
        )
    })?;

    let path = kind.path();
    let embed_url = format!("https://www.instagram.com/{path}/{code}/embed/captioned/");
    let page_url = format!("https://www.instagram.com/{path}/{code}/");

    // The three endpoints are requested in **parallel**: total latency is that of one request.
    let (embed_html, page_html, session) = tokio::join!(
        super::get_text(client, &embed_url),
        super::get_text(client, &page_url),
        fetch_session_media(client, &code, instagram_sessionid),
    );

    let embed = embed_html
        .inspect_err(|err| debug!("Instagram embed page could not be fetched: {err}"))
        .ok()
        .map(|html| parse_embed(&html))
        .filter(EmbedData::is_useful);
    let graph = page_html
        .inspect_err(|err| debug!("Instagram post page could not be fetched: {err}"))
        .ok()
        .map(|html| opengraph::parse_open_graph(&html))
        .filter(graph_is_useful);

    if embed.is_none() && graph.is_none() && session.is_none() {
        return Err(format!(
            "Instagram post data could not be fetched (possibly a login wall): {}",
            parsed.original_url
        ));
    }

    Ok(build_post(parsed, kind, embed, graph, session))
}

/// Is the OpenGraph data enough for a card? (A login wall returns only the site name.)
fn graph_is_useful(graph: &OpenGraph) -> bool {
    graph.image.is_some() || graph.description.is_some()
}

/// Extracts post kind and code from a permalink.
fn parse_permalink(url: &str) -> Option<(PostKind, String)> {
    let caps = PERMALINK_REGEX.captures(url)?;
    Some((
        PostKind::from_path(caps.get(1)?.as_str())?,
        caps.get(2)?.as_str().to_string(),
    ))
}

/// Parses the SSR embed page.
fn parse_embed(html: &str) -> EmbedData {
    let username = USERNAME_REGEX
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| unescape_html(m.as_str()).trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            ALT_USERNAME_REGEX
                .captures(html)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        });

    let caption = CAPTION_REGEX
        .captures(html)
        .or_else(|| CAPTION_FALLBACK_REGEX.captures(html))
        .and_then(|c| c.get(1))
        .map(|m| clean_caption(m.as_str()))
        .filter(|text| !text.is_empty());

    EmbedData {
        media_type: MEDIA_TYPE_REGEX
            .captures(html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string()),
        username,
        verified: VERIFIED_REGEX.is_match(html),
        avatar: first_capture(&AVATAR_REGEX, html),
        caption,
        likes: number_from(&LIKES_REGEX, html),
        comments: number_from(&COMMENTS_REGEX, html),
        image: first_capture(&IMAGE_REGEX, html),
    }
}

/// Returns the regex's first capture group (HTML entities decoded).
fn first_capture(regex: &Regex, html: &str) -> Option<String> {
    regex
        .captures(html)
        .and_then(|c| c.get(1))
        .map(|m| unescape_html(m.as_str()).trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Converts the regex's first capture group from a compact number (`975K` → 975000).
fn number_from(regex: &Regex, text: &str) -> Option<u64> {
    regex
        .captures(text)
        .and_then(|c| c.get(1))
        .and_then(|m| parse_compact_count(m.as_str()))
}

/// Converts the embed caption to plain text: the username link is dropped, `<br />` becomes a line
/// break, hashtag links (`#tag`) are kept, remaining HTML tags and entities are cleaned.
fn clean_caption(raw: &str) -> String {
    let without_username = CAPTION_USERNAME_TAG_REGEX.replace_all(raw, "");
    let with_breaks = BR_REGEX.replace_all(&without_username, "\n");
    let with_tags = ANCHOR_REGEX.replace_all(&with_breaks, "$1");
    let text = TAG_REGEX.replace_all(&with_tags, "");
    let decoded = unescape_html(&text);

    // 3+ consecutive line breaks become 2; line starts/ends are trimmed.
    let mut out = String::with_capacity(decoded.len());
    let mut blank_run = 0;
    for line in decoded.split('\n') {
        let line = line.trim();
        if line.is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
        } else {
            blank_run = 0;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out.trim().to_string()
}

/// Merges embed, OpenGraph and (if any) session API data into the post model. Embed (SSR) fields
/// take precedence, OpenGraph fills the gaps, and the session API supplies the media and exact
/// metrics/names.
fn build_post(
    parsed: &ParsedPost,
    kind: PostKind,
    embed: Option<EmbedData>,
    graph: Option<OpenGraph>,
    session: Option<SessionMedia>,
) -> BuiltinPost {
    let embed = embed.unwrap_or_default();
    let graph = graph.unwrap_or_default();
    let description = graph.description.as_deref();

    let mut post = BuiltinPost::new(
        Platform::Instagram,
        parsed.original_url.clone(),
        author(&embed, &graph, session.as_ref()),
    );

    // Caption: the embed's first, otherwise a cleaned og:description.
    post.text = embed
        .caption
        .clone()
        .or_else(|| description.and_then(caption_from_og_description))
        .unwrap_or_default();

    // Date: `... on August 26, 2022: ...` in og:description.
    post.created_at = description.and_then(parse_ig_date);

    // Metrics: embed (exact) first, otherwise og (abbreviated: 975K).
    let og_stat = |regex: &Regex| description.and_then(|text| number_from(regex, text));
    post.stats = Stats {
        replies: embed
            .comments
            .or_else(|| og_stat(&OG_COMMENTS_REGEX))
            .unwrap_or(0),
        likes: embed
            .likes
            .or_else(|| og_stat(&OG_LIKES_REGEX))
            .unwrap_or(0),
        ..Stats::default()
    };

    // Media: embed image (cover frame for a video) first, otherwise the og image/video.
    if let Some(image) = embed.image.clone().or_else(|| graph.image.clone()) {
        post.media.push(Media {
            alt: None,
            kind: MediaKind::Image,
            url: image,
            poster: None,
            width: None,
            height: None,
            duration: None,
        });
    } else if let Some(video) = graph.video.clone() {
        post.media.push(Media {
            alt: None,
            kind: MediaKind::Video,
            url: video,
            poster: graph.image.clone(),
            width: None,
            height: None,
            duration: None,
        });
    }

    // Media: the session API (if any) is authoritative: reel/video mp4 and the whole carousel.
    let session_reel = session.as_ref().is_some_and(|session| session.is_reel);
    if let Some(session) = session {
        apply_session(&mut post, session);
    }

    // Video/reel mark: when the mp4 cannot be embedded the card shows the cover + a label.
    let video = post.media.iter().any(Media::is_video)
        || embed.media_type.as_deref() == Some("GraphVideo")
        || kind.is_video();
    if video {
        let reel = session_reel || kind == PostKind::Reel;
        post.extra_label = Some(if reel { "Reel" } else { "Video" }.to_string());
    }

    post
}

/// Resolves the author identity from all sources at once.
///
/// Username: embed > og:url path > session API. Display name: og:title > the session API's
/// `full_name` > username > "Instagram".
fn author(embed: &EmbedData, graph: &OpenGraph, session: Option<&SessionMedia>) -> Author {
    let nonblank = |value: &Option<String>| value.clone().filter(|v| !v.trim().is_empty());
    let username = nonblank(&embed.username)
        .or_else(|| graph.url.as_deref().and_then(username_from_og_url))
        .or_else(|| session.and_then(|s| nonblank(&s.username)))
        .unwrap_or_default();
    let name = graph
        .title
        .as_deref()
        .and_then(display_name_from_title)
        .or_else(|| session.and_then(|s| nonblank(&s.full_name)))
        .or_else(|| (!username.is_empty()).then(|| username.clone()))
        .unwrap_or_else(|| "Instagram".to_string());

    let mut author = Author::new(name, username.clone());
    author.verified = embed.verified || session.is_some_and(|s| s.is_verified);
    author.avatar = embed
        .avatar
        .clone()
        .or_else(|| session.and_then(|s| s.avatar.clone()));
    author.profile_url =
        (!username.is_empty()).then(|| format!("https://www.instagram.com/{username}/"));
    author
}

/// Applies media, text, date and metrics from the session API to the card.
///
/// Media are replaced as the **authoritative source** (the reel/video mp4 plays in the card, all
/// carousel items go into the gallery). Caption and date are filled only if missing; metrics are
/// replaced with the API's exact values. (The author identity is resolved in [`author`].)
fn apply_session(post: &mut BuiltinPost, session: SessionMedia) {
    if !session.media.is_empty() {
        post.media = session.media;
    }
    if post.text.trim().is_empty()
        && let Some(caption) = session.caption.filter(|c| !c.trim().is_empty())
    {
        post.text = caption;
    }
    if post.created_at.is_none() {
        post.created_at = session.taken_at;
    }
    if let Some(likes) = session.likes.filter(|v| *v > 0) {
        post.stats.likes = likes;
    }
    if let Some(comments) = session.comments.filter(|v| *v > 0) {
        post.stats.replies = comments;
    }
    if let Some(views) = session.views.filter(|v| *v > 0) {
        post.stats.views = Some(views);
    }
}

/// Extracts the display name from an og:title of the form `<Name> on Instagram: "..."`.
fn display_name_from_title(title: &str) -> Option<String> {
    let index = title.find(" on Instagram:")?;
    let name = title[..index].trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Extracts the username from the `og:url` path (`.../user/reel/code/` → `user`).
fn username_from_og_url(url: &str) -> Option<String> {
    OG_URL_USERNAME_REGEX
        .captures(url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Extracts the caption from an og:description of the form `... on <date>: "<caption>".`
fn caption_from_og_description(description: &str) -> Option<String> {
    let start = description.find(": \"")? + 3;
    let mut text = description[start..].trim_end().to_string();
    if let Some(stripped) = text.strip_suffix('.') {
        text = stripped.trim_end().to_string();
    }
    if let Some(stripped) = text.strip_suffix('"') {
        text = stripped.trim_end().to_string();
    }
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Converts the `on August 26, 2022:` date in og:description to a unix timestamp.
fn parse_ig_date(description: &str) -> Option<i64> {
    let caps = OG_DATE_REGEX.captures(description)?;
    let month = month_number(caps.get(1)?.as_str())?;
    let day: i64 = caps.get(2)?.as_str().parse().ok()?;
    let year: i64 = caps.get(3)?.as_str().parse().ok()?;
    parse_timestamp(&format!("{year:04}-{month:02}-{day:02}T00:00:00Z"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a response that rejects the cookie triggers the backoff; temporary errors and
    /// post-specific responses do not.
    #[test]
    fn session_responses_are_classified_by_what_they_say_about_the_cookie() {
        use reqwest::StatusCode;
        let kind = |status: u16, body: Option<&str>| match classify_session_response(
            StatusCode::from_u16(status).unwrap(),
            body,
        ) {
            SessionAttempt::Found(_) => "found",
            SessionAttempt::Rejected => "rejected",
            SessionAttempt::Missing => "missing",
            SessionAttempt::Unreachable => "unreachable",
        };
        let media = r#"{"items":[{"media_type":1,"image_versions2":{"candidates":[{"url":"https://scontent.cdninstagram.com/a.jpg","width":1080,"height":1080}]}}]}"#;
        assert_eq!(kind(200, Some(media)), "found");
        assert_eq!(kind(401, None), "rejected");
        assert_eq!(kind(403, None), "rejected");
        assert_eq!(kind(200, Some("<html>login</html>")), "rejected");
        assert_eq!(
            kind(200, Some(r#"{"message":"login_required","status":"fail"}"#)),
            "rejected"
        );
        assert_eq!(kind(404, None), "missing");
        assert_eq!(kind(200, Some(r#"{"items":[]}"#)), "missing");
        assert_eq!(kind(200, None), "missing");
        assert_eq!(kind(500, None), "unreachable");
        assert_eq!(kind(503, None), "unreachable");
        assert_eq!(kind(429, None), "unreachable");
    }

    /// The last working combination goes first; the decoded form is tried only if it differs from
    /// the raw value.
    #[test]
    fn session_attempts_start_with_the_last_working_combination() {
        assert_eq!(
            session_attempt_order(None, false),
            vec![(0, false), (1, false)]
        );
        assert_eq!(
            session_attempt_order(Some((1, true)), true),
            vec![(1, true), (0, false), (0, true), (1, false)]
        );
    }
    use std::time::Duration;

    /// (Shortened) sample from a real SSR embed page: photo post.
    const EMBED_PHOTO: &str = r#"<html class="_9dls"><body>
        <div class="EmbedFrame" data-media-type="GraphImage" data-media-id="1949525278281554174" data-owner-id="10013772027">
        <div><div class="Header">
        <div class="AvatarContainer"><a class="Avatar" href="https://www.instagram.com/world_record_egg/">
        <img src="https://scontent.cdninstagram.com/avatar.jpg?stp=dst-jpg_s100x100&amp;_nc_cat=110" alt="world_record_egg" /></a></div>
        <div class="HeaderText"><a class="Username"><span class="UsernameText">world_record_egg</span>
        <i class="Sprite VerifiedSprite img sp_qYtR2jXevE_ sx_eee86e"><u>Doğrulandı</u></i></a></div></div>
        <div class="Content EmbedFrame"><a class="EmbeddedMedia"><img class="EmbeddedMediaImage"
        alt="Instagram post shared by &#064;world_record_egg"
        src="https://instagram.fesb6-1.fna.fbcdn.net/v/photo.jpg?stp=dst-jpg_e35&amp;_nc_cat=104" srcset="/x 1x" /></a></div>
        <div class="SocialProof"><a href="https://www.instagram.com/p/BsOGulcndj-/">60,279,326 likes</a></div>
        <div class="Caption"><a class="CaptionUsername" href="/x">world_record_egg</a><br /><br />
        Let&#x2019;s set a world record together!<br /><br /><a href="/explore/tags/EggGang/">#EggGang</a>
        <div class="CaptionComments"><a class="CaptionCommentsExpand">View all 3,771,804 comments</a></div></div>
        <div class="Footer"><a class="CommentInput">Add a comment...</a></div></div></div></body></html>"#;

    /// (Shortened) sample from a real SSR embed page: reel (video).
    const EMBED_REEL: &str = r#"<div class="EmbedFrame" data-media-type="GraphVideo" data-media-id="2913440072144448240" data-owner-id="25025320">
        <div class="Header"><div class="AvatarContainer">
        <a class="Avatar" href="https://www.instagram.com/instagram/"><img src="https://scontent.cdninstagram.com/ig.jpg" alt="instagram" /></a></div>
        <div class="HeaderText"><a class="Username"><span class="UsernameText">instagram</span>
        <i class="Sprite VerifiedSprite img sp_x"><u>Doğrulandı</u></i></a></div></div>
        <div class="Content EmbedFrame"><img class="EmbeddedMediaImage" alt="Instagram post shared by &#064;instagram"
        src="https://instagram.fesb6-1.fna.fbcdn.net/v/cover.jpg?stp=dst-jpg_e15" /></div>
        <div class="SocialProof"><a href="/x">975K likes</a></div>
        <div class="Caption"><a class="CaptionUsername" href="/x">instagram</a><br /><br />Gingerton<br /><br />
        Reel by &#064;august_thegingercat<div class="CaptionComments"><a>View all 16K comments</a></div></div>
        <div class="Footer">Add a comment...</div>"#;

    fn parsed(kind: &str, code: &str) -> ParsedPost {
        ParsedPost {
            platform: Platform::Instagram,
            is_spoiler: false,
            user_comment: None,
            original_url: format!("https://www.instagram.com/{kind}/{code}"),
        }
    }

    #[test]
    fn permalink_is_parsed() {
        assert_eq!(
            parse_permalink("https://www.instagram.com/reel/C3abcXYZ123/?igsh=abcdef"),
            Some((PostKind::Reel, "C3abcXYZ123".to_string()))
        );
        assert_eq!(
            parse_permalink("https://instagram.com/p/BsOGulcndj-"),
            Some((PostKind::Post, "BsOGulcndj-".to_string()))
        );
        assert_eq!(
            parse_permalink("https://www.instagram.com/tv/BkfuX9UB-eK/"),
            Some((PostKind::Tv, "BkfuX9UB-eK".to_string()))
        );
        assert_eq!(
            parse_permalink("https://www.instagram.com/reels/C3abcXYZ123/"),
            Some((PostKind::Reel, "C3abcXYZ123".to_string())),
            "/reels/ is reduced to the canonical /reel/ path"
        );
        assert_eq!(PostKind::Reel.path(), "reel");
        assert_eq!(parse_permalink("https://x.com/user/status/1"), None);
    }

    #[test]
    fn compact_numbers_are_parsed() {
        assert_eq!(parse_compact_count("60,279,326"), Some(60_279_326));
        assert_eq!(parse_compact_count("975K"), Some(975_000));
        assert_eq!(parse_compact_count("1.5M"), Some(1_500_000));
        assert_eq!(parse_compact_count("2b"), Some(2_000_000_000));
        assert_eq!(parse_compact_count("12"), Some(12));
        assert_eq!(parse_compact_count(""), None);
        // A floating point error is rounded, not truncated (1.15 × 1000 = 1149.999…).
        assert_eq!(parse_compact_count("1.15K"), Some(1_150));
        assert_eq!(parse_compact_count("2.3M"), Some(2_300_000));
    }

    /// Session API (`/media/{pk}/info/`) response: reel (video).
    const SESSION_REEL: &str = r#"{
        "items": [{
            "taken_at": 1784937600,
            "product_type": "clips",
            "media_type": 2,
            "like_count": 2000000,
            "comment_count": 3000,
            "play_count": 12345678,
            "caption": {"text": "Have you ever experienced this before?"},
            "user": {"username": "efewissiex", "full_name": "Efe ince", "is_verified": true},
            "original_width": 1080,
            "original_height": 1920,
            "video_duration": 12.34,
            "image_versions2": {"candidates": [
                {"width": 640, "height": 1136, "url": "https://cdn/cover-small.jpg"},
                {"width": 1080, "height": 1920, "url": "https://cdn/cover.jpg"}
            ]},
            "video_versions": [
                {"width": 720, "height": 1280, "url": "https://cdn/video-720.mp4"},
                {"width": 1080, "height": 1920, "url": "https://cdn/video-1080.mp4"}
            ]
        }]
    }"#;

    /// Session API response: carousel (two images + one video).
    const SESSION_CAROUSEL: &str = r#"{
        "items": [{
            "media_type": 8,
            "carousel_media": [
                {"image_versions2": {"candidates": [
                    {"width": 1080, "height": 1080, "url": "https://cdn/a.jpg"}]}},
                {"image_versions2": {"candidates": [
                    {"width": 720, "height": 1280, "url": "https://cdn/b.jpg"}]}},
                {"video_versions": [{"width": 640, "height": 1136, "url": "https://cdn/c.mp4"}],
                 "image_versions2": {"candidates": [
                    {"width": 640, "height": 1136, "url": "https://cdn/c.jpg"}]}}
            ]
        }]
    }"#;

    #[test]
    fn shortcode_converts_to_media_pk() {
        // Matches the `data-media-id` values on Instagram's embed page exactly.
        assert_eq!(
            shortcode_to_pk("BsOGulcndj-"),
            Some(1_949_525_278_281_554_174)
        );
        assert_eq!(
            shortcode_to_pk("Chunk8-jurw"),
            Some(2_913_440_072_144_448_240)
        );
        assert_eq!(shortcode_to_pk(""), None);
        assert_eq!(
            shortcode_to_pk("inválid!"),
            None,
            "a character outside the alphabet is rejected"
        );
    }

    #[test]
    fn session_reel_is_parsed_with_mp4_poster_and_stats() {
        let json: Value = serde_json::from_str(SESSION_REEL).unwrap();
        let session = parse_session_media(&json).expect("the reel must be resolved");

        assert!(session.has_video());
        assert!(session.is_reel, "product_type=clips → reel");
        assert_eq!(session.media.len(), 1);
        assert_eq!(session.media[0].kind, MediaKind::Video);
        // The highest-resolution mp4 and cover are picked.
        assert_eq!(session.media[0].url, "https://cdn/video-1080.mp4");
        assert_eq!(
            session.media[0].poster.as_deref(),
            Some("https://cdn/cover.jpg")
        );
        assert_eq!(
            session.media[0].duration,
            Some(13),
            "12.34 s → 13 (rounded up)"
        );
        assert_eq!(session.media[0].width, Some(1080));
        assert_eq!(session.media[0].height, Some(1920));

        assert_eq!(session.username.as_deref(), Some("efewissiex"));
        assert_eq!(session.full_name.as_deref(), Some("Efe ince"));
        assert!(session.is_verified);
        assert_eq!(
            session.caption.as_deref(),
            Some("Have you ever experienced this before?")
        );
        assert_eq!(session.likes, Some(2_000_000));
        assert_eq!(session.comments, Some(3_000));
        assert_eq!(session.views, Some(12_345_678));
        assert_eq!(session.taken_at, Some(1_784_937_600));
    }

    #[test]
    fn session_carousel_keeps_every_item() {
        let json: Value = serde_json::from_str(SESSION_CAROUSEL).unwrap();
        let session = parse_session_media(&json).expect("the carousel must be resolved");

        assert_eq!(
            session.media.len(),
            3,
            "the whole carousel goes into the gallery"
        );
        assert_eq!(session.media[0].kind, MediaKind::Image);
        assert_eq!(session.media[0].url, "https://cdn/a.jpg");
        assert_eq!(session.media[1].kind, MediaKind::Image);
        assert!(session.media[2].is_video());
        assert_eq!(session.media[2].url, "https://cdn/c.mp4");
        assert_eq!(
            session.media[2].poster.as_deref(),
            Some("https://cdn/c.jpg")
        );
        assert!(session.has_video());
        assert!(!session.is_reel, "a carousel post is not a reel");
    }

    #[test]
    fn session_media_replaces_cover_with_playable_video() {
        let session = parse_session_media(&serde_json::from_str(SESSION_REEL).unwrap()).unwrap();
        let post = build_post(
            &parsed("reel", "DbOKxSpolaP"),
            PostKind::Reel,
            Some(parse_embed(EMBED_REEL)),
            None,
            Some(session),
        );

        // The playable mp4 goes into the card instead of the cover image.
        assert_eq!(post.media.len(), 1);
        assert!(post.media[0].is_video(), "the reel must be carried as mp4");
        assert_eq!(post.media[0].url, "https://cdn/video-1080.mp4");
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://cdn/cover.jpg")
        );
        assert_eq!(post.extra_label.as_deref(), Some("Reel"));

        // API data enriches the card (embed metrics are replaced with exact values).
        assert_eq!(post.stats.likes, 2_000_000);
        assert_eq!(post.stats.replies, 3_000);
        assert_eq!(post.stats.views, Some(12_345_678));
        assert_eq!(post.created_at, Some(1_784_937_600));
        assert!(post.author.verified);
        // Without og:title/display name the API's `full_name` is used.
        assert_eq!(post.author.name, "Efe ince");
    }

    #[test]
    fn embed_page_is_parsed() {
        let embed = parse_embed(EMBED_PHOTO);
        assert_eq!(embed.media_type.as_deref(), Some("GraphImage"));
        assert_eq!(embed.username.as_deref(), Some("world_record_egg"));
        assert!(embed.verified, "the verified mark must be found");
        let avatar = embed.avatar.expect("the avatar must be found");
        assert!(avatar.starts_with("https://scontent.cdninstagram.com/avatar.jpg"));
        assert!(
            avatar.contains("&_nc_cat=110"),
            "HTML entities must be decoded: {avatar}"
        );
        assert_eq!(embed.likes, Some(60_279_326));
        assert_eq!(embed.comments, Some(3_771_804));
        assert_eq!(
            embed.image.as_deref(),
            Some("https://instagram.fesb6-1.fna.fbcdn.net/v/photo.jpg?stp=dst-jpg_e35&_nc_cat=104")
        );

        let caption = embed.caption.expect("the caption must be found");
        assert!(
            caption.contains("Let\u{2019}s set a world record together!"),
            "caption: {caption}"
        );
        assert!(
            caption.contains("#EggGang"),
            "the hashtag must be kept: {caption}"
        );
        assert!(
            !caption.contains("world_record_egg"),
            "the username must be removed: {caption}"
        );
        assert!(
            !caption.contains('<'),
            "HTML tags must be removed: {caption}"
        );
    }

    #[test]
    fn open_graph_helpers_are_parsed() {
        let desc = "975K likes, 16K comments - instagram on August 26, 2022: \"Gingerton\". ";
        assert_eq!(number_from(&OG_LIKES_REGEX, desc), Some(975_000));
        assert_eq!(number_from(&OG_COMMENTS_REGEX, desc), Some(16_000));
        assert_eq!(parse_ig_date(desc), parse_timestamp("2022-08-26T00:00:00Z"));
        assert_eq!(
            caption_from_og_description(desc).as_deref(),
            Some("Gingerton")
        );
        assert_eq!(
            display_name_from_title("Instagram on Instagram: \"...\"").as_deref(),
            Some("Instagram")
        );
        assert_eq!(
            display_name_from_title("Instagram"),
            None,
            "the site name alone does not count as a name"
        );
        assert_eq!(
            username_from_og_url("https://www.instagram.com/world_record_egg/p/BsOGulcndj-/")
                .as_deref(),
            Some("world_record_egg")
        );
    }

    #[test]
    fn build_post_merges_embed_and_open_graph() {
        let graph = opengraph::parse_open_graph(
            r#"<meta property="og:site_name" content="Instagram" />
               <meta property="og:title" content="Just An Egg &#x1f95a; on Instagram: &quot;Let&#x2019;s set a world record&quot;" />
               <meta property="og:url" content="https://www.instagram.com/world_record_egg/p/BsOGulcndj-/" />
               <meta property="og:image" content="https://scontent.cdninstagram.com/thumb.jpg" />
               <meta property="og:description" content="60M likes, 4M comments - world_record_egg on January 4, 2019: &quot;Let&#x2019;s set a world record&quot;. " />"#,
        );

        let post = build_post(
            &parsed("p", "BsOGulcndj-"),
            PostKind::Post,
            Some(parse_embed(EMBED_PHOTO)),
            Some(graph),
            None,
        );

        assert_eq!(post.platform, Platform::Instagram);
        assert_eq!(
            post.author.name, "Just An Egg \u{1f95a}",
            "display name from og:title"
        );
        assert_eq!(post.author.handle, "world_record_egg");
        assert!(post.author.verified);
        assert_eq!(
            post.author.profile_url.as_deref(),
            Some("https://www.instagram.com/world_record_egg/")
        );
        // Embed (exact) metrics override og's abbreviated values.
        assert_eq!(post.stats.likes, 60_279_326);
        assert_eq!(post.stats.replies, 3_771_804);
        assert_eq!(post.created_at, parse_timestamp("2019-01-04T00:00:00Z"));
        assert!(post.text.contains("world record together"));
        assert_eq!(post.media.len(), 1);
        assert!(post.media[0].is_image());
        assert_eq!(post.extra_label, None, "a photo post gets no label");
    }

    #[test]
    fn reel_post_is_labelled_as_video() {
        let post = build_post(
            &parsed("reel", "Chunk8-jurw"),
            PostKind::Reel,
            Some(parse_embed(EMBED_REEL)),
            None,
            None,
        );

        assert_eq!(post.author.handle, "instagram");
        assert_eq!(post.extra_label.as_deref(), Some("Reel"));
        assert_eq!(post.stats.likes, 975_000);
        assert_eq!(post.stats.replies, 16_000);
        assert_eq!(post.media.len(), 1);
        assert!(
            post.media[0].is_image(),
            "the video cover is carried as an image"
        );
    }

    #[test]
    fn open_graph_only_post_still_builds() {
        let graph = opengraph::parse_open_graph(
            r#"<meta property="og:title" content="Somebody on Instagram: &quot;Hello&quot;" />
               <meta property="og:url" content="https://www.instagram.com/somebody/reel/CDUMkliABpa/" />
               <meta property="og:image" content="https://cdn/photo.jpg" />
               <meta property="og:description" content="120 likes, 3 comments - somebody on March 2, 2023: &quot;Hello world&quot;. " />"#,
        );

        let post = build_post(
            &parsed("reel", "CDUMkliABpa"),
            PostKind::Reel,
            None,
            Some(graph),
            None,
        );

        assert_eq!(post.author.name, "Somebody");
        assert_eq!(post.author.handle, "somebody");
        assert_eq!(post.text, "Hello world");
        assert_eq!(post.stats.likes, 120);
        assert_eq!(post.stats.replies, 3);
        assert_eq!(post.extra_label.as_deref(), Some("Reel"));
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.created_at, parse_timestamp("2023-03-02T00:00:00Z"));
    }

    #[test]
    fn session_identity_fills_a_post_with_no_public_author() {
        let mut session =
            parse_session_media(&serde_json::from_str(SESSION_REEL).unwrap()).unwrap();
        session.avatar = Some("https://cdn/avatar.jpg".to_string());
        let post = build_post(
            &parsed("reel", "DbOKxSpolaP"),
            PostKind::Reel,
            None,
            None,
            Some(session),
        );
        // Without a public source the name does not get stuck on the "Instagram" placeholder.
        assert_eq!(post.author.name, "Efe ince");
        assert_eq!(post.author.handle, "efewissiex");
        assert_eq!(
            post.author.avatar.as_deref(),
            Some("https://cdn/avatar.jpg")
        );
        assert_eq!(
            post.author.profile_url.as_deref(),
            Some("https://www.instagram.com/efewissiex/")
        );
        assert!(post.author.verified);
        assert_eq!(post.text, "Have you ever experienced this before?");

        let empty = build_post(&parsed("p", "x"), PostKind::Post, None, None, None);
        assert_eq!(empty.author.name, "Instagram");
        assert!(empty.author.profile_url.is_none());
    }

    /// Live source test: Instagram's public endpoints must return real data.
    #[tokio::test]
    #[ignore = "requires live Instagram access; run explicitly"]
    async fn live_fetch_photo_and_reel() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();

        let photo = fetch(&client, &parsed("p", "BsOGulcndj-"), None)
            .await
            .expect("the Instagram photo post must be fetched");
        assert_eq!(photo.author.handle, "world_record_egg");
        assert!(photo.author.verified, "the verified mark must arrive");
        assert!(!photo.media.is_empty(), "the image must arrive");
        assert!(photo.stats.likes > 0, "the like count must arrive");

        let reel = fetch(&client, &parsed("reel", "Chunk8-jurw"), None)
            .await
            .expect("the Instagram reel post must be fetched");
        assert_eq!(reel.author.handle, "instagram");
        assert_eq!(reel.extra_label.as_deref(), Some("Reel"));
        assert!(!reel.media.is_empty(), "the video cover frame must arrive");
    }

    /// Live test: an **invalid** session cookie must not break the flow.
    ///
    /// Instagram rejects the cookie (redirects to the login page); the card must still be made from
    /// the public sources and must not claim a video (the cover frame stays).
    #[tokio::test]
    #[ignore = "requires live Instagram access; run explicitly"]
    async fn live_invalid_session_falls_back_to_cover() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap();

        let post = fetch(
            &client,
            &parsed("reel", "DbOKxSpolaP"),
            Some("gecersiz-cerez-degeri"),
        )
        .await
        .expect("a card must be made even with an invalid cookie");

        assert_eq!(post.author.handle, "efewissiex");
        assert_eq!(
            post.extra_label.as_deref(),
            Some("Reel"),
            "the reel label is kept"
        );
        assert!(!post.media.is_empty(), "the cover frame must arrive");
        assert!(
            post.media.iter().all(Media::is_image),
            "no video is claimed with an invalid cookie: {:?}",
            post.media
        );
    }

    /// Live test: with a **valid** session cookie the reel must arrive as **mp4**.
    ///
    /// Skipped without the `INSTAGRAM_SESSIONID` environment variable (CI has no secrets).
    #[tokio::test]
    #[ignore = "requires a private Instagram cookie and live access; run explicitly"]
    async fn live_session_reel_is_playable_when_cookie_is_set() {
        let sessionid =
            std::env::var("INSTAGRAM_SESSIONID").expect("live test requires INSTAGRAM_SESSIONID");
        assert!(
            !sessionid.trim().is_empty(),
            "live test requires a nonempty cookie"
        );

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();
        let post = fetch(
            &client,
            &parsed("reel", "DbOKxSpolaP"),
            Some(sessionid.trim()),
        )
        .await
        .expect("the reel must be fetched");

        let video = post
            .media
            .iter()
            .find(|media| media.is_video())
            .unwrap_or_else(|| panic!("the reel must arrive as mp4: {:?}", post.media));
        assert!(
            video.url.contains(".mp4"),
            "expected an mp4 link: {}",
            video.url
        );
        assert!(video.poster.is_some(), "the video must have a cover");
        assert_eq!(post.author.handle, "efewissiex");
        assert_eq!(post.extra_label.as_deref(), Some("Reel"));
    }
}
