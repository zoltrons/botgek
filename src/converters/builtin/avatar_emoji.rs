//! Emoji-sized avatar before the author name on an X card.
//!
//! Discord does not allow images in text; the only tiny way is to upload the avatar as an
//! **application emoji** of the bot and write `<:xav_…:id>`. The card does not wait for the upload:
//! [`start`] runs it in the background; if it is late the card goes out without the avatar and is
//! **not edited** for it, and the emoji is ready for the next share.
//!
//! Retention: the current avatar emojis of the [`PINNED`] most shared accounts are never deleted
//! (always ready, like the card icons); the others are removed oldest first when [`LIMIT`] is
//! reached. The share counter is in SQLite (`avatar_shares`) and survives restarts.
//!
//! Rate limit: one upload at a time; queued ones wait in the background for at most
//! [`UPLOAD_WAIT`]. On a Discord 429 serenity waits and retries, which slows only the emoji route,
//! not message sending.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use base64::Engine as _;
use serenity::all::{EmojiId, Http};
use tracing::{debug, warn};

use super::model::BuiltinPost;
use crate::converters::parser::Platform;

const PREFIX: &str = "xav_";
/// An application can have 2000 emojis; leave room for the card icons (`:verified:` etc.).
const LIMIT: usize = 1500;
/// Discord's size limit for an emoji image.
const MAX_BYTES: u64 = 256 * 1024;
/// Number of avatar emojis that are never deleted (the most shared accounts).
const PINNED: i64 = 100;
/// Longest wait for the upload queue in the background.
const UPLOAD_WAIT: Duration = Duration::from_secs(30);
/// Time before a failed avatar upload is tried again.
const FAILED_TTL: Duration = Duration::from_secs(600);

#[derive(Default)]
struct State {
    loaded: bool,
    /// Emoji name → id. Ids are snowflakes, so the smallest is the oldest.
    emojis: HashMap<String, EmojiId>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(Mutex::default);
static UPLOAD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
/// Names of avatars that failed: a permanent error (size, type, rejection) must not be retried for
/// every card.
static FAILED: LazyLock<moka::sync::Cache<String, ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(1024)
        .time_to_live(FAILED_TTL)
        .build()
});

/// Emoji name from an avatar address: the numeric id in `/profile_images/<id>/`. Every new avatar
/// gets a new id; size suffixes (`_normal`, `_200x200` …) share it. An address without an id does
/// not become an emoji (the card is drawn without an avatar).
fn emoji_name(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("/profile_images/")?;
    let (id, _) = rest.split_once('/')?;
    // A Discord emoji name has at most 32 characters: prefix 4, snowflake 19 digits.
    (!id.is_empty() && id.len() <= 28 && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("{PREFIX}{id}"))
}

/// The post's avatar address, if it can become an emoji.
fn avatar_url(post: &BuiltinPost) -> Option<&str> {
    post.author
        .avatar
        .as_deref()
        .filter(|url| emoji_name(url).is_some())
}

/// The cached avatar emoji (`<:name:id>`), or `None`. Makes no network request.
pub fn cached(url: &str) -> Option<String> {
    let name = emoji_name(url)?;
    let id = *STATE.lock().ok()?.emojis.get(&name)?;
    Some(format!("<:{name}:{id}>"))
}

/// Did the avatar upload fail permanently a short while ago?
fn failed(url: &str) -> bool {
    emoji_name(url).is_some_and(|name| FAILED.contains_key(&name))
}

/// Posts in the card's chain: the post, its quote and the nested quote.
pub(super) fn chain(post: &BuiltinPost) -> impl Iterator<Item = &BuiltinPost> {
    std::iter::successors(Some(post), |post| post.quote.as_deref()).take(3)
}

/// X avatars visible on the card: (lowercase account name, address). A hidden post hides itself and
/// the quotes below it.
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

