//! Native link conversion engine: the bot's only conversion path.
//!
//! Post data comes straight from the source (X via fxtwitter/vxtwitter, Reddit JSON, Bluesky XRPC,
//! TikTok page, Spotify, Pixiv, YouTube, Facebook ...); title, text, metrics, quote and media are
//! sent as a Components V2 card.

pub mod amazon;
pub mod animated_webp;
pub mod artstation;
pub(crate) mod avatar_emoji;
pub mod bluesky;
pub mod cache;
pub mod components;
mod coordination;
pub mod facebook;
pub mod hepsiburada;
pub mod instagram;
pub mod kick;
pub mod letterboxd;
pub mod media;
pub mod miniflux;
pub mod opengraph;
pub mod pager;
pub mod pixiv;
mod preview;
pub mod raw;
pub mod reddit;
mod reddit_gql;
pub mod reddit_video;
pub mod render;
mod safe_http;
pub mod shop;
pub mod spotify;
pub mod spotify_video;
pub mod steam;
mod steam_news;
pub mod steam_players;
pub mod tiktok;
pub mod translate;
mod transport;
pub mod trendyol;
pub mod tumblr;
pub mod twitch;
pub mod twitter;
pub mod v2;
mod webhook;
pub mod xbox;
pub mod youtube;

use std::time::Duration;

use serenity::all::{
    Channel, ChannelId, ChannelType, Context, Message, MessageFlags, MessageId, UserId, WebhookId,
};
use std::sync::LazyLock;
use tracing::{debug, error, info, warn};

use super::parser::{ParsedPost, Platform};
use crate::config::Config;
use crate::locale::Lang;
use crate::settings::{EmojiSettings, EngineSettings};
use crate::utils::mentions::build_selective_allowed_mentions;

/// Timeout for external requests, so a hanging request does not hold up the card.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
/// Target for the card to be **visible to the user**, measured from the start of the conversion
/// (data + media + send). A single request's network latency may exceed it; the point is that data
/// fetching does **not depend** on the slowest source.
pub const LATENCY_TARGET: Duration = Duration::from_millis(1_000);
/// Upper bound to wait when no source delivers the first data, so the card is not lost entirely.
///
/// Reached only when **all** sources are slow or failing (on X the vxTwitter fallback is late too).
/// Single requests are already limited by [`REQUEST_TIMEOUT`]; this budget keeps sequential chains
/// from growing to 6 seconds. When it runs out the original message stays.
pub const FETCH_FIRST_DATA_BUDGET: Duration = Duration::from_millis(3_000);
/// **Maximum** extra time for the impersonation webhook.
///
/// [`webhook_wait`] shortens the actual wait to the remaining budget: if the data phase used it up,
/// the webhook is not awaited at all and the card is sent as the bot.
const WEBHOOK_WARMUP_WAIT: Duration = Duration::from_millis(200);
/// Budget reserved for the Discord POST (~200-250 ms on a warm HTTP/2 connection).
const SEND_RESERVE: Duration = Duration::from_millis(250);

/// Waits for a webhook that is not ready, but only for the **remaining budget**.
///
/// Warmup runs in parallel with data fetching, so it is normally ready at send time; the limit only
/// keeps a slow channel from pushing the card past its 1 second target.
fn webhook_wait(prepare: Duration) -> Duration {
    LATENCY_TARGET
        .saturating_sub(prepare)
        .saturating_sub(SEND_RESERVE)
        .min(WEBHOOK_WARMUP_WAIT)
}

/// Longer timeout for video/image downloads (limit of a single request).
///
/// The **effective** limit is a time budget such as [`render::VIDEO_BUDGET`]: the card does not
/// wait for media, a download past its budget is cancelled and the media falls back to its remote
/// link.
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(12);
/// Maximum body size read for a single JSON/text response (2 MB).
pub const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// Descriptive User-Agent: services like fxtwitter ask applications to identify themselves. The
/// version is embedded at build time (see [`crate::version`]).
pub const USER_AGENT: &str = crate::version::USER_AGENT;
/// User-Agent for the Discord REST API in its official format (`DiscordBot ($url,
/// $versionNumber)`).
pub const DISCORD_USER_AGENT: &str = crate::version::DISCORD_USER_AGENT;

/// Platform key (`twitter`, `reddit` ...) used in settings and logs.
pub fn platform_key(platform: Platform) -> &'static str {
    match platform {
        Platform::Twitter => "twitter",
        Platform::TikTok => "tiktok",
        Platform::Instagram => "instagram",
        Platform::Reddit => "reddit",
        Platform::Bluesky => "bluesky",
        Platform::Spotify => "spotify",
        Platform::Twitch => "twitch",
        Platform::Kick => "kick",
        Platform::Xbox => "xbox",
        Platform::Pixiv => "pixiv",
        Platform::Tumblr => "tumblr",
        Platform::Facebook => "facebook",
        Platform::YouTube => "youtube",
        Platform::Letterboxd => "letterboxd",
        Platform::Miniflux => "miniflux",
        Platform::Amazon => "amazon",
        Platform::Trendyol => "trendyol",
        Platform::Hepsiburada => "hepsiburada",
        Platform::Steam => "steam",
        Platform::ArtStation => "artstation",
    }
}

use webhook::{
    NamedWebhook, WebhookPlan, WebhookResolution, WebhookTarget, channel_webhook, send_via_webhook,
    spawn_webhook_warmup, webhook_target,
};

mod model;
pub use model::{
    Author, BuiltinPost, CustomCard, LinkPreview, Media, MediaKind, Stats, Translation,
};

// HTTP helpers

/// Parses a JSON response directly into `T`. The body is limited to `MAX_BODY_BYTES`.
pub async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    let body = get_text(client, url).await?;
    serde_json::from_str(&body).map_err(|e| format!("JSON parsing failed ({url}): {e}"))
}

/// Proxy that turns shop pages that block the bot (Amazon, Trendyol, Hepsiburada) into Markdown.
const DATACAT: &str = "https://datacat.2g8nbyrb.workers.dev/";
/// When Datacat renders the page in a browser it takes a measured 6.5–10.6 s, more than
/// [`REQUEST_TIMEOUT`].
const DATACAT_TIMEOUT: Duration = Duration::from_secs(20);

/// Fetches the page as Markdown from the datacat proxy (`GET {DATACAT}{url}`) and parses it with
/// `read`. Asks for `x-render: off` first (server-rendered shop pages arrive in ~0.5–2 s without a
/// browser); if the page cannot be parsed that way, retries once with the browser-rendered version.
pub(super) async fn read_markdown<T>(
    client: &reqwest::Client,
    url: &str,
    read: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    let proxied = format!("{DATACAT}{url}");
    let fast = get_text_with_timeout(client, &proxied, DATACAT_TIMEOUT, &[("x-render", "off")]);
    if let Ok(read) = fast.await.and_then(|markdown| read(&markdown)) {
        return Ok(read);
    }
    read(&get_text_with_timeout(client, &proxied, DATACAT_TIMEOUT, &[]).await?)
}

/// Fetches a text response. Fails if `Content-Length` or the stream exceeds `MAX_BODY_BYTES`.
pub async fn get_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    get_text_with_timeout(client, url, REQUEST_TIMEOUT, &[]).await
}

async fn get_text_with_timeout(
    client: &reqwest::Client,
    url: &str,
    timeout: Duration,
    headers: &[(&str, &str)],
) -> Result<String, String> {
    use crate::telemetry::{HttpHost, InFlight};
    let host = HttpHost::classify(url);
    let request = InFlight::start(host);
    let mut builder = client
        .get(url)
        .header("user-agent", USER_AGENT)
        .header("accept", "application/json, text/html;q=0.8, */*;q=0.5")
        .timeout(timeout);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let response = match builder.send().await {
        Ok(response) => response,
        Err(error) => {
            request.error();
            return Err(format!("Request failed ({url}): {error}"));
        }
    };

    if !response.status().is_success() {
        request.error();
        warn!(
            host = ?host,
            status = response.status().as_u16(),
            "Upstream HTTP error"
        );
        return Err(format!(
            "Unexpected status code ({url}): {}",
            response.status()
        ));
    }
    let body = match read_limited_text(response, url).await {
        Ok(body) => body,
        Err(err) => {
            request.error();
            return Err(err);
        }
    };
    request.success(body.len());
    Ok(body)
}

/// Reads the response body up to [`MAX_BODY_BYTES`] and decodes it as UTF-8.
pub(super) async fn read_limited_text(
    response: reqwest::Response,
    url: &str,
) -> Result<String, String> {
    let bytes = crate::utils::read_limited_bytes(response, MAX_BODY_BYTES)
        .await
        .map_err(|e| format!("Response body could not be read ({url}): {e}"))?;
    String::from_utf8(bytes).map_err(|_| format!("Response is not UTF-8 ({url})"))
}

// Data fetching

fn post_cache_key(parsed: &ParsedPost, engine: &EngineSettings) -> String {
    // A manually chosen X fallback source (vx) returns different data than the main source: cached
    // separately.
    format!(
        "post:{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        parsed.original_url,
        if engine.x_alternative_source {
            "vx"
        } else {
            "fx"
        },
        engine.auto_translate,
        engine.translation_target,
        engine.translation_skip.join(","),
        engine.lang.code(),
        engine.show_quote,
        engine.max_video_mb,
        parsed.is_spoiler,
        engine.show_community_note,
        engine.show_metrics,
    )
}

/// Fetches the post data from the source for its platform. The **cache comes first**: a link shared
/// again within a short time needs no network request.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    engine: &EngineSettings,
    config: &Config,
) -> Result<std::sync::Arc<BuiltinPost>, String> {
    let key = post_cache_key(parsed, engine);

    let _single_flight = coordination::lock(key.clone()).await;

    if let Some(cached) = cache::get(&key) {
        crate::telemetry::CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        debug!("Post served from the cache: {}", parsed.original_url);
        return Ok(cached);
    }
    if let Some(reason) = cache::recent_failure(&key) {
        return Err(reason);
    }

    // X keeps incomplete results (missing translation / fallback data) out of the cache.
    let mut cacheable = true;
    let label = format!("{} {}", platform_key(parsed.platform), parsed.original_url);
    let post = crate::telemetry::trace(&label, async {
        match parsed.platform {
            Platform::Twitter => {
                let login = config.x_auth_token.as_deref();
                twitter::fetch(client, parsed, engine, login)
                    .await
                    .map(|fetched| {
                        cacheable = fetched.cacheable;
                        fetched.post
                    })
            }
            Platform::Bluesky => bluesky::fetch(client, parsed, engine.lang).await,
            Platform::Reddit => {
                reddit::fetch(client, parsed, &config.reddit_client_id, engine.lang).await
            }
            Platform::TikTok => tiktok::fetch(client, parsed, engine.lang).await,
            Platform::Instagram => {
                instagram::fetch(client, parsed, config.instagram_sessionid.as_deref()).await
            }
            Platform::Spotify => spotify::fetch(client, parsed, engine.lang).await,
            Platform::Twitch => twitch::fetch(client, parsed, engine.lang).await,
            Platform::Kick => kick::fetch(client, parsed, engine.lang).await,
            Platform::Xbox => xbox::fetch(client, parsed).await,
            Platform::Pixiv => pixiv::fetch(client, parsed, engine.lang).await,
            Platform::Tumblr => tumblr::fetch(client, parsed).await,
            Platform::Letterboxd => letterboxd::fetch(client, parsed, engine.lang).await,
            Platform::Miniflux => miniflux::fetch(parsed, engine.lang).await,
            Platform::Amazon => amazon::fetch(client, parsed, engine.lang).await,
            Platform::Trendyol => trendyol::fetch(client, parsed, engine.lang).await,
            Platform::Hepsiburada => hepsiburada::fetch(client, parsed, engine.lang).await,
            Platform::Steam => steam::fetch(client, parsed, engine.lang).await,
            Platform::ArtStation => artstation::fetch(client, parsed, engine.lang).await,
            Platform::Facebook => facebook::fetch(client, parsed).await,
            Platform::YouTube => youtube::fetch(client, parsed).await,
        }
    })
    .await;
    let post = match post {
        Ok(post) => post,
        Err(reason) => {
            cache::put_failure(key, reason.clone());
            return Err(reason);
        }
    };

    let post = std::sync::Arc::new(post);
    if cacheable {
        cache::put(key, post.clone());
    }
    Ok(post)
}

