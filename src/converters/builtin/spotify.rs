//! Spotify post data (preview fetching) and its modern (Components V2) card.
//!
//! Combines the approaches of two reference services:
//! - **Preview (fxspotify):** the `__NEXT_DATA__` JSON on the `open.spotify.com/embed/{kind}/{id}`
//!   page has the track name, artists, 30 s `audioPreview.url`, cover image and release date (no
//!   Spotify API key needed).
//! - **Modern embed (fixspotify):** the data are sent as a single Components V2 card: Spotify green
//!   `accent_color`, `Section` + `Thumbnail`, `Separator` and an `Action Row` with Spotify / Apple
//!   Music / YouTube Music links.
//!
//! `track`, `album`, `playlist`, `artist`, `episode` and `show` links are supported; `spotify.link`
//! short links are resolved in the native engine.

use crate::locale::Lang;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Value, json};

use super::components::{self, action_button, row, section, separator, text, thumbnail};
use super::render::{escape_markdown, format_count};
use super::{Author, BuiltinPost, CustomCard, MAX_BODY_BYTES, Media, MediaKind};
use crate::converters::parser::{ParsedPost, Platform};
use crate::utils::truncate_chars;

const SPOTIFY_OPEN: &str = "https://open.spotify.com";
const SPOTIFY_EMBED: &str = "https://open.spotify.com/embed";
/// Branch endpoint that resolves `spotify.link` short links (same as fixspotify).
const SPOTIFY_LINK: &str = "https://spotify.app.link";
/// Spotify's embed page expects a browser-like User-Agent.
const BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:134.0) Gecko/20100101 Firefox/134.0";
/// Spotify green (`0x1DB954`).
const SPOTIFY_GREEN: u32 = 0x1DB954;
/// Button logos: the bot's own (application) emojis, visible in every server. The card is cached
/// independently of sending, so they are constants rather than settings (like the Bluesky logo).
const SPOTIFY_EMOJI: (&str, &str) = ("spotify", "1563861508482666616");
const APPLE_MUSIC_EMOJI: (&str, &str) = ("applemusic", "1563861231931236452");
const YOUTUBE_MUSIC_EMOJI: (&str, &str) = ("youtubemusic", "1563862603413983365");
/// Timeout for external requests.
const TIMEOUT: Duration = Duration::from_secs(8);

// Components V2 component types (only those used here).

/// Tracks per page of the track list.
const TRACKS_PER_PAGE: usize = 10;
/// A track name longer than this is shortened with `…` (a list row stays on one line).
const MAX_TRACK_TITLE_CHARS: usize = 60;
/// Components V2 `id`s of the components updated in place on a page change: the handler replaces
/// only these and leaves the rest of the message (user note, sender, spoiler) alone.
const TRACK_LIST_COMPONENT_ID: u64 = 7301;
const PAGER_COMPONENT_ID: u64 = 7302;
/// `custom_id` prefix of the page buttons: `spotify:page:{kind}:{id}:{page}`.
pub const PAGE_CUSTOM_ID_PREFIX: &str = "spotify:page:";
/// Constant id of the page indicator (a disabled button).
const PAGE_INDICATOR_CUSTOM_ID: &str = "spotify:noop";

/// `open.spotify.com/(intl-xx/)?(kind)/id`, searched inside an address (redirect/HTML body).
static OPEN_URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)open\.spotify\.com/(?:intl-[a-z-]+/)?(track|album|playlist|artist|episode|show)/([a-zA-Z0-9]{16,40})")
        .expect("valid Spotify link regex")
});
/// Next.js data block of the embed page.
static NEXT_DATA_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<script id="__NEXT_DATA__" type="application/json">(.*?)</script>"#)
        .expect("valid __NEXT_DATA__ regex")
});
/// Canonical address of the page (`og:url`), the fallback when resolving a short link.
static OG_URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta\s+property="og:url"\s+content="([^"]+)""#).expect("valid og:url regex")
});

/// A resolved Spotify target.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    kind: String,
    id: String,
    open_url: String,
}

/// Fetches a Spotify post and turns it into a modern card.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let target = resolve_target(client, &parsed.original_url).await?;
    let entity = fetch_entity(client, &target).await?;

    let view = EntityView::from(&entity, &target.kind, lang);
    if view.title.is_none() {
        return Err(format!("Spotify title unreadable: {}", target.open_url));
    }

    let mut post = BuiltinPost::new(
        Platform::Spotify,
        target.open_url.clone(),
        Author::new("Spotify", ""),
    );
    post.title.clone_from(&view.title);
    post.text = view.subtitle.clone().unwrap_or_default();
    post.extra_label = Some("Spotify".to_string());
    // `||url||` is a per-message presentation choice, not source metadata.  Keeping the
    // fetched card plain is important because the post is cached and may be requested both
    // with and without a user spoiler.
    post.custom_card = Some(build_card(&view, &target.open_url, lang));
    if let Some(media) = preview_media(&view) {
        post.media.push(media);
    }
    Ok(post)
}