/// Avatars that need an upload for this card: visible, not cached, no recent failure.
fn pending_urls(shown: &[(String, String)]) -> Vec<String> {
    let mut urls: Vec<String> = shown
        .iter()
        .map(|(_, url)| url.clone())
        .filter(|url| cached(url).is_none() && !failed(url))
        .collect();
    urls.dedup();
    urls
}

/// Runs the upload in its own task: the POST is not cut off when the wait ends (that could leave an
/// untracked emoji on Discord). The task ends once the emoji is cached; making room (deleting an
/// old emoji, ~300 ms) runs in another task that holds the permit, so the card does not wait for it
/// and uploads and deletions still happen one at a time.
fn spawn_upload(
    http: Arc<Http>,
    client: reqwest::Client,
    url: String,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Err(err) = upload(&http, &client, &url).await {
            warn!("Avatar emoji could not be uploaded ({url}): {err}");
            return;
        }
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(err) = evict_oldest(&http).await {
                warn!("Old avatar emoji could not be deleted: {err}");
            }
        });
    })
}

/// Counts the card's avatar shares and uploads missing emojis (post and quotes) one by one in the
/// background. Returns the upload task if there is anything to upload: the caller may hold the card
/// for a while, and the upload continues even if the task is dropped.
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
    // Writing the counter must not delay the upload.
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

/// Reads the existing avatar emojis at startup, so the first cards after a restart have avatars
/// too.
pub fn preload(http: Arc<Http>) {
    tokio::spawn(async move {
        if let Err(err) = load_existing(&http).await {
            warn!("Avatar emojis could not be read: {err}");
        }
    });
}

async fn upload(http: &Http, client: &reqwest::Client, url: &str) -> Result<(), String> {
    load_existing(http).await?;
    if cached(url).is_some() {
        return Ok(());
    }
    let name = emoji_name(url).ok_or("no profile image id in the avatar address")?;
    // Errors from here on concern the avatar itself: not retried for [`FAILED_TTL`]. List/delete
    // errors (a temporary Discord problem) are retried with the next card.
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
    debug!("Avatar emoji uploaded: {name}");
    insert(name, emoji.id);
    // Room is made after the new emoji is uploaded ([`spawn_upload`]), so a broken avatar never
    // costs a working emoji. Discord's limit (2000) is above [`LIMIT`].
    Ok(())
}