/// Extra data resolved after the card is sent: thread position (`🧵 2/4`), text of the replied-to X
/// post, an X translation that missed the first budget, and the title of a Reddit external link.
/// These requests (~1 s) are not on the card's critical path; `None` when there is nothing to add.
pub async fn enrich(
    client: &reqwest::Client,
    post: &BuiltinPost,
    engine: &EngineSettings,
) -> Option<BuiltinPost> {
    match post.platform {
        Platform::Twitter => twitter::enrich(client, post, engine).await,
        Platform::Bluesky => bluesky::enrich(client, post).await,
        Platform::Reddit => reddit::enrich(post).await,
        Platform::Steam => steam::enrich(client, post, engine.lang).await,
        _ => None,
    }
}

/// Does the post have data to complete after the card is sent?
fn wants_enrichment(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    match post.platform {
        Platform::Twitter => twitter::needs_enrichment(post, engine),
        Platform::Bluesky => post.thread_lookup,
        Platform::Reddit => reddit::needs_enrichment(post),
        Platform::Steam => steam::needs_enrichment(post),
        _ => false,
    }
}

// Shared text / time helpers

/// Removes the media short links (`t.co` / `pic.x.com`) that Twitter appends to the post text; the
/// embed does not need them.
pub fn strip_trailing_media_links(text: &str) -> String {
    let mut slice = text.trim();
    while let Some(last) = slice.split_whitespace().next_back() {
        let is_media_link = last.starts_with("https://t.co/")
            || last.starts_with("http://t.co/")
            || last.starts_with("https://pic.x.com/")
            || last.starts_with("https://twitter.com/i/")
            || last.starts_with("https://x.com/i/");
        if !is_media_link {
            break;
        }
        slice = slice[..slice.len().saturating_sub(last.len())].trim_end();
    }
    slice.to_string()
}

/// Converts ISO 8601 (`2024-05-06T12:34:56Z`) or the Twitter format (`Wed Oct 10 20:19:24 +0000
/// 2018`) to a unix timestamp.
pub fn parse_timestamp(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    // ISO 8601 (UTC, with offset, fractional seconds, or no offset, which means UTC)
    if let Ok(dt) =
        time::OffsetDateTime::parse(raw, &time::format_description::well_known::Iso8601::DEFAULT)
    {
        return Some(dt.unix_timestamp());
    }
    if let Ok(dt) =
        time::PrimitiveDateTime::parse(raw, &time::format_description::well_known::Iso8601::DEFAULT)
    {
        return Some(dt.assume_utc().unix_timestamp());
    }

    // Twitter format: "Wed Oct 10 20:19:24 +0000 2018"
    let mut parts = raw.split_whitespace();
    let _weekday = parts.next()?;
    let month_str = parts.next()?;
    let day_str = parts.next()?;
    let time_str = parts.next()?;
    let offset_str = parts.next()?;
    let year_str = parts.next_back().unwrap_or(offset_str);

    let month = time::Month::try_from(month_number(month_str)? as u8).ok()?;
    let day: u8 = day_str.parse().ok()?;
    let year: i32 = year_str.parse().ok()?;
    let date = time::Date::from_calendar_date(year, month, day).ok()?;

    let mut t = time_str.split(':');
    let hour: u8 = t.next()?.parse().ok()?;
    let minute: u8 = t.next()?.parse().ok()?;
    let second: u8 = t.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let clock = time::Time::from_hms(hour, minute, second).ok()?;

    let offset = parse_utc_offset(offset_str).unwrap_or(time::UtcOffset::UTC);
    Some(date.with_time(clock).assume_offset(offset).unix_timestamp())
}

/// Converts an offset such as `+0300` or `+03:00` to a `UtcOffset`.
fn parse_utc_offset(raw: &str) -> Option<time::UtcOffset> {
    let b = raw.as_bytes();
    let sign: i8 = match *b.first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let mut digits = [0u8; 4];
    let mut n = 0;
    for &ch in &b[1..] {
        if ch.is_ascii_digit() {
            digits[n] = ch - b'0';
            n += 1;
            if n == 4 {
                break;
            }
        }
    }
    if n < 4 {
        return None;
    }
    let hours = (digits[0] * 10 + digits[1]) as i8;
    let minutes = (digits[2] * 10 + digits[3]) as i8;
    time::UtcOffset::from_hms(sign * hours, sign * minutes, 0).ok()
}

/// Converts an English month name (short or full) to its number.
pub(super) fn month_number(name: &str) -> Option<i64> {
    let prefix = name.get(0..3)?.as_bytes();
    const MONTHS: [&[u8; 3]; 12] = [
        b"jan", b"feb", b"mar", b"apr", b"may", b"jun", b"jul", b"aug", b"sep", b"oct", b"nov",
        b"dec",
    ];
    MONTHS
        .iter()
        .position(|m| prefix.eq_ignore_ascii_case(*m))
        .map(|i| (i + 1) as i64)
}

/// Converts a civil date to a day count (1970-01-01 = 0, `time::Date`).
pub(super) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let Ok(year) = i32::try_from(year) else {
        return 0;
    };
    let Ok(month) = u8::try_from(month)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .ok_or(())
    else {
        return 0;
    };
    let Ok(day) = u8::try_from(day) else {
        return 0;
    };
    time::Date::from_calendar_date(year, month, day)
        .map_or(0, |d| d.midnight().assume_utc().unix_timestamp() / 86_400)
}

/// Returns the parsed address if `raw` is an `https` address without credentials whose host is one
/// of the `domains` roots or a subdomain of one.
///
/// The host is read with the same URL parser that makes the request. Splitting by hand on `://` and
/// `/` would see `.cdn.example` in `https://169.254.169.254\.cdn.example/a.mp4`, while the request
/// goes to `169.254.169.254` (the parser treats `\` as a path separator).
pub(super) fn https_url_on(raw: &str, domains: &[&str]) -> Option<url::Url> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    domains
        .iter()
        .any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        })
        .then_some(url)
}

/// Converts abbreviated counters such as `975K`, `1.5M`, `60,279,326`, `16.7k` to integers.
///
/// Commas and any whitespace (regular/no-break) are dropped as thousands separators. The result is
/// rounded:
/// `1.15K` is 1149.999… in floating point and would truncate to 1149.
pub(super) fn parse_compact_count(raw: &str) -> Option<u64> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| *ch != ',' && !ch.is_whitespace())
        .collect();
    let (digits, multiplier) = match cleaned.chars().last()? {
        'K' | 'k' => (&cleaned[..cleaned.len() - 1], 1_000.0),
        'M' | 'm' => (&cleaned[..cleaned.len() - 1], 1_000_000.0),
        'B' | 'b' => (&cleaned[..cleaned.len() - 1], 1_000_000_000.0),
        _ => (cleaned.as_str(), 1.0),
    };
    let value: f64 = digits.parse().ok()?;
    (value.is_finite() && value >= 0.0).then(|| (value * multiplier).round() as u64)
}

/// Decodes HTML entities (`&amp;`, `&#39;`, `&quot;` ...) to plain text in one pass
/// (`html-escape`).
pub fn unescape_html(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let decoded = html_escape::decode_html_entities(text);
    if decoded.contains('\u{00a0}') && !text.contains('\u{00a0}') {
        decoded.replace('\u{00a0}', " ")
    } else {
        decoded.into_owned()
    }
}

#[cfg(test)]
mod encoding_tests {
    use super::*;

    #[test]
    fn html_entities_are_decoded() {
        assert_eq!(unescape_html("a &amp; b"), "a & b");
        assert_eq!(unescape_html("O&#39;Brien"), "O'Brien");
        assert_eq!(unescape_html("B&#x27;lue"), "B'lue");
        assert_eq!(unescape_html("price &#8378; 10"), "price ₺ 10");
        assert_eq!(unescape_html("unclosed &#"), "unclosed &#");
    }

    #[test]
    fn html_entities_are_decoded_once_left_to_right() {
        assert_eq!(unescape_html("&amp;lt;b&amp;gt;"), "&lt;b&gt;");
        assert_eq!(unescape_html("&amp;#39;"), "&#39;");
        assert_eq!(
            unescape_html("&lt;a&gt; &quot;b&quot; &apos;c&#x27; d&nbsp;e"),
            "<a> \"b\" 'c' d e"
        );
        assert_eq!(unescape_html("&#X41;&#66;"), "AB");
        assert_eq!(
            unescape_html("AT&T &bilinmeyen; &#xZZ; &#55296; &#+65;"),
            "AT&T &bilinmeyen; &#xZZ; &#55296; &#+65;"
        );
        assert_eq!(unescape_html("çok &ğ; ünlü &amp"), "çok &ğ; ünlü &amp");
        assert_eq!(unescape_html("&&amp;;"), "&&;");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_media_links_are_removed() {
        assert_eq!(
            strip_trailing_media_links("Hello world https://t.co/abc123"),
            "Hello world"
        );
        assert_eq!(
            strip_trailing_media_links("Have a look https://pic.x.com/abc123  "),
            "Have a look"
        );
        // A real link on the same line is kept
        assert_eq!(
            strip_trailing_media_links("See this news https://example.com/news"),
            "See this news https://example.com/news"
        );
        assert_eq!(strip_trailing_media_links("   "), "");
    }

    #[test]
    fn timestamps_parse_in_both_formats() {
        assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_timestamp("2024-05-06T12:34:56Z"), Some(1714998896));
        assert_eq!(
            parse_timestamp("2024-05-06T15:34:56+03:00"),
            Some(1714998896)
        );
        assert_eq!(
            parse_timestamp("2024-05-06T15:34:56.789+03:00"),
            Some(1714998896)
        );
        assert_eq!(
            parse_timestamp("2024-05-06T07:34:56.1-05:00"),
            Some(1714998896)
        );
        assert_eq!(
            parse_timestamp("2024-05-06T12:34:56.000Z"),
            Some(1714998896)
        );
        assert_eq!(
            parse_timestamp("Wed Oct 10 20:19:24 +0000 2018"),
            Some(1539202764)
        );
        assert_eq!(
            parse_timestamp("Thu Mar 21 20:50:14 +0000 2019"),
            Some(1553201414)
        );
    }

    #[test]
    fn invalid_timestamps_are_rejected() {
        assert_eq!(parse_timestamp(""), None);
        assert_eq!(parse_timestamp("today"), None);
        assert_eq!(
            parse_timestamp("2024-13-99T99:99:99Z"),
            None,
            "an invalid calendar date must be rejected without panicking"
        );
    }

    /// Builds a snowflake `MessageId` for the given UNIX-millisecond instant ("fresh"/"old" test
    /// messages).
    fn snowflake_at(ms: i64) -> MessageId {
        MessageId::new(((ms - crate::utils::DISCORD_EPOCH_MS as i64) as u64) << 22)
    }

    #[test]
    fn delete_wait_only_delays_fresh_messages() {
        let now_ms = crate::utils::unix_millis() as i64;

        // Just-sent message: a positive wait to cover the ghost window, but no more than
        // DELETE_MIN_AGE.
        let wait = delete_wait(snowflake_at(now_ms)).expect("a fresh message must be delayed");
        assert!(
            wait > Duration::ZERO && wait <= DELETE_MIN_AGE,
            "wait {wait:?} is out of the expected range"
        );

        // Old message: no extra delay.
        assert!(delete_wait(snowflake_at(now_ms - 60_000)).is_none());
    }
}

// Message flow

/// Is the channel type a thread?
///
/// Forum posts arrive as `PublicThread`; announcement and private threads follow the same rule and
/// use the webhook of their parent channel.
pub(crate) fn is_thread_kind(kind: ChannelType) -> bool {
    matches!(
        kind,
        ChannelType::NewsThread | ChannelType::PublicThread | ChannelType::PrivateThread
    )
}

/// Returns the effective NSFW flag for the message channel.
///
/// Thread channels inherit the flag from their parent. Cache data is preferred, with at most
/// one REST request for the channel and one for a missing parent. DM channels and channels that
/// cannot be verified as belonging to the message guild return `None` (fail closed).
async fn resolve_channel_nsfw(ctx: &Context, msg: &Message) -> Option<bool> {
    let guild_id = msg.guild_id?;
    let channel_id = msg.channel_id;

    let cached = ctx.cache.guild(guild_id).and_then(|guild| {
        guild
            .channels
            .get(&channel_id)
            .or_else(|| guild.threads.iter().find(|thread| thread.id == channel_id))
            .cloned()
            .filter(|channel| channel.guild_id == guild_id)
    });

    let channel = match cached {
        Some(channel) => channel,
        None => match ctx.http.get_channel(channel_id).await.ok()? {
            Channel::Guild(channel) if channel.guild_id == guild_id => channel,
            _ => return None,
        },
    };

    let Some(parent_id) = channel.parent_id.filter(|_| is_thread_kind(channel.kind)) else {
        return Some(channel.nsfw);
    };

    if let Some(parent) = ctx
        .cache
        .guild(guild_id)
        .and_then(|guild| guild.channels.get(&parent_id).cloned())
    {
        return Some(parent.nsfw);
    }

    match ctx.http.get_channel(parent_id).await.ok()? {
        Channel::Guild(parent) if parent.guild_id == guild_id => Some(parent.nsfw),
        _ => None,
    }
}