/// Downloads the `entity` tree of the embed page.
async fn fetch_entity(client: &reqwest::Client, target: &Target) -> Result<Value, String> {
    let embed_url = format!(
        "{SPOTIFY_EMBED}/{}/{}?utm_source=botgek",
        target.kind, target.id
    );
    let html = get_html(client, &embed_url).await?;

    let next = extract_next_data(&html)
        .ok_or_else(|| format!("Spotify data could not be parsed: {}", target.open_url))?;

    let page_props = next.get("props").and_then(|value| value.get("pageProps"));
    if let Some(status) = page_props
        .and_then(|props| props.get("status"))
        .and_then(Value::as_i64)
        && (status == 404 || status == 500)
    {
        return Err(format!("Spotify content not found: {}", target.open_url));
    }

    page_props
        .and_then(|props| props.get("state"))
        .and_then(|state| state.get("data"))
        .and_then(|data| data.get("entity"))
        .cloned()
        .ok_or_else(|| format!("No Spotify entity data: {}", target.open_url))
}

/// Reads the target from `original_url`, resolving a `spotify.link` short link.
async fn resolve_target(_client: &reqwest::Client, original_url: &str) -> Result<Target, String> {
    if let Some(target) = target_from_url(original_url) {
        return Ok(target);
    }

    // spotify.link/token is redirected to its target through spotify.app.link/token.
    let token = original_url
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim();
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("Unknown Spotify link format: {original_url}"));
    }

    let url = format!("{SPOTIFY_LINK}/{}", urlencoding::encode(token));
    // Short links are an untrusted redirect/HTML boundary. The shared safe HTTP path checks the
    // status code, follows a limited number of redirects by hand, verifies that every target is a
    // public HTTP endpoint and limits the body while streaming.
    let (resolved_url, body) = super::safe_http::preview(&url)
        .await
        .map_err(|e| format!("Spotify short link could not be resolved ({url}): {e}"))?;

    // 1) The address after redirects may already be open.spotify.com.
    if let Some(target) = target_from_url(&resolved_url) {
        return Ok(target);
    }
    // 2) Otherwise the canonical address (og:url) in the body.
    if let Some(og) = OG_URL_REGEX.captures(&body).and_then(|caps| caps.get(1))
        && let Some(target) = target_from_url(og.as_str())
    {
        return Ok(target);
    }
    // 3) Last resort: the first open.spotify.com link in the body.
    if let Some(target) = target_from_url(&body) {
        return Ok(target);
    }
    Err(format!(
        "Spotify short link target not found: {original_url}"
    ))
}

/// Extracts the Spotify target from address text (full URL, redirect address or HTML body).
fn target_from_url(candidate: &str) -> Option<Target> {
    let caps = OPEN_URL_REGEX.captures(candidate)?;
    let kind = caps.get(1)?.as_str().to_string();
    let id = caps.get(2)?.as_str().to_string();
    Some(Target {
        open_url: format!("{SPOTIFY_OPEN}/{kind}/{id}"),
        kind,
        id,
    })
}

/// Downloads an HTML page with browser-like headers; the body is limited to `MAX_BODY_BYTES`.
async fn get_html(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let response = client
        .get(url)
        .header("user-agent", BROWSER_USER_AGENT)
        .header(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .header("accept-language", "en-US,en;q=0.9")
        .timeout(TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Spotify page could not be fetched ({url}): {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Spotify page returned {} ({url})",
            response.status()
        ));
    }
    let body = crate::utils::read_limited_bytes(response, MAX_BODY_BYTES)
        .await
        .map_err(|e| format!("Spotify body unreadable ({url}): {e}"))?;
    String::from_utf8(body).map_err(|_| format!("Spotify response is not UTF-8 ({url})"))
}

/// Parses the `__NEXT_DATA__` JSON block of the embed page.
fn extract_next_data(html: &str) -> Option<Value> {
    let caps = NEXT_DATA_REGEX.captures(html)?;
    serde_json::from_str(caps.get(1)?.as_str()).ok()
}

/// Card-ready Spotify view data extracted from the `entity` tree.
#[derive(Debug, Default, PartialEq, Eq)]
struct EntityView {
    title: Option<String>,
    subtitle: Option<String>,
    /// Detail parts (e.g. `["3:21", "Released 2025-03-14"]`).
    details: Vec<String>,
    image: Option<String>,
    /// 30 s preview audio (`audioPreview.url`, MP3).
    preview: Option<String>,
    /// Album/playlist/podcast tracks (`trackList`; the embed has at most 100).
    tracks: Vec<TrackLine>,
}

/// One row of the track list.
#[derive(Debug, Default, PartialEq, Eq)]
struct TrackLine {
    title: String,
    subtitle: Option<String>,
    url: Option<String>,
    duration: Option<String>,
}

impl TrackLine {
    fn from(track: &Value) -> Option<Self> {
        let title = json_str(track, "title").or_else(|| json_str(track, "name"))?;
        // `spotify:track:ID` → `https://open.spotify.com/track/ID`
        let url = json_str(track, "uri").and_then(|uri| {
            let mut parts = uri.split(':');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("spotify"), Some(kind), Some(id))
                    if !kind.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) =>
                {
                    Some(format!("{SPOTIFY_OPEN}/{kind}/{id}"))
                }
                _ => None,
            }
        });
        Some(Self {
            title,
            subtitle: json_str(track, "subtitle"),
            url,
            duration: track
                .get("duration")
                .and_then(Value::as_u64)
                .map(format_duration_ms),
        })
    }
}