/// Downloads the avatar with the bot's shared, warm client: the connection to `pbs.twimg.com` is
/// open, which saves DNS + TCP + TLS (~100 ms). An untrusted address is never requested: only X's
/// HTTPS profile image CDN (`safe_http` opens a new connection per request and is not used here).
async fn download(client: &reqwest::Client, url: &str) -> Result<(Vec<u8>, String), String> {
    let parsed = url::Url::parse(url).map_err(|_| "invalid avatar address")?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("pbs.twimg.com")
        || !parsed.path().starts_with("/profile_images/")
    {
        return Err(format!("avatar address not allowed: {url}"));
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

/// Puts the avatar in a circle like X does: a PNG with transparent corners and a smoothed edge.
fn round_png(bytes: &[u8], mime: &str) -> Result<Vec<u8>, String> {
    let mut pixmap = match mime {
        "image/png" => tiny_skia::Pixmap::decode_png(bytes).map_err(|err| err.to_string())?,
        "image/jpeg" => decode_jpeg(bytes)?,
        other => return Err(format!("unsupported type {other}")),
    };
    let (width, height) = (pixmap.width() as f32, pixmap.height() as f32);
    let radius = width.min(height) / 2.0;
    let (cx, cy) = (width / 2.0, height / 2.0);
    let row = pixmap.width() as usize;
    for (index, pixel) in pixmap.pixels_mut().iter_mut().enumerate() {
        let x = (index % row) as f32 + 0.5 - cx;
        let y = (index / row) as f32 + 0.5 - cy;
        // One-pixel transition at the edge: 1 inside the circle, 0 outside.
        let coverage = (radius - x.hypot(y) + 0.5).clamp(0.0, 1.0);
        if coverage < 1.0 {
            let scale = |channel: u8| (f32::from(channel) * coverage).round() as u8;
            *pixel = tiny_skia::PremultipliedColorU8::from_rgba(
                scale(pixel.red()),
                scale(pixel.green()),
                scale(pixel.blue()),
                scale(pixel.alpha()),
            )
            .ok_or("pixel could not be scaled")?;
        }
    }
    pixmap.encode_png().map_err(|err| err.to_string())
}

/// Decodes a JPEG into an opaque `Pixmap`. Even a 256 KiB file can have huge dimensions: limited.
fn decode_jpeg(bytes: &[u8]) -> Result<tiny_skia::Pixmap, String> {
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder =
        zune_jpeg::JpegDecoder::new_with_options(std::io::Cursor::new(bytes), options);
    decoder.decode_headers().map_err(|err| format!("{err:?}"))?;
    let (width, height) = decoder.dimensions().ok_or("JPEG has no dimensions")?;
    if width > 1024 || height > 1024 {
        return Err(format!("avatar too large: {width}x{height}"));
    }
    let rgb = decoder.decode().map_err(|err| format!("{err:?}"))?;
    let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32).ok_or("empty JPEG")?;
    for (pixel, rgb) in pixmap.pixels_mut().iter_mut().zip(rgb.as_chunks::<3>().0) {
        let [red, green, blue] = *rgb;
        *pixel = tiny_skia::ColorU8::from_rgba(red, green, blue, 255).premultiply();
    }
    Ok(pixmap)
}

/// Puts an avatar into the cache without a network in tests.
#[cfg(test)]
pub(super) fn remember(url: &str, id: u64) {
    insert(
        emoji_name(url).expect("the test address has an id"),
        EmojiId::new(id),
    );
}

fn insert(name: String, id: EmojiId) {
    if let Ok(mut state) = STATE.lock() {
        state.emojis.insert(name, id);
    }
}

/// Reads the avatar emojis uploaded before the restart, once.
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

/// When the limit is reached, deletes the oldest avatar emoji that does not belong to a most shared
/// account.
///
/// Deletes for as long as the limit is exceeded: uploads come before deletions, so a failed
/// deletion leaves one emoji too many, which the loop clears on the next upload (otherwise the
/// excess would grow to Discord's limit of 2000 and stop uploads for good). Returns on the first
/// error.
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
        // 404: the emoji was deleted by hand in the Portal; drop the record, or every deletion
        // would get stuck on it.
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
        // Process-wide cache: this address belongs to this test only.
        let url = "https://pbs.twimg.com/profile_images/7/pending_test.jpg";
        let mut author = super::super::model::Author::new("Ad", "ad");
        author.avatar = Some(url.to_string());
        let mut post = BuiltinPost::new(Platform::Twitter, "https://x.com/ad/status/1", author);
        let missing = |post: &BuiltinPost| !pending_urls(&shown_avatars(post)).is_empty();
        assert!(missing(&post));
        assert_eq!(shown_avatars(&post)[0].0, "ad");
        post.sensitive = true;
        assert!(!missing(&post), "a hidden card uploads no avatar");
        post.sensitive = false;
        post.platform = Platform::Bluesky;
        assert!(!missing(&post), "X only");
        post.platform = Platform::Twitter;
        remember(url, 7);
        assert!(!missing(&post), "no upload if the emoji is ready");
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
            "the avatar of a hidden quote is not uploaded"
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
        assert_eq!(alpha(0, 0), 0, "the corner is transparent");
        assert_eq!(alpha(47, 47), 0, "the opposite corner is transparent");
        assert_eq!(alpha(24, 24), 255, "the center is opaque");
        assert!(
            alpha(24, 0) > 240,
            "the middle of the edge is inside the circle (smoothing margin)"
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
            assert!(err.contains("not allowed"), "{url}: {err}");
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
        // The emoji of the most shared account is not deleted even if it is the oldest.
        let pinned = HashSet::from(["xav_a".to_string()]);
        assert_eq!(
            oldest_entry(&emojis, &pinned),
            Some(("xav_c".to_string(), EmojiId::new(20)))
        );
    }
}