/// Display name and avatar of the user who shared the message (webhook impersonation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Impersonation {
    pub username: String,
    pub avatar_url: Option<String>,
}

impl Impersonation {
    /// Picks the name (server nickname → global display name → username) and the avatar (server
    /// avatar → global avatar).
    pub fn from_message(msg: &Message) -> Self {
        let author = &msg.author;
        let raw_name = msg
            .member
            .as_ref()
            .and_then(|member| member.nick.clone())
            .filter(|nick| !nick.trim().is_empty())
            .or_else(|| {
                author
                    .global_name
                    .clone()
                    .filter(|name| !name.trim().is_empty())
            })
            .unwrap_or_else(|| author.name.clone());

        let avatar = msg
            .guild_id
            .zip(msg.member.as_ref().and_then(|member| member.avatar.as_ref()))
            .map(|(guild_id, hash)| {
                let extension = if hash.is_animated() { "gif" } else { "png" };
                format!(
                    "https://cdn.discordapp.com/guilds/{guild_id}/users/{}/avatars/{hash}.{extension}",
                    author.id
                )
            })
            .or_else(|| author.avatar_url())
            // Webhook avatars accept png/webp reliably: turn a webp link into png.
            .map(|url| url.replace(".webp", ".png"));

        Self {
            username: sanitize_webhook_name(&raw_name),
            avatar_url: avatar,
        }
    }
}

/// Makes a webhook name valid for Discord: strips `@`, neutralizes forbidden words, shortens to 80
/// characters.
pub fn sanitize_webhook_name(name: &str) -> String {
    let mut cleaned: String = name
        .chars()
        .filter(|&c| c != '@' && c != '#' && c != ':' && c != '`')
        .collect();
    let trimmed = cleaned.trim();

    let lower = trimmed.to_ascii_lowercase();
    if lower == "everyone" || lower == "here" || trimmed.is_empty() {
        return "Botgek".to_string();
    }

    cleaned = replace_case_insensitive(trimmed, "discord", "d!scord");
    cleaned = replace_case_insensitive(&cleaned, "clyde", "c!yde");

    let cleaned: String = cleaned.trim().chars().take(80).collect();
    if cleaned.trim().is_empty() {
        "Botgek".to_string()
    } else {
        cleaned
    }
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let needle_lower = needle.to_ascii_lowercase();
    let mut result = String::with_capacity(haystack.len());
    let mut last_end = 0;
    let haystack_lower = haystack.to_ascii_lowercase();

    for (start, _) in haystack_lower.match_indices(&needle_lower) {
        result.push_str(&haystack[last_end..start]);
        let matched = &haystack[start..start + needle.len()];
        if matched.chars().next().is_some_and(char::is_uppercase) {
            let mut rep_chars = replacement.chars();
            if let Some(first) = rep_chars.next() {
                result.extend(first.to_uppercase());
                result.extend(rep_chars);
            } else {
                result.push_str(replacement);
            }
        } else {
            result.push_str(replacement);
        }
        last_end = start + needle.len();
    }
    result.push_str(&haystack[last_end..]);
    result
}

/// **Persists** the original author of an impersonated message (SQLite).
///
/// Used for the Apps → Sil permission, the "replies to cards do not trigger the AI" rule and the
/// flag emoji translation. It survives restarts, crashes and updates.
pub async fn remember_author(
    message_id: MessageId,
    channel_id: ChannelId,
    author: UserId,
    source_url: String,
) {
    crate::store::blocking(move || {
        crate::store::remember_card(message_id, channel_id, author, &source_url);
    })
    .await;
}

/// Stores the card with its source message, so it can be found when the source is edited or deleted
/// (see `converters::tracking`).
pub async fn remember_card_for_source(
    message_id: MessageId,
    channel_id: ChannelId,
    author: UserId,
    source_id: MessageId,
    source_url: String,
) {
    crate::store::blocking(move || {
        crate::store::remember_card_for_source(
            message_id,
            channel_id,
            author,
            source_id,
            &source_url,
        );
    })
    .await;
}

/// Deletes the card record (when the card is deleted from Discord).
pub async fn forget_author(message_id: MessageId) {
    crate::store::blocking(move || crate::store::forget_card(message_id)).await;
}

/// Original author of an impersonated message (decides the Apps → Sil permission).
pub async fn original_author(message_id: MessageId) -> Option<UserId> {
    crate::store::blocking(move || crate::store::card_author(message_id)).await
}

/// Is this message a card made by Botgek? (native embed → does not trigger the AI)
pub async fn is_native_message(message_id: MessageId) -> bool {
    crate::store::blocking(move || crate::store::is_card(message_id)).await
}

/// Is this message Botgek output (card, embed, feed entry, command response)?
///
/// Replies to bot output do **not** trigger the AI chat; this is the only place for that rule. The
/// only chat message of the bot is a plain-text AI reply, so any bot message without text
/// (Components V2 card, classic embed, attachment), any command response and any message with
/// components is output. New message types sent as the bot are thus covered without registration.
/// Cards sent through the impersonation webhook are not authored by the bot; the persistent card
/// record (SQLite) identifies them. An unregistered webhook message is not output: other
/// integrations must not silence the AI.
pub async fn is_bot_output(msg: &Message, bot_id: UserId) -> bool {
    if msg.webhook_id.is_none() && msg.author.id != bot_id {
        return false;
    }
    (msg.webhook_id.is_none() && bot_output_shape(msg)) || is_native_message(msg.id).await
}

/// Start of the message that mentions a sharer when somebody replies to their card.
pub const REPLY_NOTICE: &str = "-# ↪ ";

/// Structure showing that a message of the bot is not chat (needs no record). Discord forbids the
/// text field on a Components V2 card, so the empty-text check covers it too.
fn bot_output_shape(msg: &Message) -> bool {
    msg.content.trim().is_empty()
        || msg.content.starts_with(REPLY_NOTICE)
        || msg.interaction_metadata.is_some()
        || !msg.components.is_empty()
}

// Sending

/// Should impersonation (webhook) be used?
///
/// Webhook messages **cannot be replies**. If the user posted the link as a reply and
/// `impersonate_skip_replies` is on, the message is sent as the bot to keep the reply reference.
fn should_impersonate(engine: &EngineSettings, is_reply: bool) -> bool {
    engine.impersonate_user && !(is_reply && engine.impersonate_skip_replies)
}

/// Reply reference: the bot replies to the **same message** the user replied to. With
/// `fail_if_not_exists: false` the message is sent even if the referenced one was deleted.
fn reply_reference(msg: &Message) -> Option<serde_json::Value> {
    let reference = msg.message_reference.as_ref()?;
    let message_id = reference.message_id?;

    let mut value = serde_json::json!({
        "message_id": message_id.to_string(),
        "channel_id": reference.channel_id.to_string(),
        "fail_if_not_exists": false,
    });
    if let Some(guild_id) = reference.guild_id {
        value["guild_id"] = serde_json::json!(guild_id.to_string());
    }

    Some(value)
}

/// The sender's client draws a message locally right away (with a `nonce`) and confirms it when the
/// server copy arrives. If the message is deleted within that window, the delete event matches
/// nothing and the message stays on the sender's screen as a "ghost" (known client behavior,
/// discord-api-docs
/// #850).
/// Deletion is therefore delayed until the message reaches this age.
const DELETE_MIN_AGE: Duration = Duration::from_millis(1200);

/// Deletes the original message; returns `false` if it cannot (e.g. no Manage Messages permission).
///
/// Waits until the message is at least [`DELETE_MIN_AGE`] old, which prevents "ghost messages" on
/// the sender's client. No extra delay if the conversion already took longer.
async fn delete_user_message(ctx: &Context, msg: &Message) -> bool {
    if let Some(wait) = delete_wait(msg.id) {
        tokio::time::sleep(wait).await;
    }
    if super::change(msg.id) != super::Change::None {
        return false;
    }
    let Ok(current) = msg.channel_id.message(&ctx.http, msg.id).await else {
        return false;
    };
    if !unchanged_source(msg, &current) || super::change(msg.id) != super::Change::None {
        return false;
    }
    match msg.delete(&ctx.http).await {
        Ok(()) => true,
        Err(err) => {
            debug!("Original message could not be deleted (it may already be gone): {err:?}");
            false
        }
    }
}

/// Remaining wait to clear the "ghost window"; `None` if the message is old enough. The age comes
/// from the creation time in the message id (snowflake), which has millisecond precision and does
/// not depend on `Timestamp`'s chrono/time backend.
fn delete_wait(id: MessageId) -> Option<Duration> {
    let now_ms = crate::utils::unix_millis() as i64;
    let created_ms = (id.get() >> 22) as i64 + crate::utils::DISCORD_EPOCH_MS as i64;
    // Even if clock skew makes `age_ms < 0`, the wait never exceeds `DELETE_MIN_AGE`.
    let age_ms = (now_ms - created_ms).max(0);
    let min_ms = DELETE_MIN_AGE.as_millis() as i64;
    if age_ms < min_ms {
        Some(Duration::from_millis((min_ms - age_ms) as u64))
    } else {
        None
    }
}

/// Card delivery through the interaction response.
///
/// In DMs/group DMs the bot is not a channel member and cannot send a normal message; user-install
/// interactions can only respond through the interaction token.
#[derive(Debug, Clone)]
pub struct InteractionDelivery {
    pub application_id: u64,
    pub token: String,
    /// File limit Discord reported for this interaction (`attachment_size_limit`).
    pub file_limit: u64,
    /// The card goes to the channel first; the response is used only if the channel returns 403
    /// (the bot cannot see it, e.g. a private thread it was removed from). The response was
    /// deferred as ephemeral, so only the user of the command sees a card delivered this way.
    pub fallback_only: bool,
}

/// Per-file limit of the card. Falls back to the default if the server is not cached: an optimistic
/// guess would make Discord reject the attachment and with it the whole card.
fn upload_limit(ctx: &Context, msg: &Message, delivery: Option<&InteractionDelivery>) -> u64 {
    if let Some(delivery) = delivery {
        return delivery.file_limit;
    }
    msg.guild_id
        .and_then(|guild| ctx.cache.guild(guild))
        .map_or(media::DISCORD_FILE_LIMIT, |guild| {
            media::guild_file_limit(guild.premium_tier)
        })
}

/// Result of a native conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleResult {
    /// The card was sent; `in_interaction`: the card is the interaction response itself.
    Sent {
        message_id: MessageId,
        in_interaction: bool,
    },
    /// The source could not be resolved or Discord definitely rejected the request; the original
    /// message stays.
    Failed,
    /// No native capacity left; no card was made for this request.
    Busy,
    /// Send outcome unknown (network error / POST without a response). Not retried: it could create
    /// a duplicate message.
    Ambiguous,
}

/// Logs the duration of the data and media phases; a phase that eats into the send budget shows as
/// a warning.
fn log_prepare_timing(fetched: Duration, media_done: Duration, url: &str) {
    debug!(
        "Preparation: data {} ms, media {} ms ({})",
        fetched.as_millis(),
        media_done.checked_sub(fetched).unwrap().as_millis(),
        url
    );

    // The data phase must not use the budget reserved for sending. If it does, the log should show
    // why: a slow source or a wait for media?
    if media_done > LATENCY_TARGET.checked_sub(SEND_RESERVE).unwrap() {
        warn!(
            "Data phase took {} ms (data {} ms, media {} ms; {} ms left for sending): {}",
            media_done.as_millis(),
            fetched.as_millis(),
            media_done.checked_sub(fetched).unwrap().as_millis(),
            LATENCY_TARGET.saturating_sub(media_done).as_millis(),
            url
        );
    }
}

/// Resolves the media; a missing X avatar emoji starts uploading in the background (returns its
/// task).
async fn resolve_card_media(
    ctx: &Context,
    client: &reqwest::Client,
    post: &BuiltinPost,
    plan: &render::MediaPlan,
    options: &render::RenderOptions,
) -> (render::ResolvedMedia, Option<tokio::task::JoinHandle<()>>) {
    let avatar = avatar_emoji::start(ctx.http.clone(), client, post);
    (
        render::resolve_media(client, post, plan, options).await,
        avatar,
    )
}