impl EntityView {
    fn from(entity: &Value, kind: &str, lang: Lang) -> Self {
        let title = json_str(entity, "name").or_else(|| json_str(entity, "title"));
        let image = best_image(entity);
        let preview = entity
            .get("audioPreview")
            .and_then(|preview| json_str(preview, "url"));
        let duration = entity
            .get("duration")
            .and_then(Value::as_u64)
            .map(format_duration_ms);

        let artists = artists_joined(entity);
        let subtitle = match kind {
            "artist" => genres_joined(entity).or(artists),
            "playlist" | "show" => json_str(entity, "subtitle")
                .or(artists)
                .or_else(|| json_str(entity, "description")),
            _ => artists.or_else(|| json_str(entity, "subtitle")),
        };

        let release = entity
            .get("releaseDate")
            .and_then(|release| json_str(release, "isoString"))
            .map(|iso| {
                let label = lang.pick("Çıkış", "Released");
                format!("{label} {}", iso.get(..10).unwrap_or(&iso))
            });

        let tracks: Vec<TrackLine> = entity
            .get("trackList")
            .and_then(Value::as_array)
            .map(|tracks| tracks.iter().filter_map(TrackLine::from).collect())
            .unwrap_or_default();
        let total_tracks = entity
            .get("trackList")
            .and_then(Value::as_array)
            .map(|tracks| tracks.len() as u64)
            .or_else(|| entity.get("trackCount").and_then(Value::as_u64));

        let mut details: Vec<String> = Vec::new();
        match kind {
            "artist" => {
                if let Some(followers) = entity.get("followers").and_then(Value::as_u64) {
                    let label = match followers {
                        1 => lang.pick("takipçi", "follower"),
                        _ => lang.pick("takipçi", "followers"),
                    };
                    details.push(format!("{} {label}", format_count(followers)));
                }
                if let Some(duration) = &duration {
                    details.push(duration.clone());
                }
            }
            "album" | "playlist" | "show" => {
                if let Some(total) = total_tracks {
                    let label = match (kind, total) {
                        ("show", 1) => lang.pick("parça", "episode"),
                        ("show", _) => lang.pick("parça", "episodes"),
                        (_, 1) => lang.pick("parça", "track"),
                        _ => lang.pick("parça", "tracks"),
                    };
                    details.push(format!("{total} {label}"));
                }
                if let Some(release) = release {
                    details.push(release);
                }
            }
            _ => {
                if let Some(duration) = &duration {
                    details.push(duration.clone());
                }
                if let Some(release) = release {
                    details.push(release);
                }
            }
        }

        Self {
            title,
            subtitle,
            details,
            image,
            preview,
            // No list for single-track kinds (track/episode).
            tracks: if matches!(kind, "track" | "episode") {
                Vec::new()
            } else {
                tracks
            },
        }
    }
}

/// Media to attach as a video when there are a preview and a cover: when sending, `spotify_video`
/// turns the MP3 and cover into one MP4 that plays in the card's gallery.
fn preview_media(view: &EntityView) -> Option<Media> {
    let preview = view
        .preview
        .as_deref()
        .filter(|url| url.starts_with("https://"))?;
    let cover = view
        .image
        .as_deref()
        .filter(|url| url.starts_with("https://"))?;
    Some(Media {
        alt: None,
        kind: MediaKind::Video,
        url: preview.to_string(),
        poster: Some(cover.to_string()),
        width: None,
        height: None,
        duration: None,
    })
}