/// Maximum time after the start of the card to wait for a missing avatar emoji. Measured (home
/// server, 2026-12): emoji upload ~470 ms (download ~50 + Discord ~420), data p50 ~330 ms; with
/// this limit ~83% of first shares get the avatar, total p50 ~1.45 s.
const AVATAR_DEADLINE: Duration = Duration::from_millis(1_000);

/// An avatar that makes it in time goes into the card. Otherwise the card is not edited; the upload
/// continues in the background and the emoji is ready for the next share.
async fn wait_avatar(upload: Option<tokio::task::JoinHandle<()>>, started: std::time::Instant) {
    let Some(upload) = upload else {
        return;
    };
    let waited = std::time::Instant::now();
    let deadline = tokio::time::Instant::from_std(started + AVATAR_DEADLINE);
    let _ = tokio::time::timeout_at(deadline, upload).await;
    crate::telemetry::record_phase(crate::telemetry::Phase::AvatarWait, waited.elapsed());
}

/// Native card flow. On `Failed` the original message is left as is.
pub async fn handle(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    parsed: &ParsedPost,
    config: &Config,
    engine: &EngineSettings,
    delivery: Option<&InteractionDelivery>,
) -> HandleResult {
    // Timing: conversion latency is logged as data / media / send.
    static SLOTS: LazyLock<tokio::sync::Semaphore> =
        LazyLock::new(|| tokio::sync::Semaphore::new(16));
    let Ok(_slot) = SLOTS.try_acquire() else {
        crate::telemetry::OVERLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        warn!("Native conversion capacity reached; original message preserved");
        return HandleResult::Busy;
    };
    let started = std::time::Instant::now();
    // Records the total duration on early returns too (the guard drops at the end of the scope).
    let _total = crate::telemetry::PhaseTimer::new(crate::telemetry::Phase::Total);

    // The impersonation (webhook) identity is resolved **in parallel with fetching**: both are
    // network calls.
    // A card that is the interaction response itself never goes through a webhook.
    let identity = (!msg.author.bot
        && delivery.is_none_or(|delivery| delivery.fallback_only)
        && should_impersonate(engine, msg.message_reference.is_some()))
    .then(|| Impersonation::from_message(msg));
    let webhook_warmup = identity
        .as_ref()
        .map(|_| spawn_webhook_warmup(ctx, client, config, msg));

    // The original message is **not deleted** here but in `finish()`, after the card is sent.
    // Deleting earlier leaves a "ghost message" on the sender's client (see
    // [`delete_user_message`]).
    let fetch_started = std::time::Instant::now();
    // The channel's NSFW state (1-2 REST calls on a cold cache) is resolved in parallel with
    // fetching.
    let (post, channel_nsfw) = tokio::join!(
        fetch(client, parsed, engine, config),
        resolve_channel_nsfw(ctx, msg)
    );
    let source = match post {
        Ok(post) => post,
        Err(err) => {
            crate::telemetry::record_phase(crate::telemetry::Phase::Fetch, fetch_started.elapsed());
            warn!(
                "Native embed data could not be fetched ({}): {}",
                parsed.original_url, err
            );
            crate::telemetry::record(platform_key(parsed.platform), false, started.elapsed());
            return HandleResult::Failed;
        }
    };
    crate::telemetry::record_phase(crate::telemetry::Phase::Fetch, fetch_started.elapsed());
    let fetched = started.elapsed();

    // Source/channel visibility is resolved per send. Never modify the cached Arc: the same
    // source post may be rendered in both NSFW and non-NSFW channels.
    let render_started = std::time::Instant::now();
    let post = render::apply_visibility(
        &source,
        parsed.is_spoiler,
        engine.sensitive_mode,
        channel_nsfw,
    );

    let platform = platform_key(parsed.platform);
    let mut options = render::RenderOptions::from_engine(engine, platform);
    options.file_limit = upload_limit(ctx, msg, delivery);
    debug!(
        "Card: V2 (single mode: direct; video download: {}) — {}",
        options.video_requires_download, parsed.original_url
    );
    let plan = render::plan_media(&post, &options);
    crate::telemetry::record_phase(crate::telemetry::Phase::Render, render_started.elapsed());
    let media_started = std::time::Instant::now();
    let (resolved, avatar) = resolve_card_media(ctx, client, &post, &plan, &options).await;
    crate::telemetry::record_phase(crate::telemetry::Phase::Media, media_started.elapsed());
    let media_done = started.elapsed();

    log_prepare_timing(fetched, media_done, &parsed.original_url);

    // Webhook resolution started in parallel with fetching. If it is still running, wait only for
    // the **remaining budget**; after that the card is sent as the bot.
    let webhook_wait = webhook_wait(media_done);
    // Awaited after the webhook budget is computed: the impersonation identity is prepared in the
    // meantime.
    wait_avatar(avatar, started).await;

    // The card is sent **only** as Components V2 (no classic embed fallback).
    if delivery.is_none() && super::change(msg.id) != super::Change::None {
        return HandleResult::Busy;
    }
    match send_components_v2(
        ctx,
        client,
        config,
        &CardContent {
            msg,
            parsed,
            post: &post,
            options: &options,
            resolved: &resolved,
            emojis: &engine.emojis,
        },
        WebhookPlan {
            identity: identity.as_ref(),
            warmup: webhook_warmup,
            wait: webhook_wait,
        },
        delivery,
    )
    .await
    {
        Ok((message_id, via)) => {
            let in_interaction = matches!(via, SentVia::Interaction { .. });
            let impersonated = matches!(via, SentVia::Webhook);
            // Extra data is added later; a card with files is not edited (the attachments would be
            // uploaded again).
            if render::keeps_video(parsed.platform)
                || (wants_enrichment(&source, engine) && resolved.attachments.is_empty())
            {
                spawn_enrichment(Enrichment {
                    ctx: ctx.clone(),
                    client: client.clone(),
                    config: config.clone(),
                    msg: msg.clone(),
                    parsed: parsed.clone(),
                    cache_key: post_cache_key(parsed, engine),
                    source: source.clone(),
                    engine: engine.clone(),
                    channel_nsfw,
                    options: options.clone(),
                    resolved: resolved.clone(),
                    message_id,
                    via,
                });
            }
            record_sent(parsed, impersonated, fetched, media_done, started.elapsed());
            // At once: the delete permission and the "no AI" rule must not wait for other links.
            remember_author(
                message_id,
                msg.channel_id,
                msg.author.id,
                parsed.original_url.clone(),
            )
            .await;
            HandleResult::Sent {
                message_id,
                in_interaction,
            }
        }
        Err(err) => {
            error!("Components V2 card could not be sent: {err}");
            crate::telemetry::record(platform_key(parsed.platform), false, started.elapsed());
            // A lost POST response may already have created a message. Do not resend.
            if err.safe_fallback() {
                HandleResult::Failed
            } else {
                HandleResult::Ambiguous
            }
        }
    }
}

/// Regeneration input read from an existing card's JSON: the post link, the user note above the
/// card and whether the card is hidden (spoiler).
///
/// The link comes from the record (`stored`) first: custom cards (Spotify, Twitch, Letterboxd,
/// Miniflux) have no `[Link](...)` line. Old cards without a recorded link fall back to the
/// footer's `[Link](...)`.
fn card_source(card: &serde_json::Value, stored: Option<&str>) -> Option<ParsedPost> {
    // Classic embed card (shop): the components hold only the button row, the card is in the embed.
    if let Some(embeds) = card
        .get("embeds")
        .and_then(serde_json::Value::as_array)
        .filter(|embeds| !embeds.is_empty())
    {
        return embed_card_source(card, embeds, stored);
    }
    fn texts<'a>(value: &'a serde_json::Value, out: &mut Vec<&'a str>, hidden: &mut bool) {
        match value {
            serde_json::Value::Object(map) => {
                if map.get("spoiler") == Some(&serde_json::Value::Bool(true)) {
                    *hidden = true;
                }
                if let Some(content) = map.get("content").and_then(serde_json::Value::as_str) {
                    out.push(content);
                }
                for child in map.values() {
                    texts(child, out, hidden);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    texts(child, out, hidden);
                }
            }
            _ => {}
        }
    }

    let components = card.get("components")?.as_array()?;
    let (container, top) = components.split_last()?;
    let mut contents = Vec::new();
    let mut hidden = false;
    texts(container, &mut contents, &mut hidden);
    // `spoiler_wrap` puts the whole text into `||`; the footer (`-# `) is never hidden.
    hidden |= contents.iter().any(|text| text.starts_with("||"));
    let url = stored.filter(|url| !url.is_empty()).or_else(|| {
        contents.iter().rev().find_map(|text| {
            let start = text.rfind("[Link](")? + "[Link](".len();
            let end = start + text[start..].find(')')?;
            Some(&text[start..end])
        })
    })?;

    let mut parsed = super::parser::parse_message(url)?;
    parsed.is_spoiler = hidden;
    parsed.user_comment = top
        .iter()
        .find_map(|component| component.get("content")?.as_str())
        .map(str::to_string);
    Some(parsed)
}

/// Source of an embed card: the card is the last embed (its description starts with `||` in a
/// spoiler). The note is the message text; over 2000 characters it is the description of the first
/// embed, above the card. Without a record the link is the button's address.
fn embed_card_source(
    card: &serde_json::Value,
    embeds: &[serde_json::Value],
    stored: Option<&str>,
) -> Option<ParsedPost> {
    fn description(embed: &serde_json::Value) -> Option<&str> {
        embed.get("description")?.as_str()
    }
    let button = card
        .get("components")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("components").and_then(serde_json::Value::as_array))
        .flatten()
        .find_map(|component| component.get("url")?.as_str());
    let url = stored.filter(|url| !url.is_empty()).or(button)?;

    let mut parsed = super::parser::parse_message(url)?;
    parsed.is_spoiler = embeds
        .last()
        .and_then(description)
        .is_some_and(|text| text.starts_with("||"));
    parsed.user_comment = card
        .get("content")
        .and_then(serde_json::Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .or_else(|| {
            (embeds.len() > 1)
                .then(|| description(&embeds[0]))
                .flatten()
        })
        .map(str::to_string);
    Some(parsed)
}

/// How a sent card is edited.
enum SentVia {
    /// `/dönüştür` or the message command: the interaction response (`@original`).
    Interaction { application_id: u64, token: String },
    /// Sent through the impersonation webhook.
    Webhook,
    /// Channel message sent as the bot.
    Channel,
}

impl SentVia {
    fn interaction(delivery: &InteractionDelivery) -> Self {
        Self::Interaction {
            application_id: delivery.application_id,
            token: delivery.token.clone(),
        }
    }
}

/// Refreshed cards (Apps → Yenile) were drawn with current data; a late enrichment edit must not
/// overwrite them with the data of the first send. The longest-waiting edit is the queued video
/// ([`KEEP_VIDEO_QUEUE`]).
static REFRESHED: LazyLock<moka::sync::Cache<MessageId, ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(1024)
        .time_to_live(Duration::from_secs(15 * 60))
        .build()
});

/// Input of the enrichment that runs after the card is sent (same decisions as when sending).
struct Enrichment {
    ctx: Context,
    client: reqwest::Client,
    config: Config,
    msg: Message,
    parsed: ParsedPost,
    cache_key: String,
    source: std::sync::Arc<BuiltinPost>,
    engine: EngineSettings,
    channel_nsfw: Option<bool>,
    options: render::RenderOptions,
    resolved: render::ResolvedMedia,
    message_id: MessageId,
    via: SentVia,
}

/// Resolves the extra data in the background, updates the cache and edits the card in place. On
/// failure the card stays as first sent.
fn spawn_enrichment(job: Enrichment) {
    tokio::spawn(async move {
        // An avatar that is ready by now is picked up by this edit; it gets no edit of its own.
        if let Some(enriched) = enrich_and_cache(&job).await {
            // `edit_enriched` logs the error; the card stays as first sent.
            let _ = edit_enriched(&job, &enriched).await;
        } else if render::keeps_video(job.parsed.platform) {
            keep_video(job).await;
        }
    });
}

/// Maximum wait of a queued video (the interaction token is valid for 15 minutes).
const KEEP_VIDEO_QUEUE: Duration = Duration::from_secs(10 * 60);
const KEEP_VIDEO_ATTEMPTS: u32 = 2;
const KEEP_VIDEO_RETRY: Duration = Duration::from_secs(20);

/// Turns a remote video address into a permanent file: downloads the video and edits the card in
/// place. Low priority: one video at a time. The download has no side effects and the edit writes
/// the same content to the same card, so both are safe to repeat.
async fn keep_video(mut job: Enrichment) {
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let post = render::apply_visibility(
        &job.source,
        job.parsed.is_spoiler,
        job.engine.sensitive_mode,
        job.channel_nsfw,
    );
    let plan = render::plan_media(&post, &job.options);
    if plan.video.is_none() {
        return;
    }
    let options = job.options.keeping_video();
    for attempt in 0..KEEP_VIDEO_ATTEMPTS {
        if attempt > 0 {
            tokio::time::sleep(KEEP_VIDEO_RETRY).await;
        }
        // The slot is released between attempts: a video that does not fit does not hold up the
        // queue.
        let Ok(Ok(_slot)) = tokio::time::timeout(KEEP_VIDEO_QUEUE, SLOT.acquire()).await else {
            break;
        };
        let resolved = render::resolve_media(&job.client, &post, &plan, &options).await;
        if resolved.attached_video.is_some() {
            job.resolved = resolved;
            let source = job.source.clone();
            match edit_enriched(&job, &source).await {
                Ok(()) => return,
                Err(err) if !edit_may_succeed_later(&err) => break,
                // Do not keep the video in memory (or in the memory budget) while waiting.
                Err(_) => job.resolved = render::ResolvedMedia::default(),
            }
        }
    }
    warn!(message = %job.message_id, "Video could not be attached (too large, download or upload failed); the card keeps the remote address");
}

/// If Discord explicitly rejected the request (card deleted, file too large), a retry changes
/// nothing.
fn edit_may_succeed_later(err: &raw::DiscordError) -> bool {
    !matches!(
        err,
        raw::DiscordError::Rejected(_) | raw::DiscordError::InvalidPayload
    )
}

/// Resolves the platform's extra data and updates the cache. Returns the completed post if
/// something visible on the card changed (otherwise the card is not edited).
async fn enrich_and_cache(job: &Enrichment) -> Option<std::sync::Arc<BuiltinPost>> {
    if !wants_enrichment(&job.source, &job.engine) {
        return None;
    }
    let enriched = enrich(&job.client, &job.source, &job.engine).await?;
    let changed = card_changed(&job.source, &enriched, job.options.show_metrics);
    let enriched = std::sync::Arc::new(enriched);
    // If the cache still holds the same post, replace it with the completed one, so the next share
    // is complete right away. An incomplete (uncached) result does not enter the cache.
    if cache::get(&job.cache_key).is_some_and(|cached| std::sync::Arc::ptr_eq(&cached, &job.source))
    {
        cache::put(job.cache_key.clone(), enriched.clone());
    }
    changed.then_some(enriched)
}

/// Redraws the card with the given post and edits it in place. A failure leaves the card intact.
async fn edit_enriched(job: &Enrichment, enriched: &BuiltinPost) -> Result<(), raw::DiscordError> {
    let post = render::apply_visibility(
        enriched,
        job.parsed.is_spoiler,
        job.engine.sensitive_mode,
        job.channel_nsfw,
    );
    let sender = match job.via {
        SentVia::Webhook => None,
        _ => Some(job.msg.author.id),
    };
    // An enriched card may bring an external link preview (with its image); the edit reflects it.
    let resolved =
        if post.link_preview != job.source.link_preview && job.resolved.attached_video.is_none() {
            render::direct_media(&render::plan_media(&post, &job.options))
        } else {
            job.resolved.clone()
        };
    let mut payload = v2_payload(
        &CardContent {
            msg: &job.msg,
            parsed: &job.parsed,
            post: &post,
            options: &job.options,
            resolved: &resolved,
            emojis: &job.engine.emojis,
        },
        None,
        sender,
    );
    // An edit mentions nobody again; the possibility of a ping is still ruled out completely.
    payload["allowed_mentions"] = serde_json::json!({ "parse": [] });
    let _card = coordination::lock(format!("refresh:{}", job.message_id)).await;
    if REFRESHED.contains_key(&job.message_id) {
        return Ok(());
    }
    let edited = edit_sent_card(job, &payload, &resolved.attachments).await;
    match &edited {
        Ok(()) => debug!(message = %job.message_id, "Card updated with extra data"),
        Err(err) => {
            debug!(message = %job.message_id, "Card could not be updated with extra data: {err}");
        }
    }
    edited
}

/// Did enrichment change anything visible? If not, the card is not edited, which avoids a pointless
/// "(edited)" mark. Only the fields filled by `enrich` are compared.
fn card_changed(before: &BuiltinPost, after: &BuiltinPost, show_metrics: bool) -> bool {
    let visible_stats = |s: &Stats| Stats {
        views: s.views.filter(|&v| v > 0),
        ..*s
    };
    after.author.verified != before.author.verified
        || after.x.poll != before.x.poll
        || (show_metrics
            && (visible_stats(&after.stats) != visible_stats(&before.stats)
                || after.x.bookmarks != before.x.bookmarks))
        || after.reply_to != before.reply_to
        || after.thread_position != before.thread_position
        || after.link_preview != before.link_preview
        || after.translation != before.translation
        || after.text != before.text
        || after.quote != before.quote
        || after.custom_card != before.custom_card
        || after.community_note != before.community_note
}

/// Edits a sent card in place, the way it was sent.
async fn edit_sent_card(
    job: &Enrichment,
    payload: &serde_json::Value,
    files: &[serenity::all::CreateAttachment],
) -> Result<(), raw::DiscordError> {
    // Edits with files run in their own queue: a large upload must not hold up the channel's next
    // cards.
    let route = |shared: String| {
        if files.is_empty() {
            shared
        } else {
            format!("upload:{}", job.message_id)
        }
    };
    match &job.via {
        SentVia::Interaction {
            application_id,
            token,
        } => raw::edit_interaction_response(&job.client, *application_id, token, payload, files)
            .await
            .map(|_| ()),
        SentVia::Webhook => {
            let target = webhook_target(&job.ctx, &job.msg).await;
            let hook =
                channel_webhook(&job.ctx, &job.client, &job.config, target.channel_id, false)
                    .await
                    .ok_or(raw::DiscordError::Rejected(404))?;
            raw::edit_message(
                &job.client,
                &webhook_message_url(&hook, job.message_id, target.thread_id),
                None,
                route(format!("hook_exec:{}", hook.id)),
                payload,
                files,
            )
            .await
            .map(|_| ())
        }
        SentVia::Channel => raw::edit_message(
            &job.client,
            &channel_message_url(job.msg.channel_id, job.message_id),
            Some(&job.config.discord_token),
            route(format!("channel:{}", job.msg.channel_id)),
            payload,
            files,
        )
        .await
        .map(|_| ()),
    }
}

/// Edit address of a channel message sent as the bot.
fn channel_message_url(channel_id: ChannelId, message_id: MessageId) -> String {
    format!(
        "{}/channels/{}/messages/{}",
        raw::API_BASE,
        channel_id.get(),
        message_id.get()
    )
}

/// Edit address of a webhook message (with `thread_id` in a thread).
fn webhook_message_url(
    hook: &NamedWebhook,
    message_id: MessageId,
    thread: Option<ChannelId>,
) -> String {
    let mut url = format!(
        "{}/webhooks/{}/{}/messages/{}?with_components=true",
        raw::API_BASE,
        hook.id.get(),
        hook.token,
        message_id.get()
    );
    if let Some(thread) = thread {
        url.push_str(&format!("&thread_id={}", thread.get()));
    }
    url
}

/// Maximum wait for the extra data in Apps → Yenile.
const REFRESH_ENRICH_BUDGET: Duration = Duration::from_secs(12);

/// Why Apps → Refresh failed; shown to the user.
#[derive(Debug)]
pub enum RefreshError {
    NotACard,
    /// The message could not be read from Discord.
    Unreadable(String),
    NoLink,
    VideoUnavailable,
    Fetch(String),
    Discord(String),
}

impl RefreshError {
    pub fn message(&self, lang: Lang) -> String {
        match self {
            Self::NotACard => lang
                .pick("Bu mesaj Botgek kartı değil.", "This message is not a Botgek card.")
                .into(),
            Self::Unreadable(err) => lang.pick(
                format!("Mesaj okunamadı (bot bu kanalda mı?): {err}"),
                format!("The message could not be read (is the bot in this channel?): {err}"),
            ),
            Self::NoLink => lang
                .pick(
                    "Kartta yeniden üretilecek bağlantı bulunamadı.",
                    "The card has no link to refresh it from.",
                )
                .into(),
            Self::VideoUnavailable => lang
                .pick(
                    "Video şu an indirilemedi; karttaki video silinmesin diye kart değiştirilmedi.",
                    "The video could not be downloaded right now. The card was left as it is so it keeps its video.",
                )
                .into(),
            Self::Fetch(err) => lang.pick(
                format!("Gönderi verisi alınamadı: {err}"),
                format!("The post data could not be fetched: {err}"),
            ),
            Self::Discord(err) => lang.pick(
                format!("Kart düzenlenemedi: {err}"),
                format!("The card could not be edited: {err}"),
            ),
        }
    }
}

/// Regenerates an existing card **in place** with current data (Apps → Yenile).
///
/// The message id stays, and so do the sender (impersonated name/avatar or the `Gönderen:` mention)
/// and the delete permission record. The cache is skipped to get fresh data. If the webhook of an
/// impersonated card is gone, the card is sent again under the same identity and the old one is
/// deleted (the returned `bool`). `card` is the raw message JSON; the error text is shown only to
/// the bot owner.
pub async fn regenerate(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    engine: &EngineSettings,
    guild_id: Option<serenity::all::GuildId>,
    card: &serde_json::Value,
) -> Result<(Platform, bool), RefreshError> {
    let id_of = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| raw.parse::<u64>().ok())
            .filter(|id| *id != 0)
    };
    let message_id = MessageId::new(id_of(card.get("id")).ok_or(RefreshError::NotACard)?);
    let channel_id = ChannelId::new(id_of(card.get("channel_id")).ok_or(RefreshError::NotACard)?);
    let webhook_id = id_of(card.get("webhook_id")).map(WebhookId::new);
    let author_id = id_of(card.get("author").and_then(|author| author.get("id")));

    // Two refreshes of the same card run one after the other: if both sent it again, two cards
    // would remain. If the card moved to a new message, the later click stops at the record check
    // below.
    let _card = coordination::lock(format!("refresh:{message_id}")).await;
    let bot_id = ctx.cache.current_user().id;
    if !is_native_message(message_id).await
        || (webhook_id.is_none() && author_id != Some(bot_id.get()))
    {
        return Err(RefreshError::NotACard);
    }
    let stored = crate::store::blocking(move || crate::store::card_source_url(message_id)).await;
    let parsed = card_source(card, stored.as_deref()).ok_or(RefreshError::NoLink)?;

    cache::forget(&post_cache_key(&parsed, engine));
    let mut msg = Message::default();
    msg.id = message_id;
    msg.channel_id = channel_id;
    msg.guild_id = guild_id;

    let (post, channel_nsfw) = tokio::join!(
        fetch(client, &parsed, engine, config),
        resolve_channel_nsfw(ctx, &msg)
    );
    let post = post.map_err(RefreshError::Fetch)?;
    // A refresh waits: extra data (thread position, replied-to post, missing translation) goes
    // straight into the card. The wait is limited because Steam price history can take 80 s and
    // would hold the command slot.
    let post =
        match tokio::time::timeout(REFRESH_ENRICH_BUDGET, enrich(client, &post, engine)).await {
            Ok(Some(enriched)) => std::sync::Arc::new(enriched),
            _ => post,
        };
    let mut post = render::apply_visibility(
        &post,
        parsed.is_spoiler,
        engine.sensitive_mode,
        channel_nsfw,
    );
    // A refresh must keep the original message format and its user comment.
    if card["embeds"].as_array().is_some_and(|e| !e.is_empty())
        && let Some(custom) = &mut post.custom_card
        && custom.embed.is_some()
    {
        custom.components.clear();
    }
    let mut options = render::RenderOptions::from_engine(engine, platform_key(parsed.platform));
    options.file_limit = upload_limit(ctx, &msg, None);
    if render::keeps_video(parsed.platform) {
        options = options.keeping_video();
    }
    let plan = render::plan_media(&post, &options);
    let (resolved, avatar) = resolve_card_media(ctx, client, &post, &plan, &options).await;
    if options.video_requires_download && loses_video(card, &plan, &resolved) {
        return Err(RefreshError::VideoUnavailable);
    }
    wait_avatar(avatar, std::time::Instant::now()).await;

    // An impersonated card keeps its name/avatar (an edit does not change them); a bot card gets
    // its mention rewritten.
    let sender = match webhook_id {
        Some(_) => None,
        None => original_author(message_id).await,
    };
    let payload = v2::build_payload(&v2::V2Card {
        post: &post,
        options: &options,
        resolved: &resolved,
        emojis: &engine.emojis,
        spoiler: parsed.is_spoiler,
        sender,
        user_comment: parsed.user_comment.as_deref(),
        impersonation: None,
        // An edit mentions nobody again; the possibility of a ping is still ruled out completely.
        allowed_mentions: Some(serde_json::json!({ "parse": [] })),
    });

    let resent = if let Some(webhook_id) = webhook_id {
        let target = webhook_target(ctx, &msg).await;
        let hook = channel_webhook(ctx, client, config, target.channel_id, false)
            .await
            .filter(|hook| hook.id == webhook_id);
        let edited = match hook {
            Some(hook) => {
                let url = webhook_message_url(&hook, message_id, target.thread_id);
                raw::edit_message(
                    client,
                    &url,
                    None,
                    format!("hook_exec:{webhook_id}"),
                    &payload,
                    &resolved.attachments,
                )
                .await
            }
            // The webhook that sent the card was deleted or replaced: nobody can edit that message
            // anymore.
            None => Err(raw::DiscordError::Rejected(404)),
        };
        match edited {
            Ok(_) => false,
            Err(err) if err.expired_webhook() => {
                let mut payload = payload;
                impersonate_like(&mut payload, card, webhook_id);
                resend_card(ctx, client, config, target, message_id, &payload, &resolved)
                    .await
                    .map_err(RefreshError::Discord)?;
                true
            }
            Err(err) => return Err(RefreshError::Discord(err.to_string())),
        }
    } else {
        raw::edit_message(
            client,
            &channel_message_url(channel_id, message_id),
            Some(&config.discord_token),
            format!("channel:{channel_id}"),
            &payload,
            &resolved.attachments,
        )
        .await
        .map_err(|err| RefreshError::Discord(err.to_string()))?;
        false
    };
    info!(message = %message_id, resent, "Card regenerated: {}", parsed.original_url);
    REFRESHED.insert(message_id, ());
    Ok((parsed.platform, resent))
}