/// Builds the Components V2 card body (section + divider + button row).
///
/// The card is built as **source data** and cached: `render::apply_visibility` applies the spoiler
/// per send, as the same post can appear in channels with and without spoilers.
///
/// Button row: Spotify (main) + Apple Music and YouTube Music searches. The 30 s preview is not on
/// the card but attached as a video produced when sending (see [`preview_media`]); the video
/// already shows the cover, so [`compact_video_components`] is used with it.
fn build_card(view: &EntityView, open_url: &str, lang: Lang) -> CustomCard {
    let title = escape_markdown(view.title.as_deref().unwrap_or("Spotify"));
    let subtitle_line = match view
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|sub| !sub.is_empty())
    {
        Some(sub) => format!("\n{}", escape_markdown(sub)),
        None => String::new(),
    };
    let header = format!("### [{title}]({open_url}){subtitle_line}");

    let mut lines = vec![header];
    if !view.details.is_empty() {
        lines.push(format!("-# {}", view.details.join(" · ")));
    }
    let head = match view.image.as_deref().filter(|url| url.starts_with("http")) {
        Some(image) => section(
            lines.into_iter().map(text).collect(),
            thumbnail(image, lang.pick("Spotify kapak görseli", "Spotify cover")),
        ),
        None => text(lines.join("\n")),
    };
    let mut components = vec![head];
    if let Some(target) = target_from_url(open_url)
        && let Some((list, pager)) = track_page(view, &target.kind, &target.id, 0)
    {
        components.push(separator(true, 1));
        components.push(list);
        components.extend(pager);
        let pages = view.tracks.len().div_ceil(TRACKS_PER_PAGE);
        if (3..=25).contains(&pages) {
            let options: Vec<_> = (0..pages).map(|n| {
                let first = n * TRACKS_PER_PAGE + 1;
                let last = ((n + 1) * TRACKS_PER_PAGE).min(view.tracks.len());
                json!({"label":format!("{} / {pages}  ·  {first}–{last}",n+1),"value":n.to_string()})
            }).collect();
            components.push(row(vec![json!({
                "type":components::STRING_SELECT,
                "custom_id":format!("{PAGE_CUSTOM_ID_PREFIX}{}:{}:jump",target.kind,target.id),
                "placeholder":lang.pick("Sayfaya git","Go to page"),"options":options
            })]));
        }
    }

    let mut menu = components::overflow_links(vec![
        ("Apple Music", &apple_music_search_url(view)),
        ("YouTube Music", &youtube_music_search_url(view)),
    ]);
    for (index, (name, id)) in [APPLE_MUSIC_EMOJI, YOUTUBE_MUSIC_EMOJI]
        .into_iter()
        .enumerate()
    {
        menu["groups"][0]["components"][index]["emoji"] = json!({"name":name,"id":id});
    }
    let button_row = row(vec![link_button("Spotify", open_url, SPOTIFY_EMOJI), menu]);
    let video_components =
        preview_media(view).map(|_| compact_video_components(view, open_url, button_row.clone()));
    components.push(separator(true, 1));
    components.push(button_row);

    CustomCard {
        embed: None,
        buttons: Vec::new(),
        components,
        accent_color: Some(SPOTIFY_GREEN),
        video_components,
    }
}

/// Compact layout used with a video: no thumbnail, title + artist on one line, details in small
/// print below; the video goes right below the title (added by V2) and the buttons last, without a
/// divider.
fn compact_video_components(view: &EntityView, open_url: &str, button_row: Value) -> Vec<Value> {
    let title = escape_markdown(view.title.as_deref().unwrap_or("Spotify"));
    let mut header = format!("**[{title}]({open_url})**");
    if let Some(subtitle) = view
        .subtitle
        .as_deref()
        .map(str::trim)
        .filter(|sub| !sub.is_empty())
    {
        header.push_str(&format!(" · {}", escape_markdown(subtitle)));
    }
    if !view.details.is_empty() {
        header.push_str(&format!("\n-# {}", view.details.join(" · ")));
    }
    vec![text(header), button_row]
}

/// Track list (text) of page `page`, plus page buttons if there is more than one. `None` without
/// tracks or for a page out of range.
fn track_page(
    view: &EntityView,
    kind: &str,
    id: &str,
    page: usize,
) -> Option<(Value, Option<Value>)> {
    let pages = view.tracks.len().div_ceil(TRACKS_PER_PAGE);
    if page >= pages {
        return None;
    }
    let start = page * TRACKS_PER_PAGE;
    // An album's tracks usually share the album's artist: do not repeat it.
    let owner = view.subtitle.as_deref().map(str::trim);
    let lines: Vec<String> = view
        .tracks
        .iter()
        .enumerate()
        .skip(start)
        .take(TRACKS_PER_PAGE)
        .map(|(index, track)| {
            let title = escape_markdown(&truncate_chars(&track.title, MAX_TRACK_TITLE_CHARS));
            let mut line = match &track.url {
                Some(url) => format!("`{:02}` [{title}]({url})", index + 1),
                None => format!("`{:02}` {title}", index + 1),
            };
            if let Some(artist) = track
                .subtitle
                .as_deref()
                .map(str::trim)
                .filter(|artist| !artist.is_empty() && Some(*artist) != owner)
            {
                line.push_str(&format!(" — {}", escape_markdown(artist)));
            }
            if let Some(duration) = &track.duration {
                line.push_str(&format!(" · {duration}"));
            }
            line
        })
        .collect();

    let list = json!({
        "type": components::TEXT_DISPLAY,
        "id": TRACK_LIST_COMPONENT_ID,
        "content": lines.join("\n"),
    });
    let pager = (pages > 1).then(|| {
        let target = |page: usize| format!("{PAGE_CUSTOM_ID_PREFIX}{kind}:{id}:{page}");
        json!({
            "type": components::ACTION_ROW,
            "id": PAGER_COMPONENT_ID,
            "components": [
                action_button("◀", target(page.saturating_sub(1)), page == 0),
                action_button(&format!("{}/{pages}", page + 1), PAGE_INDICATOR_CUSTOM_ID, true),
                action_button("▶", target(page + 1), page + 1 >= pages),
            ],
        })
    });
    Some((list, pager))
}