/// Would the refresh replace the card's video file with a temporary address?
fn loses_video(
    card: &serde_json::Value,
    plan: &render::MediaPlan,
    resolved: &render::ResolvedMedia,
) -> bool {
    let has_file = card["attachments"]
        .as_array()
        .is_some_and(|files| !files.is_empty());
    has_file && plan.video.is_some() && resolved.attached_video.is_none()
}

/// Carries the display name and avatar of an old webhook card over to the new message. In a webhook
/// message `author` is the impersonated identity; the avatar is on the CDN under the webhook id.
fn impersonate_like(
    payload: &mut serde_json::Value,
    card: &serde_json::Value,
    webhook_id: WebhookId,
) {
    let author = &card["author"];
    if let Some(name) = author["username"].as_str() {
        payload["username"] = serde_json::json!(name);
    }
    if let Some(hash) = author["avatar"].as_str() {
        payload["avatar_url"] = serde_json::json!(format!(
            "https://cdn.discordapp.com/avatars/{}/{hash}.png",
            webhook_id.get()
        ));
    }
}

/// Sends a webhook card that cannot be edited again under the same identity, through the channel's
/// current webhook: the record (sharer, source) moves to the new message and the old card is
/// deleted.
async fn resend_card(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    target: WebhookTarget,
    old_id: MessageId,
    payload: &serde_json::Value,
    resolved: &render::ResolvedMedia,
) -> Result<(), String> {
    let hook = channel_webhook(ctx, client, config, target.channel_id, true)
        .await
        .ok_or("Kanalda webhook kullanılamıyor (Webhookları Yönet izni gerekir).")?;
    let new_id = raw::execute_webhook(
        client,
        hook.id,
        &hook.token,
        target.thread_id,
        payload,
        &resolved.attachments,
    )
    .await
    .map_err(|err| format!("Kart yeniden gönderilemedi: {err}"))?
    .ok_or("Kart yeniden gönderildi ama kimliği okunamadı.")?;
    crate::store::blocking(move || crate::store::move_card(old_id, new_id)).await;

    target
        .thread_id
        .unwrap_or(target.channel_id)
        .delete_message(&ctx.http, old_id)
        .await
        .map_err(|err| format!("Yeni kart gönderildi ama eskisi silinemedi: {err}"))
}

/// `allowed_mentions` body for a V2 card.
///
/// On a card sent as the bot (`tag_sender`) the sharer's `<@id>` is left out of the allowed users,
/// so it renders as plain `@user` text and does **not ping**.
fn card_allowed_mentions(msg: &Message, tag_sender: bool) -> Option<serde_json::Value> {
    let mut value = serde_json::to_value(build_selective_allowed_mentions(msg)).ok()?;
    if !tag_sender {
        return Some(value);
    }

    let author = msg.author.id.to_string();
    if let Some(users) = value
        .get_mut("users")
        .and_then(serde_json::Value::as_array_mut)
    {
        users.retain(|entry| entry.as_str() != Some(author.as_str()));
    }

    Some(value)
}

fn record_sent(
    parsed: &ParsedPost,
    impersonated: bool,
    fetched: Duration,
    media_done: Duration,
    total: Duration,
) {
    crate::telemetry::record(platform_key(parsed.platform), true, total);
    info!(
        "Message converted to a Components V2 card ({:?}, impersonated: {}, data {} ms, media {} ms, send {} ms, total {} ms{}): {}",
        parsed.platform,
        impersonated,
        fetched.as_millis(),
        media_done.checked_sub(fetched).unwrap().as_millis(),
        total.checked_sub(media_done).unwrap().as_millis(),
        total.as_millis(),
        if total > LATENCY_TARGET {
            " — missed the 1 s target"
        } else {
            ""
        },
        parsed.original_url
    );
}

struct CardContent<'a> {
    msg: &'a Message,
    parsed: &'a ParsedPost,
    post: &'a BuiltinPost,
    options: &'a render::RenderOptions,
    resolved: &'a render::ResolvedMedia,
    emojis: &'a EmojiSettings,
}

/// Builds the V2 card body (including the reply reference).
///
/// With `sender` the card carries the sharer's mention, which does not ping thanks to
/// [`card_allowed_mentions`]; with `impersonation` the message is sent under the user's name.
fn v2_payload(
    card: &CardContent<'_>,
    impersonation: Option<&Impersonation>,
    sender: Option<UserId>,
) -> serde_json::Value {
    let CardContent {
        msg,
        parsed,
        post,
        options,
        resolved,
        emojis,
    } = *card;
    let mut payload = v2::build_payload(&v2::V2Card {
        post,
        options,
        resolved,
        emojis,
        spoiler: parsed.is_spoiler,
        sender,
        user_comment: parsed.user_comment.as_deref(),
        impersonation,
        allowed_mentions: card_allowed_mentions(msg, sender.is_some()),
    });

    // Reply reference: if the user replied to a message, the bot replies to the same one.
    if let Some(reference) = reply_reference(msg) {
        payload["message_reference"] = reference;
    }

    payload
}

/// Sends the Components V2 card. If impersonation is requested the webhook is tried first, then the
/// message is sent as the bot (the card stays in one piece either way).
async fn send_components_v2(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    card: &CardContent<'_>,
    webhook: WebhookPlan<'_>,
    delivery: Option<&InteractionDelivery>,
) -> Result<(MessageId, SentVia), raw::DiscordError> {
    let msg = card.msg;
    let resolved = card.resolved;
    let _send = crate::telemetry::PhaseTimer::new(crate::telemetry::Phase::Send);
    // DM/group DM: the bot is not a channel member, so the card can only be delivered by editing
    // the interaction response; the webhook path is not used.
    if let Some(delivery) = delivery.filter(|delivery| !delivery.fallback_only) {
        let payload = v2_payload(card, None, Some(msg.author.id));
        let message_id = raw::edit_interaction_response(
            client,
            delivery.application_id,
            &delivery.token,
            &payload,
            &resolved.attachments,
        )
        .await?;
        return Ok((message_id, SentVia::interaction(delivery)));
    }

    if let Some(identity) = webhook.identity
        && !matches!(webhook.warmup, Some(WebhookResolution::Unavailable))
    {
        // Webhook messages cannot be replies in Discord (an undocumented field is ignored). The
        // webhook is tried first; if it fails the message is sent as the bot (with the reply).
        let payload = v2_payload(card, Some(identity), None);
        match send_via_webhook(
            ctx,
            client,
            config,
            msg,
            &payload,
            &resolved.attachments,
            webhook,
        )
        .await
        {
            Ok(message_id) => return Ok((message_id, SentVia::Webhook)),
            Err(err) if err.safe_fallback() => warn!(
                "Components V2 impersonated send failed ({}): {}",
                msg.id, err
            ),
            Err(err) => return Err(err),
        }
    }

    // The card is sent as the bot (impersonation off or no webhook): the sharer's mention goes on
    // the card to show who posted the link.
    let payload = v2_payload(card, None, Some(msg.author.id));
    let sent = raw::send_channel_message(
        client,
        &config.discord_token,
        msg.channel_id,
        &payload,
        &resolved.attachments,
    )
    .await;
    match (sent, delivery) {
        (Ok(message_id), _) => Ok((message_id, SentVia::Channel)),
        // The bot cannot see the channel (stale thread membership in the cache etc.): deliver the
        // card as the interaction response.
        (Err(raw::DiscordError::Rejected(403)), Some(delivery)) => {
            warn!(
                "Channel rejected the card (403), falling back to the interaction response: {}",
                msg.channel_id
            );
            let message_id = raw::edit_interaction_response(
                client,
                delivery.application_id,
                &delivery.token,
                &payload,
                &resolved.attachments,
            )
            .await?;
            Ok((message_id, SentVia::interaction(delivery)))
        }
        (Err(err), _) => Err(err),
    }
}
/// `DELETE_ORIGINAL` is the bot-wide master switch; the server/channel setting can only turn
/// deletion off.
fn should_delete_original(
    config: &Config,
    engine: &EngineSettings,
    msg: &Message,
    complete: bool,
) -> bool {
    complete
        && config.delete_original
        && engine.delete_original
        && msg.edited_timestamp.is_none()
        && !carries_files(msg)
}

/// Is the user's note complete on the card? If not, the original message is not deleted.
fn note_fits(parsed: &ParsedPost) -> bool {
    parsed
        .user_comment
        .as_deref()
        .is_none_or(|note| note.trim().chars().count() <= v2::NOTE_SAFE_LIMIT)
}

/// Does the message have a file (attachment, sticker) the card does not carry? Deleting would
/// destroy it.
fn carries_files(msg: &Message) -> bool {
    !msg.attachments.is_empty() || !msg.sticker_items.is_empty()
}

fn unchanged_source(original: &Message, current: &Message) -> bool {
    original.content == current.content
        && original.edited_timestamp == current.edited_timestamp
        && !carries_files(current)
}

/// Deletes the original message once its cards are out, or keeps it: then the cards are mapped to it
/// so they follow its edits and deletion, and its link preview is hidden. `complete`: every link
/// got its card; otherwise the message stays untouched for the missing one.
///
/// The cards are mapped only after a deletion failed: with a mapping the delete event would take
/// them along. The job record is held until this is done. Returns whether the original was deleted.
pub(super) async fn settle_original(
    ctx: &Context,
    msg: &Message,
    config: &Config,
    engine: &EngineSettings,
    cards: &[(MessageId, &ParsedPost)],
    complete: bool,
) -> bool {
    let notes_fit = cards.iter().all(|(_, parsed)| note_fits(parsed));
    if notes_fit && should_delete_original(config, engine, msg, complete) {
        let delete_started = std::time::Instant::now();
        let deleted = delete_user_message(ctx, msg).await;
        crate::telemetry::record_phase(crate::telemetry::Phase::Delete, delete_started.elapsed());
        if deleted {
            return true;
        }
    }
    for (message_id, parsed) in cards {
        remember_card_for_source(
            *message_id,
            msg.channel_id,
            msg.author.id,
            msg.id,
            parsed.original_url.clone(),
        )
        .await;
    }
    if complete {
        hide_link_preview(ctx, msg.guild_id, msg.channel_id, msg.id, msg.flags).await;
    }
    false
}

/// Hides Discord's own link preview on a message that stays next to its card. Needs Manage
/// Messages; without it no request is made (every 403 counts toward Discord's invalid request
/// limit) and the preview stays.
///
/// Discord replaces the whole flag field, so the flags the message already has go along.
pub(super) async fn hide_link_preview(
    ctx: &Context,
    guild_id: Option<serenity::all::GuildId>,
    channel_id: ChannelId,
    message_id: MessageId,
    flags: Option<MessageFlags>,
) {
    let flags = flags.unwrap_or_default();
    let bot_id = ctx.cache.current_user().id;
    let bot =
        guild_id.and_then(|id| Some((id, ctx.cache.guild(id)?.members.get(&bot_id)?.clone())));
    if flags.contains(MessageFlags::SUPPRESS_EMBEDS)
        || !bot.is_some_and(|(guild_id, member)| {
            crate::handler::can_manage_messages(ctx, guild_id, channel_id, &member)
        })
    {
        return;
    }
    let edit = serenity::all::EditMessage::new().flags(flags | MessageFlags::SUPPRESS_EMBEDS);
    if let Err(err) = channel_id.edit_message(&ctx.http, message_id, edit).await {
        debug!("Link preview could not be hidden ({message_id}): {err:?}");
    }
}

#[cfg(test)]
mod message_tests {
    use super::*;

    #[test]
    fn original_is_deleted_only_when_nothing_of_it_is_lost() {
        let mut config = Config {
            discord_token: String::new(),
            delete_original: true,
            groq_api_key: None,
            gemini_api_key: None,
            reddit_client_id: String::new(),
            instagram_sessionid: None,
            x_auth_token: None,
            web_port: 0,
            dev_guild_id: None,
            owner_id: None,
        };
        let mut engine = EngineSettings::default();
        let mut msg = Message::default();
        assert!(should_delete_original(&config, &engine, &msg, true));
        assert!(
            !should_delete_original(&config, &engine, &msg, false),
            "a link without a card would be lost"
        );
        msg.edited_timestamp = Some(serenity::all::Timestamp::now());
        assert!(!should_delete_original(&config, &engine, &msg, true));
        msg.edited_timestamp = None;
        engine.delete_original = false;
        assert!(!should_delete_original(&config, &engine, &msg, true));
        engine.delete_original = true;
        config.delete_original = false;
        assert!(!should_delete_original(&config, &engine, &msg, true));
    }

    #[test]
    fn original_is_kept_when_the_note_may_be_cut() {
        let mut parsed = ParsedPost {
            platform: Platform::Twitter,
            is_spoiler: false,
            user_comment: None,
            original_url: "https://x.com/a/status/1".into(),
        };
        assert!(note_fits(&parsed));
        parsed.user_comment = Some("n".repeat(v2::NOTE_SAFE_LIMIT));
        assert!(note_fits(&parsed));
        parsed.user_comment = Some("n".repeat(v2::NOTE_SAFE_LIMIT + 1));
        assert!(!note_fits(&parsed));
    }