/// Page button click: reads target and page from the `custom_id`, fetches the track list again and
/// replaces only the list + page buttons in the message's component tree.
///
/// `components` are the message's current components (read from Discord). On a spoiler card the
/// list text stays a spoiler.
pub async fn turn_page(
    client: &reqwest::Client,
    custom_id: &str,
    components: &mut Value,
    lang: Lang,
) -> Result<(), String> {
    let (kind, id, page) = parse_page_custom_id(custom_id).ok_or("invalid page id")?;
    let target = Target {
        open_url: format!("{SPOTIFY_OPEN}/{kind}/{id}"),
        kind: kind.to_string(),
        id: id.to_string(),
    };
    let entity = fetch_entity(client, &target).await?;
    let view = EntityView::from(&entity, kind, lang);
    let (list, pager) = track_page(&view, kind, id, page).ok_or("no such page")?;
    let (budget, hidden) = super::v2::page_budget(components, TRACK_LIST_COMPONENT_ID)?;
    let mut list = list;
    if let Some(content) = list["content"].as_str() {
        let escaped = if hidden {
            content.replace("||", "|\u{200b}|")
        } else {
            content.to_owned()
        };
        list["content"] = json!(truncate_chars(&escaped, budget));
    }
    if replace_page_components(components, &list, pager.as_ref()) {
        Ok(())
    } else {
        Err("track list not found in the message".into())
    }
}

/// `spotify:page:{kind}:{id}:{page}` → (kind, id, page).
fn parse_page_custom_id(custom_id: &str) -> Option<(&str, &str, usize)> {
    let rest = custom_id.strip_prefix(PAGE_CUSTOM_ID_PREFIX)?;
    let mut parts = rest.split(':');
    let (kind, id, page) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || !matches!(kind, "album" | "playlist" | "show" | "artist")
        || id.is_empty()
        || id.len() > 40
        || !id.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return None;
    }
    let page: usize = page.parse().ok()?;
    (page < 100).then_some((kind, id, page))
}

/// Replaces the list and page row with matching `id`s in the component tree; `true` if the list was
/// found.
fn replace_page_components(tree: &mut Value, list: &Value, pager: Option<&Value>) -> bool {
    match tree {
        Value::Array(items) => {
            let mut found = false;
            for item in items {
                found |= replace_page_components(item, list, pager);
            }
            found
        }
        Value::Object(object) => {
            match object.get("id").and_then(Value::as_u64) {
                Some(TRACK_LIST_COMPONENT_ID) => {
                    let spoiler = object
                        .get("content")
                        .and_then(Value::as_str)
                        .is_some_and(|content| content.starts_with("||"));
                    let mut list = list.clone();
                    if spoiler && let Some(content) = list["content"].as_str() {
                        list["content"] =
                            json!(format!("||{}||", content.replace("||", "|\u{200b}|")));
                    }
                    *tree = list;
                    return true;
                }
                Some(PAGER_COMPONENT_ID) => {
                    if let Some(pager) = pager {
                        *tree = pager.clone();
                    }
                    return false;
                }
                _ => {}
            }
            object.values_mut().fold(false, |found, child| {
                replace_page_components(child, list, pager) | found
            })
        }
        _ => false,
    }
}

/// Search query for the card buttons (`Title Artist`).
fn search_query(view: &EntityView) -> String {
    let title = view.title.as_deref().unwrap_or("").trim();
    let artists = view.subtitle.as_deref().unwrap_or("").trim();
    format!("{title} {artists}").trim().to_string()
}

/// Encode whole characters only, including when a non-ASCII title fills the URL.
fn search_url(prefix: &str, view: &EntityView) -> String {
    let mut url = prefix.to_owned();
    for ch in search_query(view).chars() {
        let mut buf = [0; 4];
        let encoded = urlencoding::encode(ch.encode_utf8(&mut buf));
        if url.len() + encoded.len() > 512 {
            break;
        }
        url.push_str(&encoded);
    }
    url
}

fn apple_music_search_url(view: &EntityView) -> String {
    search_url("https://music.apple.com/search?term=", view)
}

fn youtube_music_search_url(view: &EntityView) -> String {
    search_url("https://music.youtube.com/search?q=", view)
}

/// Link button with a platform logo.
fn link_button(label: &str, url: &str, (name, id): (&str, &str)) -> Value {
    components::link_button(label, url, Some(json!({ "name": name, "id": id })))
}