    /// An avatar that is ready in time ends the wait early; a late one is left at the limit but
    /// keeps uploading.
    #[tokio::test(start_paused = true)]
    async fn avatar_wait_ends_at_the_upload_or_the_deadline() {
        let upload = |ms| tokio::spawn(tokio::time::sleep(Duration::from_millis(ms)));
        let started = std::time::Instant::now();
        let at = tokio::time::Instant::now();
        wait_avatar(Some(upload(400)), started).await;
        assert_eq!(at.elapsed(), Duration::from_millis(400));

        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let slow = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(2_000)).await;
            let _ = done_tx.send(());
        });
        wait_avatar(Some(slow), started).await;
        // The limit is tied to the wall-clock `started`; it may drift by the test's own run time.
        let waited = at.elapsed();
        assert!(
            waited >= AVATAR_DEADLINE && waited < AVATAR_DEADLINE + Duration::from_millis(100),
            "{waited:?}"
        );
        done_rx
            .await
            .expect("the abandoned upload must finish in the background");
    }

    #[test]
    fn refresh_never_replaces_an_attached_video_with_a_link() {
        let with_file = serde_json::json!({ "attachments": [{ "id": "1" }] });
        let without = serde_json::json!({ "attachments": [] });
        let video = render::MediaPlan {
            video: Some("https://cdn.example/a.mp4".into()),
            ..Default::default()
        };
        let link = render::ResolvedMedia::default();
        let file = render::ResolvedMedia {
            attached_video: Some("attachment://a.mp4".into()),
            ..Default::default()
        };
        assert!(loses_video(&with_file, &video, &link));
        assert!(!loses_video(&with_file, &video, &file));
        assert!(!loses_video(&without, &video, &link));
        // An attachment that is not a video does not block the refresh.
        assert!(!loses_video(
            &with_file,
            &render::MediaPlan::default(),
            &link
        ));
    }

    #[test]
    fn only_a_refused_edit_is_final() {
        assert!(edit_may_succeed_later(&raw::DiscordError::Ambiguous));
        assert!(edit_may_succeed_later(&raw::DiscordError::RateLimited(
            Duration::from_secs(1)
        )));
        assert!(!edit_may_succeed_later(&raw::DiscordError::Rejected(404)));
        assert!(!edit_may_succeed_later(&raw::DiscordError::InvalidPayload));
    }

    #[test]
    fn enriched_custom_card_is_edited() {
        let mut before = BuiltinPost::new(
            Platform::Steam,
            "https://store.steampowered.com/app/1/",
            Author::new("Steam", ""),
        );
        before.custom_card = Some(CustomCard {
            components: Vec::new(),
            accent_color: None,
            video_components: None,
            buttons: Vec::new(),
            embed: None,
        });
        let mut after = before.clone();
        assert!(!card_changed(&before, &after, true));
        after.custom_card.as_mut().unwrap().components =
            vec![components::text("**En düşük fiyat:** $1")];
        assert!(card_changed(&before, &after, true));
    }

    #[test]
    fn impersonation_prefers_guild_avatar() {
        let mut msg = Message::default();
        msg.guild_id = Some(serenity::all::GuildId::new(42));
        msg.author.id = UserId::new(7);
        msg.author.avatar = Some("11111111111111111111111111111111".parse().unwrap());

        for (hash, extension) in [
            ("22222222222222222222222222222222", "png"),
            ("a_22222222222222222222222222222222", "gif"),
        ] {
            msg.member = Some(
                serde_json::from_value(serde_json::json!({
                    "nick": "Server name",
                    "roles": [],
                    "avatar": hash
                }))
                .unwrap(),
            );
            let identity = Impersonation::from_message(&msg);
            assert_eq!(identity.username, "Server name");
            assert_eq!(
                identity.avatar_url,
                Some(format!(
                    "https://cdn.discordapp.com/guilds/42/users/7/avatars/{hash}.{extension}"
                ))
            );
        }
    }

    #[test]
    fn impersonation_falls_back_to_global_avatar() {
        let mut msg = Message::default();
        msg.guild_id = Some(serenity::all::GuildId::new(42));
        msg.author.id = UserId::new(7);
        msg.author.avatar = Some("11111111111111111111111111111111".parse().unwrap());
        let expected = Some(
            "https://cdn.discordapp.com/avatars/7/11111111111111111111111111111111.png?size=1024"
                .to_string(),
        );
        assert_eq!(Impersonation::from_message(&msg).avatar_url, expected);

        msg.member =
            Some(serde_json::from_value(serde_json::json!({"roles": [], "avatar": null})).unwrap());
        assert_eq!(Impersonation::from_message(&msg).avatar_url, expected);

        msg.member.as_mut().unwrap().avatar =
            Some("22222222222222222222222222222222".parse().unwrap());
        msg.guild_id = None;
        assert_eq!(Impersonation::from_message(&msg).avatar_url, expected);

        msg.author.avatar = None;
        assert_eq!(Impersonation::from_message(&msg).avatar_url, None);
    }

    #[test]
    fn card_is_edited_only_when_enrichment_shows_something_new() {
        let post = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/a/status/2",
            Author::new("A", "a"),
        );
        let mut after = post.clone();
        // Only the marker was cleared (e.g. a thread of one post): the card is not edited.
        after.thread_lookup = true;
        assert!(!card_changed(&post, &after, true));

        after.stats.views = Some(0);
        assert!(!card_changed(&post, &after, true));
        after.stats.views = Some(123);
        assert!(!card_changed(&post, &after, false));
        assert!(card_changed(&post, &after, true));
        after.stats.views = None;
        after.author.verified = true;
        assert!(card_changed(&post, &after, false));
        after.author.verified = false;
        after.thread_position = Some((2, 4));
        assert!(card_changed(&post, &after, true));

        let mut after = post.clone();
        let mut parent = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/b/status/1",
            Author::new("b", "b"),
        );
        let before = {
            let mut before = post.clone();
            before.reply_to = Some(Box::new(parent.clone()));
            before
        };
        parent.text = "text of the parent post".into();
        after.reply_to = Some(Box::new(parent));
        assert!(card_changed(&before, &after, true));
        assert!(!card_changed(&before, &before, true));

        // A late translation counts as a reason to update the card.
        let mut translated = post.clone();
        translated.text = "translated text".into();
        translated.translation = Some(Translation {
            source: Some("ja".into()),
        });
        assert!(card_changed(&post, &translated, true));
    }

    #[test]
    fn embed_card_source_keeps_spoiler_and_long_note() {
        let button = serde_json::json!([{"type": 1, "components": [
            {"type": 2, "style": 5, "label": "Amazon'da aç", "url": "https://www.amazon.com.tr/dp/B0HHDWB1JY"}
        ]}]);
        // Long note in the first embed, hidden card in the last one, no recorded link: the button
        // address is used.
        let long = "n".repeat(2500);
        let hidden = serde_json::json!({
            "content": "",
            "embeds": [{"description": long}, {"description": "||**Koltuk**\n3.599,00 TL||"}],
            "components": button,
        });
        let parsed = card_source(&hidden, None).expect("the card must be parsed");
        assert_eq!(parsed.platform, Platform::Amazon);
        assert!(parsed.original_url.contains("B0HHDWB1JY"));
        assert!(parsed.is_spoiler);
        assert_eq!(parsed.user_comment.as_deref(), Some(long.as_str()));

        // Short note in the message text; open card.
        let open = serde_json::json!({
            "content": "bak buna",
            "embeds": [{"title": "Koltuk", "description": "# 3.599,00 TL"}],
            "components": button,
        });
        let parsed = card_source(&open, Some("https://www.trendyol.com/a/b-p-1")).unwrap();
        assert_eq!(
            parsed.platform,
            Platform::Trendyol,
            "the recorded link comes first"
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(parsed.user_comment.as_deref(), Some("bak buna"));
    }

    #[test]
    fn card_source_recovers_link_comment_and_spoiler() {
        let card = serde_json::json!({"components": [
            {"type": 10, "content": "look at this"},
            {"type": 17, "components": [
                {"type": 10, "content": "||hidden text||"},
                {"type": 12, "items": [{"media": {"url": "https://a/b.png"}, "spoiler": true}]},
                {"type": 10, "content": "-# X • [Link](https://x.com/u/status/123) • Gönderen: <@5>"}
            ]}
        ]});
        let parsed = card_source(&card, None).expect("the card must be parsed");
        assert_eq!(parsed.platform, Platform::Twitter);
        assert!(parsed.original_url.contains("/status/123"));
        assert_eq!(parsed.user_comment.as_deref(), Some("look at this"));
        assert!(parsed.is_spoiler);

        let plain = serde_json::json!({"components": [{"type": 17, "components": [
            {"type": 10, "content": "metin"},
            {"type": 10, "content": "-# X • [Link](https://x.com/u/status/123)"}
        ]}]});
        let parsed = card_source(&plain, None).expect("the card must be parsed");
        assert_eq!(parsed.user_comment, None);
        assert!(!parsed.is_spoiler);
    }

    /// Custom cards have no `[Link](...)`: the link comes from the record. A Miniflux title points
    /// at the article itself (here a Reddit post); the card is still refreshed as a Miniflux card.
    #[test]
    fn card_source_prefers_the_stored_link_for_custom_cards() {
        let share = format!("https://miniflux.example.com/share/{}", "a".repeat(40));
        let card = serde_json::json!({"components": [{"type": 17, "components": [
            {"type": 10, "content": "### [Title](https://www.reddit.com/r/rust/comments/abc/x/)\n-# Feed"},
            {"type": 1, "components": [{"type": 2, "style": 5, "label": "Makaleyi aç", "url": share}]}
        ]}]});
        assert!(
            card_source(&card, None).is_none(),
            "a custom card has no [Link] line"
        );
        let parsed = card_source(&card, Some(&share)).expect("the recorded link must be used");
        assert_eq!(parsed.platform, Platform::Miniflux);

        let spotify = serde_json::json!({"components": [{"type": 17, "components": [
            {"type": 10, "content": "### [Song](https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC)"}
        ]}]});
        let parsed = card_source(
            &spotify,
            Some("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC"),
        )
        .expect("the recorded link must be used");
        assert_eq!(parsed.platform, Platform::Spotify);
    }

    #[test]
    fn edited_source_is_preserved() {
        let original = Message::default();
        let mut current = original.clone();
        assert!(unchanged_source(&original, &current));
        current.content.push_str("new description");
        assert!(!unchanged_source(&original, &current));
    }

    /// A message with a file must not be deleted even with DELETE_ORIGINAL on: the card does not
    /// carry the file.
    #[test]
    fn messages_with_files_are_never_deleted() {
        let mut msg = Message::default();
        assert!(!carries_files(&msg));
        msg.attachments = vec![
            serde_json::from_value(serde_json::json!({
                "id": "1", "filename": "foto.png", "size": 1, "url": "u", "proxy_url": "p"
            }))
            .unwrap(),
        ];
        assert!(carries_files(&msg));
        msg.attachments.clear();
        msg.sticker_items = vec![
            serde_json::from_value(serde_json::json!({
                "id": "1", "name": "s", "format_type": 1
            }))
            .unwrap(),
        ];
        assert!(carries_files(&msg));
    }

    /// The webhook wait must keep the 1 second target **by itself**: if the data phase ended within
    /// the target, webhook wait + the Discord POST budget cannot exceed the remaining budget.
    #[test]
    fn latency_budgets_fit_inside_the_one_second_target() {
        assert!(SEND_RESERVE < LATENCY_TARGET);
        for ms in [0, 300, 650, 750, 1_000, 2_000] {
            let data = Duration::from_millis(ms);
            assert!(webhook_wait(data) <= WEBHOOK_WARMUP_WAIT);
            if data + SEND_RESERVE <= LATENCY_TARGET {
                let full = data + webhook_wait(data) + SEND_RESERVE;
                assert!(
                    full <= LATENCY_TARGET,
                    "data {ms} ms + webhook + send exceeds the target: {} ms",
                    full.as_millis()
                );
            }
        }
    }

    /// The webhook wait shrinks with the remaining budget; a late data phase does not wait at all.
    #[test]
    fn webhook_wait_shrinks_with_the_remaining_budget() {
        let data = Duration::from_millis(650);
        assert_eq!(webhook_wait(Duration::ZERO), WEBHOOK_WARMUP_WAIT);
        assert!(webhook_wait(data) <= WEBHOOK_WARMUP_WAIT);
        assert!(
            webhook_wait(data) < webhook_wait(data / 2),
            "the wait must shrink as the data phase grows"
        );
        assert_eq!(webhook_wait(LATENCY_TARGET), Duration::ZERO);
        assert_eq!(webhook_wait(LATENCY_TARGET * 2), Duration::ZERO);
    }

    #[test]
    fn content_requirements_are_isolated_in_the_whole_post_cache_key() {
        let parsed = ParsedPost {
            platform: Platform::Twitter,
            original_url: "https://x.com/test/status/1".to_string(),
            is_spoiler: false,
            user_comment: None,
        };
        let full = EngineSettings::default();
        let mut minimal = full.clone();
        minimal.show_community_note = false;
        minimal.show_metrics = false;
        assert_ne!(
            post_cache_key(&parsed, &full),
            post_cache_key(&parsed, &minimal)
        );
        let minimal_key = post_cache_key(&parsed, &minimal);
        minimal.show_community_note = true;
        assert_ne!(minimal_key, post_cache_key(&parsed, &minimal));
        minimal.show_community_note = false;
        minimal.show_metrics = true;
        assert_ne!(minimal_key, post_cache_key(&parsed, &minimal));

        // A manually chosen fallback source (vx) does not share the main source's cache.
        let alternative = EngineSettings {
            x_alternative_source: true,
            ..EngineSettings::default()
        };
        assert_ne!(
            post_cache_key(&parsed, &full),
            post_cache_key(&parsed, &alternative)
        );
    }

    /// Bot output is recognized by structure alone, without a record; an AI reply or foreign
    /// webhook is not.
    #[tokio::test]
    async fn bot_output_is_recognised_without_any_registry_entry() {
        let bot_id = UserId::new(1);
        let user_id = UserId::new(2);
        let webhook_id = WebhookId::new(77);

        let card = components_v2_message_fixture(MessageId::new(9_001), bot_id, "", None);
        assert!(!is_native_message(card.id).await, "no record for this id");
        assert!(is_bot_output(&card, bot_id).await, "Components V2 card");

        // Classic embed of the Letterboxd follow feed: empty content, no record.
        let mut feed = message_fixture(MessageId::new(9_007), bot_id, "", None);
        feed.embeds = vec![serenity::all::Embed::default()];
        assert!(is_bot_output(&feed, bot_id).await, "bot embed'i");

        // An interaction response with text, such as a fun command.
        let mut command = message_fixture(MessageId::new(9_008), bot_id, "🎱 Evet.", None);
        command.interaction_metadata = Some(serde_json::from_value(serde_json::json!({
            "id": "1", "type": 2, "user": {"id": "2", "username": "u", "discriminator": "0", "avatar": null},
            "authorizing_integration_owners": {}
        })).expect("interaction metadata"));
        assert!(is_bot_output(&command, bot_id).await, "command response");

        // An unregistered webhook message (another integration) is not output; a recorded
        // impersonated card is.
        let foreign =
            components_v2_message_fixture(MessageId::new(9_002), user_id, "", Some(webhook_id));
        assert!(!is_bot_output(&foreign, bot_id).await);
        let recorded_id = MessageId::new(9_004);
        let recorded = message_fixture(recorded_id, user_id, "old format", Some(webhook_id));
        assert!(!is_bot_output(&recorded, bot_id).await);
        remember_author(recorded_id, ChannelId::new(5), user_id, String::new()).await;
        assert!(is_bot_output(&recorded, bot_id).await);

        // The bot's plain-text AI reply and a user message are not output (they must be able to
        // trigger the AI).
        let ai_reply = message_fixture(MessageId::new(9_005), bot_id, "Yes, you are right.", None);
        assert!(!is_bot_output(&ai_reply, bot_id).await);
        let user_message = message_fixture(MessageId::new(9_006), user_id, "", None);
        assert!(!is_bot_output(&user_message, bot_id).await);
    }

    /// In threads and forum posts the impersonation webhook lives in the **parent channel** and the
    /// message is sent with `thread_id`. Discord does not support creating webhooks in threads
    /// (forum posts are threads too), so the target must be the parent; otherwise the impersonated
    /// send is rejected.
    #[test]
    fn webhook_target_moves_threads_to_the_parent_channel() {
        let parent = ChannelId::new(100);
        let thread = ChannelId::new(200);

        for kind in [
            ChannelType::NewsThread,
            ChannelType::PublicThread,
            ChannelType::PrivateThread,
        ] {
            assert_eq!(
                WebhookTarget::new(thread, kind, Some(parent)),
                WebhookTarget {
                    channel_id: parent,
                    thread_id: Some(thread)
                },
                "in a thread the webhook must be in the parent channel ({kind:?})"
            );
        }

        // Forum posts arrive as `PublicThread`: webhook in the forum channel, message in the post.
        let forum = ChannelId::new(300);
        assert_eq!(
            WebhookTarget::new(thread, ChannelType::PublicThread, Some(forum)),
            WebhookTarget {
                channel_id: forum,
                thread_id: Some(thread)
            }
        );

        // Normal channels (text, announcement, category, forum, voice): the target channel itself.
        for kind in [
            ChannelType::Text,
            ChannelType::News,
            ChannelType::Category,
            ChannelType::Forum,
            ChannelType::Voice,
        ] {
            assert_eq!(
                WebhookTarget::new(parent, kind, Some(ChannelId::new(1))),
                WebhookTarget {
                    channel_id: parent,
                    thread_id: None
                },
                "a normal channel must be its own target ({kind:?})"
            );
        }

        // A thread with an unknown parent falls back to the channel itself.
        assert_eq!(
            WebhookTarget::new(thread, ChannelType::PublicThread, None),
            WebhookTarget {
                channel_id: thread,
                thread_id: None
            }
        );
    }

    /// Test message imitating a Discord gateway body.
    fn message_fixture(
        id: MessageId,
        author_id: UserId,
        content: &str,
        webhook_id: Option<WebhookId>,
    ) -> Message {
        serde_json::from_value(serde_json::json!({
            "id": id.get().to_string(),
            "channel_id": "5",
            "author": {
                "id": author_id.get().to_string(),
                "username": "Botgek",
                "discriminator": "0001",
                "avatar": null,
                "bot": true
            },
            "webhook_id": webhook_id.map(|id| id.get().to_string()),
            "content": content,
            "timestamp": "2026-09-27T12:00:00.000000+00:00",
            "edited_timestamp": null,
            "tts": false,
            "mention_everyone": false,
            "mentions": [],
            "mention_roles": [],
            "attachments": [],
            "embeds": [],
            "pinned": false,
            "type": 0
        }))
        .expect("the message must parse")
    }

    /// Test message with the Components V2 flag.
    fn components_v2_message_fixture(
        id: MessageId,
        author_id: UserId,
        content: &str,
        webhook_id: Option<WebhookId>,
    ) -> Message {
        let mut message = message_fixture(id, author_id, content, webhook_id);
        message.flags = Some(serenity::all::MessageFlags::from_bits_retain(
            v2::COMPONENTS_V2_FLAG,
        ));
        message
    }

    #[test]
    fn webhook_names_are_sanitized_for_discord_rules() {
        assert_eq!(sanitize_webhook_name("  Eray  "), "Eray");
        assert_eq!(sanitize_webhook_name("@eray"), "eray");
        assert_eq!(sanitize_webhook_name(""), "Botgek");
        assert_eq!(sanitize_webhook_name("   "), "Botgek");
        assert_eq!(sanitize_webhook_name("Discord Clyde"), "D!scord C!yde");
        assert_eq!(sanitize_webhook_name("DISCORD CLYDE"), "D!scord C!yde");
        assert_eq!(sanitize_webhook_name("everyone"), "Botgek");
        assert_eq!(sanitize_webhook_name("@here"), "Botgek");
        assert_eq!(sanitize_webhook_name("User#1234:dev`"), "User1234dev");
        assert_eq!(sanitize_webhook_name(&"a".repeat(120)).chars().count(), 80);
    }

    #[test]
    fn bot_cards_do_not_ping_the_sender() {
        let mut message = message_fixture(MessageId::new(1), UserId::new(42), "link", None);
        // When users mention themselves, Discord lists the author in `mentions`.
        message.mentions = vec![
            serde_json::from_value(serde_json::json!({
                "id": "42",
                "username": "eray",
                "discriminator": "0001",
                "avatar": null
            }))
            .expect("the user must parse"),
        ];

        // If the card is sent as the bot, the mention does not ping (it shows as plain `@user`).
        let tagged = card_allowed_mentions(&message, true).unwrap();
        assert_eq!(
            tagged["users"],
            serde_json::json!([]),
            "the sharer must not be pinged"
        );

        // With impersonation (webhook) there is no mention on the card → the list stays unchanged.
        let plain = card_allowed_mentions(&message, false).unwrap();
        assert_eq!(plain["users"], serde_json::json!(["42"]));
    }

    #[tokio::test]
    async fn remembered_authors_can_be_queried() {
        let message_id = MessageId::new(777);
        assert_eq!(original_author(message_id).await, None);
        remember_author(
            message_id,
            ChannelId::new(5),
            UserId::new(42),
            String::new(),
        )
        .await;
        assert_eq!(original_author(message_id).await, Some(UserId::new(42)));
        assert!(is_native_message(message_id).await);

        // Deleting the record also stops card recognition (used when Apps → Sil deletes a card).
        forget_author(message_id).await;
        assert_eq!(original_author(message_id).await, None);
        assert!(!is_native_message(message_id).await);
    }

    #[test]
    fn replies_keep_the_reply_context_instead_of_impersonating() {
        let mut engine = EngineSettings::default();

        assert!(
            should_impersonate(&engine, false),
            "impersonation is used when it is not a reply"
        );
        assert!(
            !should_impersonate(&engine, true),
            "a link posted as a reply is sent as the bot (a webhook cannot reply)"
        );

        // With the setting off, replies are impersonated too (the reply reference is lost).
        engine.impersonate_skip_replies = false;
        assert!(should_impersonate(&engine, true));

        // With impersonation off entirely, the message is always sent as the bot.
        engine.impersonate_user = false;
        assert!(!should_impersonate(&engine, false));
        assert!(!should_impersonate(&engine, true));
    }
}