/// Reads non-empty text from an object field.
fn json_str(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// Joins the artist names of the `artists` array with `, `.
fn artists_joined(entity: &Value) -> Option<String> {
    let artists = entity.get("artists").and_then(Value::as_array)?;
    let names: Vec<String> = artists
        .iter()
        .filter_map(|artist| artist.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Joins the `genres` array with `, ` (subtitle of an artist card).
fn genres_joined(entity: &Value) -> Option<String> {
    let genres = entity.get("genres").and_then(Value::as_array)?;
    let names: Vec<String> = genres
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// Picks the widest cover from `visualIdentity.image`.
fn best_image(entity: &Value) -> Option<String> {
    let images = entity
        .get("visualIdentity")
        .and_then(|identity| identity.get("image"))
        .and_then(Value::as_array)?;
    let mut best: Option<(u64, String)> = None;
    for image in images {
        if let Some(url) = image.get("url").and_then(Value::as_str) {
            let width = image.get("maxWidth").and_then(Value::as_u64).unwrap_or(0);
            let better = best.as_ref().is_none_or(|(w, _)| width > *w);
            if better {
                best = Some((width, url.to_string()));
            }
        }
    }
    best.map(|(_, url)| url)
}

/// Formats milliseconds as `m:ss`.
fn format_duration_ms(ms: u64) -> String {
    let total_seconds = ms / 1000;
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_url_variants_are_resolved() {
        for (input, kind, id) in [
            (
                "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
                "track",
                "4cOdK2wGLETKBW3PvgPWqT",
            ),
            (
                "https://open.spotify.com/intl-tr/album/1DFixLWuPkv3KT3TnV35m3?si=abc",
                "album",
                "1DFixLWuPkv3KT3TnV35m3",
            ),
            (
                "https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M",
                "playlist",
                "37i9dQZF1DXcBWIGoYBM5M",
            ),
        ] {
            let target = target_from_url(input).expect("the target must be resolved");
            assert_eq!(target.kind, kind);
            assert_eq!(target.id, id);
            assert_eq!(
                target.open_url,
                format!("https://open.spotify.com/{kind}/{id}")
            );
        }
    }

    #[tokio::test]
    async fn short_link_with_invalid_token_is_rejected_without_request() {
        let client = reqwest::Client::new();
        let error = resolve_target(&client, "https://spotify.link/not-a-valid-token!")
            .await
            .expect_err("an invalid short link must not make a network request");
        assert!(error.contains("Unknown Spotify link format"));
    }

    #[test]
    fn next_data_is_extracted_from_embed_html() {
        let html = r#"<html><body><script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"state":{"data":{"entity":{"name":"Song"}}}}}}</script></body></html>"#;
        let value = extract_next_data(html).expect("the JSON must parse");
        assert_eq!(
            value["props"]["pageProps"]["state"]["data"]["entity"]["name"],
            "Song"
        );
    }

    #[test]
    fn track_entity_builds_card_with_preview_button() {
        let entity = json!({
            "name": "Never Gonna Give You Up",
            "artists": [{ "name": "Rick Astley" }],
            "audioPreview": { "url": "https://p.scdn.co/mp3-preview/abc.mp3" },
            "duration": 213573,
            "releaseDate": { "isoString": "1987-11-12T00:00:00Z" },
            "visualIdentity": {
                "image": [
                    { "url": "https://i.scdn.co/image/small.jpg", "maxWidth": 64 },
                    { "url": "https://i.scdn.co/image/large.jpg", "maxWidth": 640 }
                ]
            }
        });

        let view = EntityView::from(&entity, "track", Lang::Tr);
        assert_eq!(view.title.as_deref(), Some("Never Gonna Give You Up"));
        assert_eq!(view.subtitle.as_deref(), Some("Rick Astley"));
        assert_eq!(
            view.image.as_deref(),
            Some("https://i.scdn.co/image/large.jpg")
        );
        assert_eq!(view.details, vec!["3:33", "Çıkış 1987-11-12"]);

        let compact = build_card(
            &view,
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            Lang::Tr,
        )
        .video_components
        .expect("compact video layout for a track with a preview");
        assert_eq!(
            compact.len(),
            2,
            "title + buttons (the video goes between them)"
        );
        assert_eq!(
            compact[0]["content"],
            "**[Never Gonna Give You Up](https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT)** \
             · Rick Astley\n-# 3:33 · Çıkış 1987-11-12"
        );
        assert!(
            !compact.iter().any(|c| c["type"] == components::SECTION),
            "no thumbnail"
        );
        assert_eq!(compact[1]["type"], components::ACTION_ROW);

        let media = preview_media(&view).expect("preview + cover → video media");
        assert_eq!(media.kind, MediaKind::Video);
        assert_eq!(media.url, "https://p.scdn.co/mp3-preview/abc.mp3");
        assert_eq!(
            media.poster.as_deref(),
            Some("https://i.scdn.co/image/large.jpg")
        );

        let card = build_card(
            &view,
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT",
            Lang::Tr,
        );
        assert_eq!(card.accent_color, Some(0x1DB954));
        assert_eq!(card.components.len(), 3);

        let section = &card.components[0];
        assert_eq!(section["type"], components::SECTION);
        assert_eq!(section["accessory"]["type"], components::THUMBNAIL);
        assert!(
            section["components"][0]["content"]
                .as_str()
                .unwrap()
                .contains("[Never Gonna Give You Up](https://open.spotify.com/track/")
        );

        // Button row: Spotify + Apple Music + YouTube Music (no preview button).
        let buttons = card.components[2]["components"].as_array().unwrap();
        assert_eq!(buttons.len(), 2);
        assert_eq!(buttons[1]["type"], components::OVERFLOW_MENU);
        let links = &buttons[1]["groups"][0]["components"];
        assert_eq!(links.as_array().unwrap().len(), 2);
        assert_eq!(
            buttons[0]["url"],
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        );
        let apple = links[0]["url"].as_str().unwrap();
        assert!(
            apple.starts_with("https://music.apple.com/search?term="),
            "apple: {apple}"
        );
        assert!(apple.contains("Never"));
        let youtube = links[1]["url"].as_str().unwrap();
        assert!(
            youtube.starts_with("https://music.youtube.com/search?q="),
            "youtube: {youtube}"
        );
        assert!(youtube.contains("Rick"));
        assert_eq!(buttons[0]["style"], 5);
        assert_eq!(links[0]["style"], 3);
        assert_eq!(links[1]["style"], 3);
        // Every button has the platform logo (the bot's application emoji) beside its label.
        assert_eq!(buttons[0]["emoji"]["id"], SPOTIFY_EMOJI.1);
        assert_eq!(links[0]["emoji"]["id"], APPLE_MUSIC_EMOJI.1);
        assert_eq!(links[1]["emoji"]["name"], "youtubemusic");
        assert_eq!(links[1]["label"], "YouTube Music");
    }

    #[test]
    fn search_links_fit_even_after_encoding() {
        let view = EntityView::from(&json!({"name":"ş🎧".repeat(100)}), "track", Lang::Tr);
        for url in [
            apple_music_search_url(&view),
            youtube_music_search_url(&view),
        ] {
            assert!((501..=512).contains(&url.len()));
            assert!(urlencoding::decode(&url).unwrap().contains("ş🎧"));
        }
    }

    #[test]
    fn entity_without_artists_or_preview_still_builds() {
        let entity = json!({ "name": "Discover", "visualIdentity": { "image": [] } });
        let view = EntityView::from(&entity, "playlist", Lang::Tr);
        assert_eq!(view.title.as_deref(), Some("Discover"));
        assert!(view.subtitle.is_none());
        assert!(
            preview_media(&view).is_none(),
            "without a preview there is no video"
        );
        assert!(
            build_card(&view, "https://open.spotify.com/playlist/x", Lang::Tr)
                .video_components
                .is_none()
        );

        let card = build_card(&view, "https://open.spotify.com/playlist/x", Lang::Tr);
        assert_eq!(card.components[0]["type"], components::TEXT_DISPLAY);
        assert_eq!(
            card.components[2]["components"].as_array().unwrap().len(),
            2
        );
        assert_eq!(card.components[2]["components"][0]["label"], "Spotify");
    }

    #[test]
    fn cached_spotify_card_stays_plain_for_per_send_spoilers() {
        let entity = json!({ "name": "Hidden track", "artists": [{ "name": "Someone" }] });
        let view = EntityView::from(&entity, "track", Lang::Tr);
        let card = build_card(&view, "https://open.spotify.com/track/x", Lang::Tr);
        assert!(
            !card.components[0]["content"]
                .as_str()
                .unwrap()
                .contains("||")
        );
    }

    fn playlist_entity(count: usize) -> Value {
        let tracks: Vec<Value> = (0..count)
            .map(|i| {
                json!({
                    "uri": format!("spotify:track:id{i:02}"),
                    "title": format!("Track [{i}]"),
                    "subtitle": if i % 2 == 0 { "Artist A" } else { "List Owner" },
                    "duration": 149_772,
                })
            })
            .collect();
        json!({ "name": "List", "subtitle": "List Owner", "trackList": tracks })
    }

    fn component_with_id(tree: &Value, id: u64) -> Option<&Value> {
        match tree {
            Value::Array(items) => items.iter().find_map(|item| component_with_id(item, id)),
            Value::Object(object) => {
                if object.get("id").and_then(Value::as_u64) == Some(id) {
                    return Some(tree);
                }
                object
                    .values()
                    .find_map(|child| component_with_id(child, id))
            }
            _ => None,
        }
    }

    #[test]
    fn playlist_card_lists_first_page_with_pager() {
        let view = EntityView::from(&playlist_entity(23), "playlist", Lang::Tr);
        assert_eq!(view.tracks.len(), 23);
        let card = build_card(
            &view,
            "https://open.spotify.com/playlist/0ej4YNptsYtdPEYN5y4bvc",
            Lang::Tr,
        );
        let components = Value::Array(card.components.clone());

        let list = component_with_id(&components, TRACK_LIST_COMPONENT_ID).expect("list");
        let content = list["content"].as_str().unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 10);
        assert_eq!(
            lines[0],
            "`01` [Track \\[0\\]](https://open.spotify.com/track/id00) — Artist A · 2:29"
        );
        // An artist equal to the list's owner is not repeated.
        assert_eq!(
            lines[1],
            "`02` [Track \\[1\\]](https://open.spotify.com/track/id01) · 2:29"
        );

        let pager = component_with_id(&components, PAGER_COMPONENT_ID).expect("page buttons");
        let buttons = pager["components"].as_array().unwrap();
        assert_eq!(
            buttons[0]["disabled"], true,
            "back is disabled on the first page"
        );
        assert_eq!(buttons[1]["label"], "1/3");
        assert_eq!(
            buttons[2]["custom_id"],
            "spotify:page:playlist:0ej4YNptsYtdPEYN5y4bvc:1"
        );
        assert_eq!(buttons[2]["disabled"], false);
        assert_eq!(card.components.len(), 7);
        let select = &card.components[4]["components"][0];
        assert_eq!(select["type"], components::STRING_SELECT);
        assert_eq!(select["options"][2]["label"], "3 / 3  ·  21–23");
        assert_eq!(select["options"][2]["value"], "2");
        assert_eq!(card.components[6]["components"][0]["label"], "Spotify");
    }

    #[test]
    fn short_lists_have_no_pager_and_tracks_have_no_list() {
        let view = EntityView::from(&playlist_entity(7), "album", Lang::Tr);
        let card = build_card(
            &view,
            "https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3",
            Lang::Tr,
        );
        let components = Value::Array(card.components);
        assert!(component_with_id(&components, TRACK_LIST_COMPONENT_ID).is_some());
        assert!(component_with_id(&components, PAGER_COMPONENT_ID).is_none());

        let view = EntityView::from(&playlist_entity(30), "track", Lang::Tr);
        assert!(view.tracks.is_empty());
    }

    #[test]
    fn last_page_disables_next_and_out_of_range_is_rejected() {
        let view = EntityView::from(&playlist_entity(23), "playlist", Lang::Tr);
        let (list, pager) = track_page(&view, "playlist", "abc", 2).expect("last page");
        let content = list["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), 3);
        assert!(content.starts_with("`21` "));
        let pager = pager.expect("page buttons");
        assert_eq!(pager["components"][1]["label"], "3/3");
        assert_eq!(pager["components"][2]["disabled"], true);
        assert!(track_page(&view, "playlist", "abc", 3).is_none());
    }

    #[test]
    fn page_custom_id_is_validated() {
        assert_eq!(
            parse_page_custom_id("spotify:page:playlist:0ej4YNptsYtdPEYN5y4bvc:3"),
            Some(("playlist", "0ej4YNptsYtdPEYN5y4bvc", 3))
        );
        for bad in [
            "spotify:page:track:abc:1",
            "spotify:page:playlist:a/b:1",
            "spotify:page:playlist:abc:x",
            "spotify:page:playlist:abc:1:2",
            "spotify:page:playlist:abc:100",
            "spotify:noop",
        ] {
            assert!(parse_page_custom_id(bad).is_none(), "{bad}");
        }
        let longest = format!("{PAGE_CUSTOM_ID_PREFIX}playlist:{}:99", "a".repeat(40));
        assert!(longest.len() <= 100, "Discord custom_id limit");
    }

    #[test]
    fn page_swap_touches_only_list_and_pager_and_keeps_spoiler() {
        let view = EntityView::from(&playlist_entity(23), "playlist", Lang::Tr);
        let card = build_card(
            &view,
            "https://open.spotify.com/playlist/0ej4YNptsYtdPEYN5y4bvc",
            Lang::Tr,
        );
        let mut children = card.components;
        // List text with the spoiler applied when sending.
        children[2]["content"] = json!(format!("||{}||", children[2]["content"].as_str().unwrap()));
        let mut message = json!([
            { "type": 10, "id": 1, "content": "user note" },
            { "type": 17, "id": 2, "components": children },
        ]);

        let (list, pager) = track_page(&view, "playlist", "abc", 1).unwrap();
        assert!(replace_page_components(&mut message, &list, pager.as_ref()));

        assert_eq!(message[0]["content"], "user note");
        let list = component_with_id(&message, TRACK_LIST_COMPONENT_ID).unwrap();
        let content = list["content"].as_str().unwrap();
        assert!(content.starts_with("||`11` "), "{content}");
        assert!(content.ends_with("||"));
        let pager = component_with_id(&message, PAGER_COMPONENT_ID).unwrap();
        assert_eq!(pager["components"][1]["label"], "2/3");
        assert_eq!(pager["components"][0]["disabled"], false);

        let mut without_list = json!([{ "type": 10, "content": "x" }]);
        assert!(!replace_page_components(
            &mut without_list,
            &list.clone(),
            None
        ));
    }

    #[test]
    fn english_card_has_no_turkish_labels() {
        let mut entity = playlist_entity(23);
        entity["releaseDate"] = json!({ "isoString": "2025-03-14T00:00:00Z" });
        entity["visualIdentity"] =
            json!({ "image": [{ "url": "https://i.scdn.co/image/a.jpg", "maxWidth": 640 }] });
        let view = EntityView::from(&entity, "album", Lang::En);
        assert_eq!(view.details, vec!["23 tracks", "Released 2025-03-14"]);
        let url = "https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3";
        let card = Value::Array(build_card(&view, url, Lang::En).components).to_string();
        assert!(card.contains("Spotify cover"), "{card}");
        for turkish in ["parça", "Çıkış", "kapak"] {
            assert!(!card.contains(turkish), "{turkish}: {card}");
        }
        let artist = EntityView::from(&json!({ "followers": 1_500 }), "artist", Lang::En);
        assert_eq!(artist.details, vec!["1.5K followers"]);
    }
}
