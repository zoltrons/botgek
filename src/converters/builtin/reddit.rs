//! Reddit post data.
//!
//! Data comes from Reddit's **OAuth API** (`oauth.reddit.com`): post title, selftext, score,
//! comment count, video/gallery media and crosspost data.
//!
//! Reddit blocks unauthenticated `.json` requests with `403` (a JS challenge), so the
//! **`installed_client`** OAuth flow is used: it needs no user permission or password, only a
//! public client id (redlib does the same). The token is cached in memory and renewed before it
//! expires. If authentication fails, the unauthenticated `www.reddit.com` path is tried (it works
//! on IPs that are not blocked); if that fails too, an error is returned.
//!
//! Reddit closed the `/comments/` JSON path to anonymous clients (encoded separators included), so
//! post data comes from `oauth.reddit.com/by_id/t3_{id}.json`. Context for comment links comes from
//! the Android GraphQL operation `PostComments`, see [`reddit_gql`].
//!
//! Video: the mp4 Reddit supplies (`fallback_url`, usually `CMAF_*.mp4`) is **video-only**; Reddit
//! keeps the audio in a separate stream. [`super::reddit_video`] merges both into one MP4 when
//! sending; if that fails the card goes out with the silent remote video. `secure_media` is
//! supported too (some posts have their media only there).

use crate::locale::Lang;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use tokio::sync::Mutex;
use tracing::debug;

use super::preview::meta_value;
use super::reddit_gql;
use super::{Author, BuiltinPost, LinkPreview, Media, MediaKind, REQUEST_TIMEOUT, Stats};
use crate::converters::parser::{ParsedPost, Platform};
use serde::de::DeserializeOwned;
use url::Url;

/// Reddit rejects `/by_id` and GraphQL requests that combine an `installed_client` token with a
/// browser User-Agent (Firefox, iOS Safari) with 403. The client id belongs to the Android app, so
/// its User-Agent is sent, as redlib does.
const REDDIT_USER_AGENT: &str = "Reddit/Version 2025.40.0/Build 2160000/Android 14";

/// Captures the post id in a permalink (`.../comments/{id}`).
static COMMENTS_ID_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"/comments/([A-Za-z0-9]+)").expect("valid reddit regex"));

/// Captures the post id in a `redd.it/{id}` short link.
static SHORT_ID_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"redd\.it/([A-Za-z0-9]+)").expect("valid reddit regex"));

static COMMENT_ID_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"/comments/[A-Za-z0-9]+/[^/?#]+/([A-Za-z0-9]+)")
        .expect("valid reddit comment regex")
});

/// Consecutive blank lines: Reddit's markdown collapses them into one paragraph gap, while Discord
/// draws each one (the old editor puts `\n\n\n\n` between paragraphs).
static BLANK_LINES_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n(?:[ \t]*\n){2,}").expect("valid blank line regex"));

/// Custom emoji code in a Reddit flair (`:br1:`, `:discussion:`).
static FLAIR_EMOJI_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":[A-Za-z][A-Za-z0-9_-]*:").expect("valid flair emoji regex"));

/// Embedded media placeholder in a comment: `![video](hnvft7osm54i1)`, `![gif](giphy|id)`. The id
/// is not an address and would show as raw text in Discord; the media goes into the card
/// separately.
static INLINE_MEDIA_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!\[(?:img|video|gif)\]\([^)\s/:]+\)").expect("valid embedded media regex")
});

/// Markdown link whose label is an address too: `[https://a.com/x\_y](https://a.com/x_y)`. Discord
/// does not render a masked link with an address as label; it shows the escaped raw text.
static URL_LABEL_LINK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[https?://[^\]\s]*\]\((https?://[^)\s]+)\)").expect("valid address link regex")
});

/// Makes post/comment text look in Discord as it does on Reddit.
fn reddit_text(text: &str) -> String {
    let text = BLANK_LINES_REGEX.replace_all(text.trim(), "\n\n");
    URL_LABEL_LINK_REGEX.replace_all(&text, "$1").into_owned()
}

/// Total time for the external link preview.
///
/// The preview is fetched **after** the card is sent ([`enrich`]) and the card is edited in place,
/// so slow sites get some time as well. On timeout the line keeps the domain name.
const LINK_PREVIEW_TIMEOUT: Duration = Duration::from_secs(3);
/// Title limit of the external link line (a single line, like Discord's built-in preview).
const LINK_PREVIEW_TITLE_LIMIT: usize = 180;
/// Limit of the domain label.
const LINK_PREVIEW_SITE_LIMIT: usize = 80;

//
// OAUTH (installed_client)
//

/// Reddit's **public** OAuth client id (the Android app id that redlib uses too). The
/// `installed_client` flow asks for no user permission or password. Can be replaced with your own
/// app's id through `REDDIT_CLIENT_ID` in `.env`.
#[cfg(test)]
pub const DEFAULT_CLIENT_ID: &str = crate::config::DEFAULT_REDDIT_CLIENT_ID;

/// Token endpoint and OAuth API base.
const OAUTH_TOKEN_URL: &str = "https://www.reddit.com/api/v1/access_token";
const OAUTH_API_BASE: &str = "https://oauth.reddit.com";
/// The `installed_client` flow requires a `device_id`; the "do not track" value is accepted.
const OAUTH_DEVICE_ID: &str = "DO_NOT_TRACK_THIS_DEVICE";
/// The token is renewed this long before it expires.
pub(crate) const TOKEN_REFRESH_MARGIN: Duration = Duration::from_secs(600);

/// OAuth token kept in memory (renewed on expiry).
#[derive(Debug, Clone)]
struct TokenEntry {
    token: String,
    expires_at: Instant,
}

/// Process-wide token cache: not every post requests a new token.
static TOKEN: LazyLock<Mutex<Option<TokenEntry>>> = LazyLock::new(|| Mutex::new(None));
/// Earliest retry after a failed token request.
static TOKEN_RETRY_AFTER: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));
/// When the token endpoint is down, Reddit conversions must not queue on the same lock and each
/// wait for the timeout: the failure is remembered for this long and the unauthenticated path is
/// used directly.
const TOKEN_FAILURE_BACKOFF: Duration = Duration::from_secs(60);

/// base64 for `Basic` authentication.
fn base64_ascii(input: &str) -> String {
    crate::utils::base64_encode(input.as_bytes())
}

/// Returns a bearer token through the `installed_client` flow (no network request if the cache is
/// fresh).
///
/// Any error returns `None`; the caller falls back to the unauthenticated path.
pub(crate) async fn oauth_token(client: &reqwest::Client, client_id: &str) -> Option<String> {
    // With a fresh token the renewal lock is never awaited.
    if let Some(token) = cached_token().await {
        return Some(token);
    }
    let _refresh = super::coordination::lock("reddit:oauth".into()).await;
    // Another call may have obtained the token, or just failed, while this one waited for the lock.
    if let Some(token) = cached_token().await {
        return Some(token);
    }
    if TOKEN_RETRY_AFTER
        .lock()
        .await
        .is_some_and(|retry_after| Instant::now() < retry_after)
    {
        return None;
    }
    let token = request_token(client, client_id).await;
    *TOKEN_RETRY_AFTER.lock().await = token
        .is_none()
        .then(|| Instant::now() + TOKEN_FAILURE_BACKOFF);
    token
}

async fn cached_token() -> Option<String> {
    TOKEN
        .lock()
        .await
        .as_ref()
        .filter(|entry| Instant::now() < entry.expires_at)
        .map(|entry| entry.token.clone())
}

/// Gets a new token from the endpoint and caches it; any error returns `None`.
async fn request_token(client: &reqwest::Client, client_id: &str) -> Option<String> {
    // In the `installed_client` flow the client id is the Basic username and the password is empty.
    let credentials = base64_ascii(&format!("{client_id}:"));
    let body = format!(
        "grant_type=https%3A%2F%2Foauth.reddit.com%2Fgrants%2Finstalled_client&device_id={OAUTH_DEVICE_ID}"
    );

    let response = client
        .post(OAUTH_TOKEN_URL)
        .header("authorization", format!("Basic {credentials}"))
        .header("user-agent", REDDIT_USER_AGENT)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "*/*")
        .timeout(REQUEST_TIMEOUT)
        .body(body)
        .send()
        .await;

    let response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            debug!("Reddit OAuth token request rejected: {}", response.status());
            return None;
        }
        Err(err) => {
            debug!("Reddit OAuth token request failed: {err}");
            return None;
        }
    };

    let json: serde_json::Value = read_json_response(response, OAUTH_TOKEN_URL).await.ok()?;
    let token = json.get("access_token")?.as_str()?.to_string();
    let expires_in = json
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(3_600);
    let lifetime = Duration::from_secs(expires_in).saturating_sub(TOKEN_REFRESH_MARGIN);

    let mut guard = TOKEN.lock().await;
    *guard = Some(TokenEntry {
        token: token.clone(),
        expires_at: Instant::now() + lifetime,
    });
    debug!(
        "Reddit OAuth token obtained (valid for {} s)",
        lifetime.as_secs()
    );

    Some(token)
}

/// Fetches the post from Reddit: **OAuth** first (`oauth.reddit.com`, bearer token), then the
/// unauthenticated `www.reddit.com` path.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    client_id: &str,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    // A share link can lead to a comment: the comment id is read from the resolved permalink too.
    let url = resolve_permalink(client, &parsed.original_url).await?;
    let id = post_id_from_url(&url).ok_or_else(|| {
        format!(
            "Reddit post id could not be resolved: {}",
            parsed.original_url
        )
    })?;
    let comment_id = comment_id_from_url(&url);
    let query = comments_query(comment_id);

    // 1) OAuth: post data from `/by_id`, comment context from GraphQL, because Reddit closed the
    // `/comments/`
    //    JSON path to anonymous clients.
    if let Some(token) = oauth_token(client, client_id).await {
        let url = by_id_url(&id);
        match get_json_with_bearer::<RedditListing>(client, &url, &token).await {
            Ok(listing) => match listings_to_post(&[listing], None, lang) {
                Ok(mut post) => {
                    if let Some(comment_id) = comment_id {
                        post = graph_reply_card(client, post, &token, &id, comment_id, lang).await;
                    }
                    prefill_link_preview(&mut post);
                    return Ok(post);
                }
                Err(err) => debug!("Reddit OAuth response unusable ({id}): {err}"),
            },
            Err(err) => debug!("Reddit OAuth request failed ({id}): {err}"),
        }
    }

    // 2) Unauthenticated path: works on IPs that are not blocked (e.g. a home connection).
    let url = format!("https://www.reddit.com/comments/{id}.json?{query}");
    let listings: Vec<RedditListing> = get_reddit_json(client, &url).await?;
    let mut post = listings_to_post(&listings, comment_id, lang)?;
    prefill_link_preview(&mut post);
    Ok(post)
}

/// Address of the post metadata: `/by_id` returns a single `t3` list.
///
/// Unlike `/comments/{id}`, this endpoint is open to anonymous OAuth clients; it has the same post
/// fields (`selftext`, media, crosspost).
fn by_id_url(id: &str) -> String {
    format!("{OAUTH_API_BASE}/by_id/t3_{id}.json?raw_json=1")
}

/// Turns a comment link into a reply card with the comment from GraphQL.
///
/// Returns the post card if the comment is not found or the GraphQL request fails.
async fn graph_reply_card(
    client: &reqwest::Client,
    post: BuiltinPost,
    token: &str,
    post_id: &str,
    comment_id: &str,
    lang: Lang,
) -> BuiltinPost {
    let comments =
        reddit_gql::comments(client, token, REDDIT_USER_AGENT, post_id, Some(comment_id)).await;
    let Some(comment) = comments.iter().find(|comment| comment.id == comment_id) else {
        debug!("Reddit comment not found ({post_id}/{comment_id})");
        return post;
    };
    // A deleted parent comment is missing from the list: the card then looks like a direct reply to
    // the post.
    let parent = comment
        .parent_id
        .as_deref()
        .and_then(|id| comments.iter().find(|comment| comment.id == id));
    // Videos are resolved only for the two comments shown on the card (the list can have 200).
    let (media, parent_media) = tokio::join!(
        reddit_gql::playable(client, &comment.media),
        reddit_gql::playable(client, parent.map_or(&[][..], |parent| &parent.media)),
    );
    let comment = gql_comment(comment, media);
    let parent = parent.map(|parent| gql_comment(parent, parent_media));
    reply_card(&comment, parent.as_ref(), post, lang)
}

fn gql_comment(comment: &reddit_gql::Comment, inline_media: Vec<Media>) -> RedditPost {
    RedditPost {
        id: Some(comment.id.clone()),
        author: Some(comment.author.clone()),
        body: Some(comment.body.clone()),
        score: comment.score,
        permalink: comment.permalink.clone(),
        created_utc: comment.created_at.map(|t| t as f64),
        inline_media,
        ..Default::default()
    }
}

/// Query of the comment list; `raw_json=1` is always present because text fields are not
/// HTML-decoded again.
///
/// A comment link asks for `comment` + `context=0`: even a comment outside the default first 20
/// then arrives as the root of `listings[1]`.
fn comments_query(comment_id: Option<&str>) -> String {
    match comment_id {
        Some(comment_id) => {
            format!("raw_json=1&depth=2&limit=20&comment={comment_id}&context=0")
        }
        None => "raw_json=1&depth=2&limit=20".to_string(),
    }
}

/// Turns the JSON post list into a card (for a crosspost the actual content is in the parent post).
fn listings_to_post(
    listings: &[RedditListing],
    comment_id: Option<&str>,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let post = listings
        .first()
        .and_then(|listing| listing.data.children.first())
        .map(|child| &child.data)
        .ok_or_else(|| "Reddit post not found".to_string())?;

    let content = post
        .crosspost_parent_list
        .as_deref()
        .and_then(|parents| parents.first())
        .unwrap_or(post);

    let built = reddit_to_post(post, content, lang);
    Ok(match comment_id.and_then(|id| find_comment(listings, id)) {
        Some(comment) => reply_card(comment, None, built, lang),
        None => built,
    })
}

/// Returns the link as is if it contains the post id; otherwise (mobile share link) follows
/// redirects to the permalink.
async fn resolve_permalink(client: &reqwest::Client, original_url: &str) -> Result<String, String> {
    // 1) Id in the address (normal links and short links).
    if post_id_from_url(original_url).is_some() {
        return Ok(original_url.to_string());
    }

    // 2) Mobile share link (`/r/{sub}/s/{code}`): Reddit only redirects to the target address. The
    // link is
    //    requested with a browser User-Agent and the id is read from the final permalink (as
    //    fxreddit and redlib
    //    do).
    let response = client
        .get(original_url)
        .header("user-agent", REDDIT_USER_AGENT)
        .header(
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Reddit share link not resolved ({original_url}): {e}"))?;

    if !response.status().is_success() {
        return Err(format!(
            "Unexpected status code ({original_url}): {}",
            response.status()
        ));
    }

    Ok(response.url().to_string())
}

/// Returns the post id if the address contains it: normal `/r/.../comments/{id}` links
/// (`COMMENTS_ID_REGEX`) and `redd.it/{id}` short links (`SHORT_ID_REGEX`).
fn post_id_from_url(original_url: &str) -> Option<String> {
    if let Some(id) = COMMENTS_ID_REGEX
        .captures(original_url)
        .and_then(|c| c.get(1))
    {
        return Some(id.as_str().to_string());
    }
    SHORT_ID_REGEX
        .captures(original_url)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// Short post path carried in an interaction button (`custom_id` ≤ 100): `comments/{id}`, or
/// `comments/{id}/_/{comment}` for a comment. `parse_message` and [`fetch`] resolve it like a
/// permalink.
pub(super) fn compact_path(url: &str) -> Option<String> {
    let id = post_id_from_url(url)?;
    Some(match comment_id_from_url(url) {
        Some(comment) => format!("comments/{id}/_/{comment}"),
        None => format!("comments/{id}"),
    })
}

fn comment_id_from_url(original_url: &str) -> Option<&str> {
    COMMENT_ID_REGEX
        .captures(original_url)
        .and_then(|captures| captures.get(1))
        .map(|match_| match_.as_str())
}

/// Finds only the requested direct comment in the bounded comments listing. Reddit replies are
/// represented as nested `replies.data.children`; no extra request or unbounded traversal occurs.
fn find_comment<'a>(listings: &'a [RedditListing], comment_id: &str) -> Option<&'a RedditPost> {
    listings
        .iter()
        .flat_map(|listing| listing.data.children.iter())
        .find_map(|child| find_comment_in_post(&child.data, comment_id, 0))
}

fn find_comment_in_post<'a>(
    post: &'a RedditPost,
    comment_id: &str,
    depth: usize,
) -> Option<&'a RedditPost> {
    if depth > 4 {
        return None;
    }
    if post.id.as_deref() == Some(comment_id) && post.body.is_some() {
        return Some(post);
    }
    post.replies
        .as_ref()
        .and_then(RedditReplies::listing)
        .and_then(|data| {
            data.children
                .iter()
                .find_map(|child| find_comment_in_post(&child.data, comment_id, depth + 1))
        })
}

/// Reply card for a comment link: the card is the comment itself, the quote holds the replied-to
/// comment and below it the post (with its title). Without comment text (deleted) the post card is
/// returned.
fn reply_card(
    comment: &RedditPost,
    parent: Option<&RedditPost>,
    post: BuiltinPost,
    lang: Lang,
) -> BuiltinPost {
    let Some(mut card) = comment_post(comment, lang) else {
        return post;
    };
    // The quote shows only the post's title (its media goes to the gallery), so the body does not
    // drown the reply.
    let mut post = post;
    post.text = post
        .title
        .take()
        .filter(|title| !title.is_empty())
        .map(|title| format!("**{title}**"))
        .unwrap_or_default();
    card.sensitive = post.sensitive;
    card.source_spoiler = post.source_spoiler;
    let replied = match parent.and_then(|parent| comment_post(parent, lang)) {
        Some(mut parent) => {
            parent.sensitive = post.sensitive;
            parent.source_spoiler = post.source_spoiler;
            parent.quote = Some(Box::new(post));
            parent
        }
        None => post,
    };
    card.extra_label = Some(format!(
        "{} • {}",
        lang.pick("Yanıt", "Reply"),
        replied.author.name
    ));
    card.quote = Some(Box::new(replied));
    card
}

/// Turns a comment into the card model; `None` for a deleted/removed comment.
fn comment_post(comment: &RedditPost, lang: Lang) -> Option<BuiltinPost> {
    let body = comment
        .body
        .as_deref()
        .map(str::trim)
        .filter(|body| !body.is_empty() && *body != "[removed]" && *body != "[deleted]")?;
    let mut card = reddit_to_post(comment, comment, lang);
    card.text = reddit_text(body);
    // The placeholder is removed only if the media went into the card; the unauthenticated JSON
    // path has none.
    if card.media.is_empty() && !comment.inline_media.is_empty() {
        card.text = reddit_text(&INLINE_MEDIA_REGEX.replace_all(body, ""));
        card.media.clone_from(&comment.inline_media);
    }
    Some(card)
}

/// Unauthenticated JSON request. The browser-like User-Agent tries to avoid Reddit's 403 for bot
/// requests (on blocked IPs OAuth takes over).
async fn get_reddit_json<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, String> {
    crate::telemetry::track_http(crate::telemetry::HttpHost::Reddit, async {
        let response = client
            .get(url)
            .header("user-agent", REDDIT_USER_AGENT)
            .header("accept", "application/json")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("Request failed ({url}): {e}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "Unexpected status code ({url}): {}",
                response.status()
            ));
        }

        read_json_response(response, url).await
    })
    .await
}

/// OAuth API request (`Authorization: bearer`).
pub(super) async fn get_json_with_bearer<T: DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
    token: &str,
) -> Result<T, String> {
    crate::telemetry::track_http(crate::telemetry::HttpHost::Reddit, async {
        let response = client
            .get(url)
            .header("authorization", format!("bearer {token}"))
            .header("user-agent", REDDIT_USER_AGENT)
            .header("accept", "application/json")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("OAuth request failed ({url}): {e}"))?;

        let status = response.status();
        if matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            invalidate_token(token).await;
        }
        if !status.is_success() {
            return Err(format!("Unexpected status code ({url}): {status}"));
        }

        read_json_response(response, url).await
    })
    .await
}

/// Drops a token Reddit rejected from the cache; otherwise every request would be rejected until it
/// expires (≈1 hour).
///
/// Only the rejected token is removed: if another request obtained a new one meanwhile, it is kept.
async fn invalidate_token(token: &str) {
    let mut guard = TOKEN.lock().await;
    if guard.as_ref().is_some_and(|entry| entry.token == token) {
        *guard = None;
        debug!("Reddit OAuth token rejected; it will be renewed on the next request");
    }
}

/// Reads the response body up to the limit and parses it directly into `T` (no intermediate `Value`
/// tree).
async fn read_json_response<T: DeserializeOwned>(
    response: reqwest::Response,
    url: &str,
) -> Result<T, String> {
    let text = super::read_limited_text(response, url).await?;
    serde_json::from_str(&text).map_err(|e| format!("JSON parsing failed ({url}): {e}"))
}

fn reddit_to_post(post: &RedditPost, content: &RedditPost, lang: Lang) -> BuiltinPost {
    // Deleted accounts arrive as `[deleted]` (or not at all): no profile link is built, or the card
    // would point at a broken address like `reddit.com/user/[deleted]`.
    let author_name = content
        .author
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "[deleted]");
    let mut author = Author::new(
        author_name.map_or_else(|| "u/[deleted]".to_string(), |name| format!("u/{name}")),
        String::new(),
    );
    author.profile_url = author_name.map(|name| format!("https://www.reddit.com/user/{name}"));

    let permalink = content
        .permalink
        .clone()
        .or_else(|| post.permalink.clone())
        .unwrap_or_default();
    let url = if permalink.is_empty() {
        format!(
            "https://www.reddit.com/comments/{}",
            post.id.clone().unwrap_or_default()
        )
    } else {
        format!("https://www.reddit.com{permalink}")
    };

    let mut built = BuiltinPost::new(Platform::Reddit, url, author);
    built.title = content
        .title
        .clone()
        .or_else(|| post.title.clone())
        .map(|title| title.trim().to_string());
    built.text = content
        .selftext
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty() && *text != "[removed]" && *text != "[deleted]")
        .map(reddit_text)
        .unwrap_or_default();
    // Captions of gallery images go into the card: the gallery component carries only images, so
    // captions are appended to the text with numbers. The number is the position of the image on
    // the card (caption and media come from the same pass).
    let (media, captions) = reddit_media(content);
    if captions.iter().any(|caption| !caption.is_empty()) {
        if !built.text.is_empty() {
            built.text.push_str("\n\n");
        }
        let heading = lang.pick("Görsel açıklamaları", "Image captions");
        built.text.push_str(&format!("**{heading}**"));
        for (index, caption) in captions.iter().enumerate() {
            if caption.is_empty() {
                continue;
            }
            built.text.push_str(&format!("\n{}. {caption}", index + 1));
        }
    }
    built.created_at = content
        .created_utc
        .and_then(|secs| (secs > 0.0).then_some(secs as i64));
    // On a crosspost the mark can also be on the share itself (a post moved to an NSFW community).
    built.sensitive = [content, post].iter().any(|p| p.over_18 == Some(true));
    built.source_spoiler = [content, post].iter().any(|p| p.spoiler == Some(true));
    built.stats = Stats {
        replies: content.num_comments.unwrap_or(0),
        reposts: 0,
        likes: content
            .score
            .or(content.ups)
            .map_or(0, |score| score.max(0) as u64),
        quotes: 0,
        views: None,
    };
    built.media = media;
    if built.media.is_empty()
        && let Some(redgifs_url) = redgifs_source_url(content).and_then(|url| redgifs_link(&url))
    {
        built.link_preview = Some(LinkPreview {
            url: redgifs_url,
            title: built.title.clone(),
            description: (!built.text.is_empty()).then(|| built.text.clone()),
            image: preview_image(content),
            site_name: Some("Redgifs".to_string()),
        });
    }
    // External link line: Discord's built-in Reddit preview shows the external link as a single
    // `Site | Title` line. Title/site are filled in the **async** layer (`fetch`) from the target
    // page (OG); only the address is marked here. `image` is **left empty on purpose**: no extra
    // image is wanted on the card. For news links the only media is the article's thumbnail
    // (`preview`): the line is still added.
    let only_preview_thumbnail = built.media.len() == 1
        && preview_image(content).is_some_and(|thumb| built.media[0].url == thumb);
    if (built.media.is_empty() || only_preview_thumbnail)
        && built.link_preview.is_none()
        && let Some(url) = external_link_url(content)
    {
        built.link_preview = Some(LinkPreview {
            url,
            ..Default::default()
        });
    }
    built.extra_label = reddit_extra_label(content);

    built
}

/// Extra info line such as `r/rust • Discussion`.
fn reddit_extra_label(post: &RedditPost) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(subreddit) = post.subreddit_name_prefixed.as_deref() {
        parts.push(subreddit.to_string());
    }
    // Flair emojis arrive as `:code:` in the text; Discord cannot draw them.
    if let Some(flair) = post.link_flair_text.as_deref() {
        let flair = FLAIR_EMOJI_REGEX.replace_all(flair, " ");
        let flair = flair.split_whitespace().collect::<Vec<_>>().join(" ");
        if !flair.is_empty() {
            parts.push(flair);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" • "))
    }
}

/// Extracts the post media: gallery > Redgifs > video > direct image > preview image.
///
/// The second value holds the gallery captions (in media order; empty without a gallery).
fn reddit_media(post: &RedditPost) -> (Vec<Media>, Vec<String>) {
    if post.is_gallery.unwrap_or(false) {
        let (media, captions): (Vec<Media>, Vec<String>) = gallery(post).into_iter().unzip();
        if !media.is_empty() {
            return (media, captions);
        }
    }
    (single_media(post).into_iter().collect(), Vec::new())
}

/// The single media of a post that is not a gallery.
fn single_media(post: &RedditPost) -> Option<Media> {
    if let Some(media) = redgifs_media(post) {
        return Some(media);
    }

    // The video can be under `media` **or** `secure_media` (fxreddit reads both too; some posts
    // have it only in `secure_media`).
    let reddit_video = post
        .media
        .as_ref()
        .or(post.secure_media.as_ref())
        .and_then(|media| media.reddit_video.as_ref());
    if let Some(video) = reddit_video
        && let Some(url) = video.fallback_url.as_deref()
    {
        return Some(Media {
            alt: None,
            kind: MediaKind::Video,
            url: unescape_url(url),
            poster: preview_image(post),
            width: video.width,
            height: video.height,
            duration: video.duration,
        });
    }

    let source = preview_source(post);
    if let Some(url) = direct_image_url(post) {
        return Some(Media {
            alt: None,
            kind: MediaKind::Image,
            url,
            poster: None,
            width: source.and_then(|source| source.width),
            height: source.and_then(|source| source.height),
            duration: None,
        });
    }

    preview_image(post).map(|url| Media {
        alt: None,
        kind: MediaKind::Image,
        url,
        poster: None,
        width: None,
        height: None,
        duration: None,
    })
}

/// Redgifs embeds are accepted only from the service's HTTPS host family. Page links become a
/// canonical link preview; direct mp4/HLS URLs already present in the payload can be rendered.
fn redgifs_media(post: &RedditPost) -> Option<Media> {
    // `media` or `secure_media`: the cover image comes from the same source as the video.
    [post.media.as_ref(), post.secure_media.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|media| media.redgifs.as_ref().or(media.oembed.as_ref()))
        .find_map(|embed| {
            let candidate = embed
                .video_url
                .as_deref()
                .or(embed.url.as_deref())
                .or(embed.hls_url.as_deref())?;
            Some(Media {
                alt: None,
                kind: MediaKind::Video,
                url: allowed_redgifs_asset(candidate)?,
                poster: embed.thumbnail_url.clone(),
                width: None,
                height: None,
                duration: None,
            })
        })
}

fn redgifs_source_url(post: &RedditPost) -> Option<String> {
    post.url_overridden_by_dest.clone().or_else(|| {
        post.media
            .as_ref()
            .and_then(|media| media.oembed.as_ref())
            .and_then(|media| media.url.clone())
    })
}

fn redgifs_link(raw: &str) -> Option<String> {
    let url = super::https_url_on(raw, &["redgifs.com"])?;
    if !matches!(url.host_str(), Some("redgifs.com" | "www.redgifs.com")) {
        return None;
    }
    let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
    let kind = segments.next()?;
    if !kind.eq_ignore_ascii_case("watch") && !kind.eq_ignore_ascii_case("ifr") {
        return None;
    }
    let id = segments.next()?;
    if id.is_empty()
        || !id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return None;
    }
    Some(format!("https://www.redgifs.com/watch/{id}"))
}

/// Reddit videos are always downloaded, so this check decides which host the server contacts: it
/// returns the parsed (canonical) address, not the raw text.
fn allowed_redgifs_asset(raw: &str) -> Option<String> {
    let url = super::https_url_on(raw, &["redgifs.com"])?;
    let path = url.path().to_ascii_lowercase();
    [".mp4", ".m3u8", ".webm"]
        .iter()
        .any(|ext| path.ends_with(ext))
        .then(|| url.to_string())
}

/// The post's **external** target address: outside Reddit and `http(s)`.
///
/// Reddit's own pages (comment/gallery links) do not count; addresses handled as media are already
/// in the gallery.
fn external_link_url(post: &RedditPost) -> Option<String> {
    let raw = post.url_overridden_by_dest.as_deref()?.trim();
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let is_reddit = host == "reddit.com"
        || host.ends_with(".reddit.com")
        || host == "redd.it"
        || host.ends_with(".redd.it");
    // A user-supplied address goes into `[label](url)` on the card: without escaping `)`/`[`/`]`
    // the link would break or a fake masked link could be injected.
    (!is_reddit).then(|| super::preview::link_url(&url))
}

/// Domain of the address (without `www.`); `None` if it cannot be parsed.
fn host_label(raw: &str) -> Option<String> {
    let host = Url::parse(raw)
        .ok()?
        .host_str()?
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// The first card shows the external link line with the domain name; the empty site name marks a
/// preview that has not been fetched yet ([`needs_enrichment`]).
fn prefill_link_preview(post: &mut BuiltinPost) {
    if let Some(preview) = post.link_preview.as_mut()
        && preview.title.is_none()
        && preview.site_name.is_none()
    {
        preview.title = host_label(&preview.url);
    }
}

/// Is the title of the external link line still missing? (A Redgifs line comes with a site name.)
pub fn needs_enrichment(post: &BuiltinPost) -> bool {
    post.link_preview
        .as_ref()
        .is_some_and(|preview| preview.site_name.is_none() && !preview.url.is_empty())
}

/// Fetches the title and site name of the external link after the card is sent.
pub async fn enrich(post: &BuiltinPost) -> Option<BuiltinPost> {
    if !needs_enrichment(post) {
        return None;
    }
    let mut enriched = post.clone();
    fill_link_preview(&mut enriched).await;
    Some(enriched)
}

/// Fills the title/site of the external link line from the target page's OG data.
///
/// Limited by [`LINK_PREVIEW_TIMEOUT`]. A failed preview is not an error: the line falls back to
/// the domain name (`v2::link_preview_component`), so the link stays visible.
async fn fill_link_preview(post: &mut BuiltinPost) {
    let Some(url) = post
        .link_preview
        .as_ref()
        .map(|preview| preview.url.clone())
        .filter(|url| !url.is_empty())
    else {
        return;
    };

    let host = host_label(&url);
    let graph =
        match tokio::time::timeout(LINK_PREVIEW_TIMEOUT, super::safe_http::preview(&url)).await {
            Ok(Ok((_final_url, html))) => Some(super::opengraph::parse_open_graph(&html)),
            Ok(Err(err)) => {
                debug!("External link preview could not be fetched ({url}): {err}");
                None
            }
            Err(_elapsed) => {
                debug!(
                    "External link preview did not arrive within {} ms: {url}",
                    LINK_PREVIEW_TIMEOUT.as_millis()
                );
                None
            }
        };

    let Some(preview) = post.link_preview.as_mut() else {
        return;
    };
    preview.site_name = graph
        .as_ref()
        .and_then(|graph| meta_value(graph.site_name.clone(), LINK_PREVIEW_SITE_LIMIT))
        .or_else(|| host.clone());
    // Without a title, fall back to the domain name: the line is still shown.
    preview.title = graph
        .and_then(|graph| meta_value(graph.title, LINK_PREVIEW_TITLE_LIMIT))
        .or(host);
}

/// Returns `url_overridden_by_dest` if it is a direct image file.
fn direct_image_url(post: &RedditPost) -> Option<String> {
    let url = post.url_overridden_by_dest.as_deref()?;
    let path = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    let is_image = [".jpg", ".jpeg", ".png", ".webp", ".gif"]
        .iter()
        .any(|ext| path.ends_with(ext));
    is_image.then(|| unescape_url(url))
}

/// `preview.images[0].source`: the preview image and its dimensions.
fn preview_source(post: &RedditPost) -> Option<&RedditImageSource> {
    post.preview
        .as_ref()?
        .images
        .as_ref()?
        .first()?
        .source
        .as_ref()
}

/// `preview.images[0].source.url` (with the HTML-escaped `&amp;` decoded).
fn preview_image(post: &RedditPost) -> Option<String> {
    preview_source(post)?.url.as_deref().map(unescape_url)
}

/// Gallery items in card order: (media, caption; `""` without one).
///
/// The order is `gallery_data.items`; otherwise the **sorted** `media_metadata` keys (`HashMap`
/// order changes on every run). The caption is `gallery_data.items[i].caption`, or else
/// `media_metadata[id].caption`. Media and caption come from the same pass, so an unusable item
/// (e.g. a failed upload) does not shift the caption numbers.
fn gallery(post: &RedditPost) -> Vec<(Media, String)> {
    let Some(metadata) = post.media_metadata.as_ref() else {
        return Vec::new();
    };
    let order: Vec<(&str, Option<&str>)> = if let Some(items) = post
        .gallery_data
        .as_ref()
        .and_then(|data| data.items.as_ref())
    {
        items
            .iter()
            .filter_map(|item| Some((item.media_id.as_deref()?, item.caption.as_deref())))
            .collect()
    } else {
        let mut ids: Vec<&str> = metadata.keys().map(String::as_str).collect();
        ids.sort_unstable();
        ids.into_iter().map(|id| (id, None)).collect()
    };

    order
        .into_iter()
        .filter_map(|(media_id, item_caption)| {
            let meta = metadata.get(media_id)?;
            let media = gallery_item_to_media(meta)?;
            Some((
                media,
                clean_caption(item_caption.or(meta.caption.as_deref())),
            ))
        })
        .collect()
}

/// Prepares a caption for the card: empty/blank input becomes `""`.
///
/// HTML entities are not decoded: `raw_json=1` already did that, and decoding again would turn a
/// literal `&lt;` in the text into `<`.
fn clean_caption(caption: Option<&str>) -> String {
    caption
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_default()
}

fn gallery_item_to_media(item: &MediaMeta) -> Option<Media> {
    let source = item.s.as_ref()?;

    // Animated images (gif) are also available as mp4.
    if item.e.as_deref() == Some("AnimatedImage")
        && let Some(mp4) = source.mp4.as_deref()
    {
        return Some(Media {
            alt: None,
            kind: MediaKind::Gif,
            url: unescape_url(mp4),
            poster: source.u.as_deref().map(unescape_url),
            width: source.x,
            height: source.y,
            duration: None,
        });
    }

    Some(Media {
        alt: None,
        kind: MediaKind::Image,
        url: unescape_url(source.u.as_deref()?),
        poster: None,
        width: source.x,
        height: source.y,
        duration: None,
    })
}

// JSON model

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditListing {
    data: RedditListingData,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditListingData {
    children: Vec<RedditChild>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditChild {
    data: RedditPost,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditPost {
    id: Option<String>,
    title: Option<String>,
    selftext: Option<String>,
    /// Comment bodies share the listing item model with posts.
    body: Option<String>,
    author: Option<String>,
    subreddit_name_prefixed: Option<String>,
    link_flair_text: Option<String>,
    permalink: Option<String>,
    url_overridden_by_dest: Option<String>,
    /// Comment scores are often negative; with `u64` a single one would break parsing of the whole
    /// response.
    score: Option<i64>,
    ups: Option<i64>,
    num_comments: Option<u64>,
    created_utc: Option<f64>,
    over_18: Option<bool>,
    spoiler: Option<bool>,
    is_gallery: Option<bool>,
    gallery_data: Option<GalleryData>,
    media_metadata: Option<HashMap<String, MediaMeta>>,
    media: Option<RedditMedia>,
    /// Some posts have the video only here (fxreddit reads it too).
    secure_media: Option<RedditMedia>,
    preview: Option<RedditPreview>,
    crosspost_parent_list: Option<Vec<RedditPost>>,
    replies: Option<RedditReplies>,
    /// Media embedded in the comment text (GraphQL `richtextMedia`); not in the JSON.
    #[serde(skip)]
    inline_media: Vec<Media>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RedditReplies {
    Listing { data: Option<RedditListingData> },
    Empty(serde::de::IgnoredAny),
}

impl RedditReplies {
    fn listing(&self) -> Option<&RedditListingData> {
        match self {
            Self::Listing { data } => data.as_ref(),
            // For comments without replies Reddit sends `replies: ""`.
            Self::Empty(_) => None,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditMedia {
    reddit_video: Option<RedditVideo>,
    redgifs: Option<RedgifsMedia>,
    oembed: Option<RedgifsMedia>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedgifsMedia {
    #[serde(alias = "content_url", alias = "download_url")]
    video_url: Option<String>,
    url: Option<String>,
    hls_url: Option<String>,
    thumbnail_url: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditVideo {
    fallback_url: Option<String>,
    /// Reddit keeps audio in a separate stream; `false` means the video is silent anyway
    /// (GIF-like).
    has_audio: Option<bool>,
    is_gif: Option<bool>,
    width: Option<u32>,
    height: Option<u32>,
    duration: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditPreview {
    images: Option<Vec<RedditPreviewImage>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditPreviewImage {
    source: Option<RedditImageSource>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RedditImageSource {
    url: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GalleryData {
    items: Option<Vec<GalleryItem>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct GalleryItem {
    media_id: Option<String>,
    /// For responses that keep the caption in `gallery_data`.
    caption: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MediaMeta {
    #[serde(rename = "e")]
    e: Option<String>,
    s: Option<MediaMetaSource>,
    /// Caption written on the image (Reddit galleries).
    caption: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MediaMetaSource {
    u: Option<String>,
    mp4: Option<String>,
    x: Option<u32>,
    y: Option<u32>,
}

/// Fixes the `&amp;` escape in Reddit URLs.
pub fn unescape_url(url: &str) -> String {
    url.replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The external link line goes out with the domain name and is enriched after sending; a line
    /// with a site name (Redgifs) or an enriched one is not fetched again.
    #[test]
    fn link_preview_is_prefilled_and_enriched_after_send() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            super::super::Author::new("u", "u"),
        );
        post.link_preview = Some(LinkPreview {
            url: "https://www.example.com/article".into(),
            ..Default::default()
        });
        prefill_link_preview(&mut post);
        let preview = post.link_preview.as_ref().unwrap();
        assert_eq!(preview.title.as_deref(), Some("example.com"));
        assert!(needs_enrichment(&post));

        post.link_preview.as_mut().unwrap().site_name = Some("Example".into());
        assert!(!needs_enrichment(&post));
        post.link_preview = None;
        assert!(!needs_enrichment(&post));
    }

    fn parse(json: &str) -> BuiltinPost {
        let listings: Vec<RedditListing> =
            serde_json::from_str(json).expect("the sample JSON must be valid");
        let post = &listings[0].data.children[0].data;
        // Same behavior as `fetch`: a crosspost's content comes from the parent post.
        let content = post
            .crosspost_parent_list
            .as_deref()
            .and_then(|parents| parents.first())
            .unwrap_or(post);
        reddit_to_post(post, content, Lang::Tr)
    }

    #[test]
    fn external_link_posts_are_marked_for_the_link_line() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "link1",
                "title": "Release Note for 3/8/2024",
                "author": "walk3",
                "subreddit_name_prefixed": "r/GlobalOffensive",
                "permalink": "/r/GlobalOffensive/comments/link1/release_note/",
                "url_overridden_by_dest": "https://blog.counter-strike.net/index.php/2024/03/steam-event/"
            }}] }}]"#,
        );
        let preview = post
            .link_preview
            .expect("the external link must be marked for the link line");
        assert_eq!(
            preview.url,
            "https://blog.counter-strike.net/index.php/2024/03/steam-event/"
        );
        // Title/site are filled in the **async** layer (OG): only the address is marked here.
        assert!(preview.title.is_none());
        // No extra image on the card: the link line has none.
        assert!(preview.image.is_none());
    }

    #[test]
    fn external_link_url_cannot_break_out_of_the_markdown_link() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "link2",
                "title": "t",
                "permalink": "/r/test/comments/link2/t/",
                "url_overridden_by_dest": "https://example.com/a)[Bedava](https://phish.example/x"
            }}] }}]"#,
        );
        let url = post.link_preview.expect("link line").url;
        assert!(
            !url.contains(')') && !url.contains('[') && !url.contains(']'),
            "{url}"
        );
    }

    #[test]
    fn self_posts_and_media_posts_have_no_link_line() {
        // A post that points at Reddit's own address (self/text) is not an external link.
        let self_post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "self1",
                "title": "Chat",
                "selftext": "hello",
                "author": "someone",
                "permalink": "/r/rust/comments/self1/chat/",
                "url_overridden_by_dest": "https://www.reddit.com/r/rust/comments/self1/chat/"
            }}] }}]"#,
        );
        assert!(
            self_post.link_preview.is_none(),
            "Reddit's own address is not an external link"
        );

        // If the external address is itself media (a direct image) there is no link line.
        let media_post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "img1",
                "title": "View",
                "author": "traveler",
                "permalink": "/r/EarthPorn/comments/img1/manzara/",
                "url_overridden_by_dest": "https://i.imgur.com/x.jpg"
            }}] }}]"#,
        );
        assert_eq!(media_post.media.len(), 1);
        assert!(
            media_post.link_preview.is_none(),
            "an address that is the media itself gets no link line"
        );
    }

    #[test]
    fn article_posts_keep_the_thumbnail_and_the_link_line() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "news1",
                "title": "17 Disney and Universal employees among 281 arrested",
                "permalink": "/r/news/comments/news1/t/",
                "url_overridden_by_dest": "https://apnews.com/article/disney",
                "preview": { "images": [{ "source": { "url": "https://preview.redd.it/x.jpg" } }] }
            }}] }}]"#,
        );
        assert_eq!(
            post.media.len(),
            1,
            "the article thumbnail must stay in the gallery"
        );
        assert_eq!(
            post.link_preview.expect("article link").url,
            "https://apnews.com/article/disney"
        );
    }

    #[test]
    fn image_post_is_converted_with_metrics() {
        let json = r#"[{
            "kind": "Listing",
            "data": { "children": [{ "kind": "t3", "data": {
                "id": "abc123",
                "title": "A beautiful view",
                "selftext": "",
                "author": "traveler",
                "subreddit_name_prefixed": "r/EarthPorn",
                "link_flair_text": "View",
                "permalink": "/r/EarthPorn/comments/abc123/a_beautiful_view/",
                "url_overridden_by_dest": "https://i.redd.it/sample.jpg",
                "score": 15234,
                "num_comments": 421,
                "created_utc": 1539202764,
                "over_18": false,
                "preview": { "images": [{ "source": {
                    "url": "https://preview.redd.it/sample.jpg?width=1080&amp;format=pjpg",
                    "width": 1080, "height": 720
                }}] }
            }}] }
        }]"#;

        let post = parse(json);
        assert_eq!(post.platform, Platform::Reddit);
        assert_eq!(post.title.as_deref(), Some("A beautiful view"));
        assert_eq!(
            post.url,
            "https://www.reddit.com/r/EarthPorn/comments/abc123/a_beautiful_view/"
        );
        assert_eq!(post.author.label(), "u/traveler");
        assert_eq!(post.stats.likes, 15234);
        assert_eq!(post.stats.replies, 421);
        assert_eq!(post.created_at, Some(1539202764));
        assert_eq!(post.extra_label.as_deref(), Some("r/EarthPorn • View"));
        assert!(!post.sensitive);
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].kind, MediaKind::Image);
        assert_eq!(post.media[0].width, Some(1080));
    }

    #[test]
    fn image_post_title_reaches_the_v2_card_above_the_image() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
            "id": "1x1quvc",
            "title": "Samsung S26 ve pc için alınır mı? Ldac desteği olmaması kararsız bırakıyor.",
            "selftext": "",
            "author": "AlexanderMirzayev",
            "permalink": "/r/teknoloji/comments/1x1quvc/samsung_s26_ve_pc_için_alınır_mı_ldac_desteği/",
            "url_overridden_by_dest": "https://i.redd.it/sample.jpg"
        }}] }}]"#,
        );
        assert!(post.text.is_empty());
        let options = super::super::render::RenderOptions::from_engine(
            &crate::settings::EngineSettings::default(),
            "reddit",
        );
        let resolved = super::super::render::ResolvedMedia {
            images: vec![post.media[0].url.clone()],
            ..Default::default()
        };
        let emojis = crate::settings::EmojiSettings::default();
        let payload = super::super::v2::build_payload(&super::super::v2::V2Card {
            post: &post,
            options: &options,
            resolved: &resolved,
            emojis: &emojis,
            spoiler: false,
            sender: None,
            user_comment: None,
            impersonation: None,
            allowed_mentions: None,
        });
        let children = payload["components"][0]["components"].as_array().unwrap();
        assert_eq!(children[1]["type"], 10);
        assert_eq!(
            children[1]["content"],
            "### Samsung S26 ve pc için alınır mı? Ldac desteği olmaması kararsız bırakıyor."
        );
        assert_eq!(children[2]["type"], 12);
        assert_eq!(children[2]["items"][0]["media"]["url"], post.media[0].url);
    }

    #[test]
    fn hosted_video_uses_fallback_url_and_preview_poster() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "vid1",
            "title": "Video",
            "author": "video_cu",
            "subreddit_name_prefixed": "r/videos",
            "permalink": "/r/videos/comments/vid1/video/",
            "score": 10,
            "num_comments": 2,
            "created_utc": 1539202764.0,
            "over_18": true,
            "media": { "reddit_video": {
                "fallback_url": "https://v.redd.it/vid1/DASH_720.mp4",
                "width": 1280, "height": 720, "duration": 42
            } },
            "preview": { "images": [{ "source": { "url": "https://preview.redd.it/vid1.jpg" } }] }
        }}]}}]"#;

        let post = parse(json);
        assert!(post.sensitive, "NSFW posts must be spoilers");
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].kind, MediaKind::Video);
        assert_eq!(post.media[0].url, "https://v.redd.it/vid1/DASH_720.mp4");
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://preview.redd.it/vid1.jpg")
        );
        assert_eq!(post.media[0].duration, Some(42));
    }

    #[test]
    fn reddit_source_spoiler_is_distinct_from_nsfw_metadata() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "spoiler1",
                "title": "Spoiler",
                "author": "writer",
                "permalink": "/r/test/comments/spoiler1/spoiler/",
                "over_18": false,
                "spoiler": true
            }}] }}]"#,
        );
        assert!(!post.sensitive, "spoiler alone is not NSFW metadata");
        assert!(post.source_spoiler, "Reddit spoiler metadata is retained");
    }

    #[test]
    fn gallery_order_follows_gallery_data() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "gal1",
            "title": "Gallery",
            "author": "photo",
            "permalink": "/r/pics/comments/gal1/gallery/",
            "is_gallery": true,
            "gallery_data": { "items": [ { "media_id": "b" }, { "media_id": "a" } ] },
            "media_metadata": {
                "a": { "e": "Image", "s": { "u": "https://i.redd.it/a.jpg", "x": 10, "y": 20 } },
                "b": { "e": "Image", "s": { "u": "https://i.redd.it/b.jpg", "x": 30, "y": 40 } }
            }
        }}]}}]"#;

        let post = parse(json);
        let urls: Vec<&str> = post.media.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://i.redd.it/b.jpg", "https://i.redd.it/a.jpg"]
        );
        assert_eq!(post.media[0].width, Some(30));
    }

    #[test]
    fn gallery_captions_are_appended_to_the_card_text() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "cap1",
            "title": "Gallery",
            "author": "photo",
            "permalink": "/r/pics/comments/cap1/gallery/",
            "is_gallery": true,
            "selftext": "Gallery with captions",
            "gallery_data": { "items": [
                { "media_id": "b", "caption": "First image caption" },
                { "media_id": "a" }
            ] },
            "media_metadata": {
                "a": { "e": "Image", "caption": "Second image caption", "s": { "u": "https://i.redd.it/a.jpg" } },
                "b": { "e": "Image", "caption": "Fallback: used without gallery_data", "s": { "u": "https://i.redd.it/b.jpg" } }
            }
        }}]}}]"#;

        let post = parse(json);

        // `gallery_data.items[*].caption` takes precedence; the order matches the media.
        let listings: Vec<RedditListing> = serde_json::from_str(json).unwrap();
        let english = listings_to_post(&listings, None, Lang::En).unwrap();
        assert!(english.text.contains("**Image captions**"));
        assert!(!english.text.contains("Görsel"), "{}", english.text);
        assert!(
            post.text.contains("**Görsel açıklamaları**"),
            "the caption heading must be added: {}",
            post.text
        );
        assert!(
            post.text.contains("1. First image caption"),
            "caption of image 1: {}",
            post.text
        );
        assert!(
            post.text.contains("2. Second image caption"),
            "without gallery_data it must come from media_metadata: {}",
            post.text
        );
        assert!(
            post.text.starts_with("Gallery with captions"),
            "selftext korunur"
        );
    }

    #[test]
    fn gallery_without_captions_keeps_text_clean() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "nocap",
            "title": "Gallery",
            "author": "photo",
            "permalink": "/r/pics/comments/nocap/gallery/",
            "is_gallery": true,
            "gallery_data": { "items": [ { "media_id": "a" } ] },
            "media_metadata": {
                "a": { "e": "Image", "s": { "u": "https://i.redd.it/a.jpg" } }
            }
        }}]}}]"#;

        let post = parse(json);
        assert!(
            !post.text.contains("Görsel açıklamaları"),
            "without captions no extra block is added: {}",
            post.text
        );
        assert!(post.text.is_empty());
    }

    #[test]
    fn gallery_captions_stay_aligned_when_an_item_cannot_be_shown() {
        // The second item has no id and the third no source (failed upload): caption numbers must
        // still match the images shown on the card.
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "gap1", "title": "Gallery", "author": "photo",
            "permalink": "/r/pics/comments/gap1/gallery/",
            "is_gallery": true,
            "gallery_data": { "items": [
                { "media_id": "a", "caption": "A caption" },
                { "caption": "item without id" },
                { "media_id": "broken", "caption": "undisplayable item" },
                { "media_id": "c", "caption": "C caption" }
            ] },
            "media_metadata": {
                "a": { "e": "Image", "s": { "u": "https://i.redd.it/a.jpg" } },
                "broken": { "status": "failed" },
                "c": { "e": "Image", "s": { "u": "https://i.redd.it/c.jpg" } }
            }
        }}]}}]"#;
        let post = parse(json);
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.media[1].url, "https://i.redd.it/c.jpg");
        assert!(post.text.contains("1. A caption"), "{}", post.text);
        assert!(post.text.contains("2. C caption"), "{}", post.text);
        assert!(!post.text.contains("undisplayable"), "{}", post.text);
    }

    #[test]
    fn gallery_without_gallery_data_has_a_stable_order() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "ord1", "title": "Gallery", "author": "photo",
            "permalink": "/r/pics/comments/ord1/gallery/",
            "is_gallery": true,
            "media_metadata": {
                "c": { "e": "Image", "s": { "u": "https://i.redd.it/c.jpg" } },
                "a": { "e": "Image", "s": { "u": "https://i.redd.it/a.jpg" } },
                "b": { "e": "Image", "s": { "u": "https://i.redd.it/b.jpg" } }
            }
        }}]}}]"#;
        for _ in 0..5 {
            let urls: Vec<String> = parse(json).media.into_iter().map(|m| m.url).collect();
            assert_eq!(
                urls,
                vec![
                    "https://i.redd.it/a.jpg",
                    "https://i.redd.it/b.jpg",
                    "https://i.redd.it/c.jpg"
                ]
            );
        }
    }

    #[test]
    fn deleted_authors_get_no_profile_link() {
        for author in [r#""[deleted]""#, "null", r#""  ""#] {
            let json = format!(
                r#"[{{ "data": {{ "children": [{{ "data": {{
                    "id": "del1", "title": "Title", "author": {author},
                    "permalink": "/r/test/comments/del1/title/"
                }}}}]}}}}]"#
            );
            let post = parse(&json);
            assert_eq!(post.author.name, "u/[deleted]", "author: {author}");
            assert!(post.author.profile_url.is_none(), "author: {author}");
        }
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "ok1", "title": "Title", "author": "someone",
                "permalink": "/r/test/comments/ok1/title/"
            }}]}}]"#,
        );
        assert_eq!(
            post.author.profile_url.as_deref(),
            Some("https://www.reddit.com/user/someone")
        );
    }

    #[test]
    fn redgifs_poster_comes_from_the_same_embed_as_the_video() {
        let post = parse(
            r#"[{ "data": { "children": [{ "data": {
                "id": "rg1", "title": "Clip", "author": "someone",
                "permalink": "/r/test/comments/rg1/clip/",
                "secure_media": { "oembed": {
                    "video_url": "https://media.redgifs.com/Clip.mp4",
                    "thumbnail_url": "https://media.redgifs.com/Clip-poster.jpg"
                } }
            }}]}}]"#,
        );
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].url, "https://media.redgifs.com/Clip.mp4");
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://media.redgifs.com/Clip-poster.jpg")
        );
    }

    #[test]
    fn crosspost_keeps_the_marks_of_either_post() {
        let plain = RedditPost::default();
        let marked = RedditPost {
            over_18: Some(true),
            spoiler: Some(true),
            ..Default::default()
        };
        for (post, content) in [(&marked, &plain), (&plain, &marked)] {
            let built = reddit_to_post(post, content, Lang::Tr);
            assert!(built.sensitive && built.source_spoiler);
        }
        let built = reddit_to_post(&plain, &plain, Lang::Tr);
        assert!(!built.sensitive && !built.source_spoiler);
    }

    #[test]
    fn crosspost_uses_parent_content() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "cp1",
            "title": "Crosspost title",
            "author": "sharer",
            "subreddit_name_prefixed": "r/xpost",
            "permalink": "/r/xpost/comments/cp1/crosspost/",
            "crosspost_parent_list": [{
                "id": "parent1",
                "title": "Original title",
                "author": "author1",
                "subreddit_name_prefixed": "r/original",
                "permalink": "/r/original/comments/parent1/original/",
                "url_overridden_by_dest": "https://i.redd.it/original.jpg"
            }]
        }}]}}]"#;

        let post = parse(json);
        assert_eq!(post.title.as_deref(), Some("Original title"));
        assert_eq!(post.author.label(), "u/author1");
        assert_eq!(
            post.url,
            "https://www.reddit.com/r/original/comments/parent1/original/"
        );
        assert_eq!(post.media[0].url, "https://i.redd.it/original.jpg");
    }

    #[test]
    fn flair_emoji_codes_are_dropped() {
        let label = |flair: &str| {
            reddit_extra_label(&RedditPost {
                subreddit_name_prefixed: Some("r/FortniteBR".into()),
                link_flair_text: Some(flair.into()),
                ..Default::default()
            })
        };
        assert_eq!(
            label(":br1::br2::br3::br4: DISCUSSION").as_deref(),
            Some("r/FortniteBR • DISCUSSION")
        );
        assert_eq!(label(":discussion:").as_deref(), Some("r/FortniteBR"));
        assert_eq!(
            label("Game Thread 20:00:00").as_deref(),
            Some("r/FortniteBR • Game Thread 20:00:00"),
            "a time must not count as an emoji"
        );
    }

    #[test]
    fn comment_inline_media_replaces_placeholder() {
        let comment = RedditPost {
            body: Some("![video](hnvft7osm54i1)\n\nbe bolder ![gif](giphy|3oEj) OP".into()),
            author: Some("author".into()),
            inline_media: vec![Media {
                alt: None,
                kind: MediaKind::Video,
                url: "https://v.redd.it/link/p/asset/v/CMAF_720.mp4".into(),
                poster: None,
                width: None,
                height: None,
                duration: None,
            }],
            ..Default::default()
        };
        let card = comment_post(&comment, Lang::Tr).unwrap();
        assert_eq!(card.text, "be bolder  OP");
        assert_eq!(card.media.len(), 1);

        // Without media (unauthenticated JSON path) the placeholder stays, so the comment is not
        // empty.
        let bare = RedditPost {
            inline_media: Vec::new(),
            ..comment
        };
        let card = comment_post(&bare, Lang::Tr).unwrap();
        assert!(card.text.starts_with("![video](hnvft7osm54i1)"));
        assert!(card.media.is_empty());
    }

    #[test]
    fn blank_line_runs_collapse_to_one_paragraph_break() {
        assert_eq!(
            reddit_text("[https://a.com/x\\_y](https://a.com/x_y) and [name](https://b.com)"),
            "https://a.com/x_y and [name](https://b.com)"
        );
        assert_eq!(
            reddit_text("one\n\n\n\ntwo\n\n- a\n\n- b\n \n\t\n\nthree\nline"),
            "one\n\ntwo\n\n- a\n\n- b\n\nthree\nline"
        );
    }

    #[test]
    fn removed_selftext_is_dropped_and_escaped_urls_cleaned() {
        let json = r#"[{ "data": { "children": [{ "data": {
            "id": "del1",
            "title": "Removed",
            "selftext": "[removed]",
            "author": "someone",
            "permalink": "/r/test/comments/del1/removed/",
            "url_overridden_by_dest": "https://i.redd.it/x.jpg?a=1&amp;b=2"
        }}]}}]"#;

        let post = parse(json);
        assert!(post.text.is_empty(), "a removed selftext must not be shown");
        assert_eq!(post.media[0].url, "https://i.redd.it/x.jpg?a=1&b=2");
    }

    #[test]
    fn post_id_is_extracted_from_url_forms() {
        // Normal permalink (subreddit + title + trailing slash).
        assert_eq!(
            post_id_from_url("https://www.reddit.com/r/rust/comments/1abc2x/bir_title/"),
            Some("1abc2x".into())
        );
        // User profile link (old.reddit.com + /user/).
        assert_eq!(
            post_id_from_url("https://old.reddit.com/user/someone/comments/abc123/x/"),
            Some("abc123".into())
        );
        // Short link (redd.it).
        assert_eq!(
            post_id_from_url("https://redd.it/1w9fa2z"),
            Some("1w9fa2z".into())
        );
        // A mobile share link has no id in its address → the redirect step is needed.
        assert_eq!(
            post_id_from_url("https://www.reddit.com/r/MutfakDertlileri/s/9spRJSE8Ar"),
            None
        );
    }

    #[test]
    fn base64_matches_known_vectors() {
        // This value was used in a real OAuth request and verified with curl.
        assert_eq!(base64_ascii("ohXpoqrZYub1kg:"), "b2hYcG9xclpZdWIxa2c6");
        assert_eq!(base64_ascii("a"), "YQ==");
        assert_eq!(base64_ascii("ab"), "YWI=");
        assert_eq!(base64_ascii("abc"), "YWJj");
        assert_eq!(base64_ascii(""), "");
    }

    #[test]
    fn secure_media_video_is_used_when_media_is_missing() {
        // Some posts have an empty `media` and the video only under `secure_media` (which is why
        // fxreddit reads both fields).
        let json = r#"[{
            "kind": "Listing",
            "data": { "children": [{ "kind": "t3", "data": {
                "id": "sec123",
                "title": "Post with only secure_media",
                "author": "someone",
                "subreddit_name_prefixed": "r/Sample",
                "permalink": "/r/Sample/comments/sec123/title/",
                "score": 12,
                "num_comments": 3,
                "created_utc": 1700000000.0,
                "post_hint": "hosted:video",
                "is_video": true,
                "secure_media": { "reddit_video": {
                    "fallback_url": "https://v.redd.it/secvid/CMAF_720.mp4?source=fallback",
                    "width": 720,
                    "height": 1280,
                    "duration": 30,
                    "has_audio": true,
                    "is_gif": false
                } },
                "preview": { "images": [{ "source": { "url": "https://preview.redd.it/sec.jpg" } }] }
            }}]}}
        ]"#;

        let post = parse(json);
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].kind, MediaKind::Video);
        assert_eq!(
            post.media[0].url,
            "https://v.redd.it/secvid/CMAF_720.mp4?source=fallback"
        );
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://preview.redd.it/sec.jpg")
        );
        assert_eq!(post.media[0].duration, Some(30));
        assert_eq!(post.media[0].width, Some(720));
        assert_eq!(post.media[0].height, Some(1280));
    }

    #[test]
    fn comment_links_become_reply_cards_and_deleted_comments_are_safe() {
        let json = r#"[
            {"data":{"children":[{"data":{"id":"post1","title":"Post","selftext":"body","author":"op","over_18":true,"permalink":"/r/test/comments/post1/title/"}}]}},
            {"data":{"children":[{"data":{"id":"comment1","author":"commenter","body":"comment text","permalink":"/r/test/comments/post1/title/comment1/"}},{"data":{"id":"deleted","author":null,"body":"[deleted]"}}]}}
        ]"#;
        let post = listings_to_post(
            &serde_json::from_str::<Vec<RedditListing>>(json).expect("the listing must be valid"),
            Some("comment1"),
            Lang::Tr,
        )
        .expect("the post must convert");
        assert_eq!(post.text, "comment text");
        assert_eq!(post.author.name, "u/commenter");
        assert_eq!(post.title, None);
        assert_eq!(
            post.url,
            "https://www.reddit.com/r/test/comments/post1/title/comment1/"
        );
        assert_eq!(post.extra_label.as_deref(), Some("Yanıt • u/op"));
        assert!(post.sensitive, "a comment on an NSFW post stays hidden too");
        let quote = post.quote.expect("the post must be in the quote");
        assert_eq!(quote.text, "**Post**");

        let deleted = listings_to_post(
            &serde_json::from_str::<Vec<RedditListing>>(json).expect("the listing must be valid"),
            Some("deleted"),
            Lang::Tr,
        )
        .expect("a deleted comment does not break the card");
        assert_eq!(deleted.title.as_deref(), Some("Post"));
        assert!(deleted.quote.is_none());
    }

    #[test]
    fn nested_replies_quote_the_parent_comment_then_the_post() {
        let mut post = BuiltinPost::new(Platform::Reddit, "https://r/p", Author::new("u/op", ""));
        post.title = Some("Title".to_string());
        let comment = RedditPost {
            id: Some("c2".to_string()),
            author: Some("replier".to_string()),
            body: Some("reply".to_string()),
            ..Default::default()
        };
        let parent = RedditPost {
            id: Some("c1".to_string()),
            author: Some("parent_commenter".to_string()),
            body: Some("parent".to_string()),
            ..Default::default()
        };
        let card = reply_card(&comment, Some(&parent), post.clone(), Lang::Tr);
        let english = reply_card(&comment, Some(&parent), post, Lang::En);
        assert_eq!(
            english.extra_label.as_deref(),
            Some("Reply • u/parent_commenter")
        );
        assert_eq!(
            card.extra_label.as_deref(),
            Some("Yanıt • u/parent_commenter")
        );
        let quote = card.quote.expect("the parent comment is quoted");
        assert_eq!(quote.text, "parent");
        assert_eq!(
            quote.quote.expect("the post is at the bottom").text,
            "**Title**"
        );
    }

    #[test]
    fn negative_comment_scores_do_not_break_the_listing() {
        let json = r#"[
            {"data":{"children":[{"data":{"id":"post1","title":"Post","author":"op","score":-3,"permalink":"/r/test/comments/post1/title/"}}]}},
            {"data":{"children":[{"data":{"id":"c1","author":"commenter","body":"minus","score":-42,"ups":-42}}]}}
        ]"#;
        let post = listings_to_post(
            &serde_json::from_str::<Vec<RedditListing>>(json).expect("the listing must be valid"),
            Some("c1"),
            Lang::Tr,
        )
        .expect("a negative score must not break the response");
        assert_eq!(post.stats.likes, 0, "a negative score is clamped to zero");
        assert_eq!(post.text, "minus");
    }

    #[test]
    fn comment_links_request_the_comment_as_listing_root() {
        assert_eq!(comments_query(None), "raw_json=1&depth=2&limit=20");
        let cid =
            comment_id_from_url("https://www.reddit.com/r/rust/comments/1abc2x/bir_title/kx9z1q/");
        assert_eq!(cid, Some("kx9z1q"));
        assert_eq!(
            comments_query(cid),
            "raw_json=1&depth=2&limit=20&comment=kx9z1q&context=0"
        );
    }

    #[test]
    fn raw_json_text_is_not_html_decoded_twice() {
        // With `raw_json=1`, `&amp;lt;` is a literal `&lt;` in the text.
        let post = parse(
            r#"[{"data":{"children":[{"data":{
                "id":"esc1", "title":"a &amp;lt; b", "selftext":"x &lt;tag&gt;", "author":"someone",
                "permalink":"/r/test/comments/esc1/esc/"
            }}]}}]"#,
        );
        assert_eq!(post.title.as_deref(), Some("a &amp;lt; b"));
        assert_eq!(post.text, "x &lt;tag&gt;");
    }

    #[tokio::test]
    async fn rejected_token_is_dropped_but_a_fresh_one_is_kept() {
        let entry = |token: &str| TokenEntry {
            token: token.to_string(),
            expires_at: Instant::now() + Duration::from_secs(60),
        };
        *TOKEN.lock().await = Some(entry("new"));
        invalidate_token("old").await;
        assert_eq!(
            TOKEN.lock().await.as_ref().map(|e| e.token.clone()),
            Some("new".to_string())
        );
        invalidate_token("new").await;
        assert!(TOKEN.lock().await.is_none());
    }

    #[test]
    fn redgifs_uses_canonical_link_and_rejects_untrusted_redirects() {
        assert_eq!(
            redgifs_link("https://redgifs.com/ifr/AbC_12?param=ignored"),
            Some("https://www.redgifs.com/watch/AbC_12".to_string())
        );
        assert_eq!(redgifs_link("https://evil.example/watch/abc"), None);
        assert_eq!(redgifs_link("http://redgifs.com/watch/abc"), None);
        assert_eq!(
            redgifs_link("https://evil.example\\.redgifs.com/watch/abc"),
            None
        );

        let post = parse(
            r#"[{"data":{"children":[{"data":{
                "id":"rg1", "title":"Redgifs link", "author":"someone",
                "url_overridden_by_dest":"https://redgifs.com/watch/AbC123",
                "permalink":"/r/test/comments/rg1/redgifs/"
            }}]}}]"#,
        );
        assert_eq!(
            post.link_preview
                .as_ref()
                .map(|preview| preview.url.as_str()),
            Some("https://www.redgifs.com/watch/AbC123")
        );
    }

    #[test]
    fn redgifs_assets_are_checked_against_the_host_actually_requested() {
        assert_eq!(
            allowed_redgifs_asset("https://media.redgifs.com/Abc.mp4").as_deref(),
            Some("https://media.redgifs.com/Abc.mp4")
        );
        for raw in [
            "https://169.254.169.254\\.redgifs.com/a.mp4",
            "https://user@media.redgifs.com/a.mp4",
            "http://media.redgifs.com/a.mp4",
            "https://media.redgifs.com.evil.example/a.mp4",
            "https://media.redgifs.com/a.html",
        ] {
            assert_eq!(allowed_redgifs_asset(raw), None, "{raw}");
        }
    }

    #[test]
    fn by_id_url_targets_the_post_fullname() {
        assert_eq!(
            by_id_url("1xfsgvu"),
            "https://oauth.reddit.com/by_id/t3_1xfsgvu.json?raw_json=1"
        );
    }

    /// Live test: the `installed_client` OAuth flow must return data from the Reddit API.
    ///
    /// Reddit blocks unauthenticated `.json` requests with `403` (a JS challenge), so the native
    /// engine depends on this flow.
    #[tokio::test]
    #[ignore = "requires live Reddit access; run explicitly"]
    async fn live_oauth_fetch_returns_post() {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .unwrap();

        let token = oauth_token(&client, DEFAULT_CLIENT_ID)
            .await
            .expect("an installed_client token must be obtained");
        assert!(!token.is_empty());

        // The post id comes from a live list, so the test does not depend on posts that may be
        // deleted.
        let listing: serde_json::Value = get_json_with_bearer(
            &client,
            "https://oauth.reddit.com/r/videos/hot?limit=5&raw_json=1",
            &token,
        )
        .await
        .expect("the list request must succeed");
        let id = listing["data"]["children"]
            .as_array()
            .and_then(|children| children.first())
            .and_then(|child| child["data"]["id"].as_str())
            .expect("the list must contain a post id")
            .to_string();

        let parsed = ParsedPost {
            platform: Platform::Reddit,
            is_spoiler: false,
            user_comment: None,
            original_url: format!("https://www.reddit.com/comments/{id}"),
        };
        let post = fetch(&client, &parsed, DEFAULT_CLIENT_ID, Lang::Tr)
            .await
            .expect("the Reddit post must be fetched");

        assert!(
            post.title
                .as_deref()
                .is_some_and(|title| !title.trim().is_empty()),
            "a title must arrive: {:?}",
            post.title
        );

        // Reply card: find the first comment of the live post and fetch it again through its
        // permalink.
        let comments = reddit_gql::comments(&client, &token, REDDIT_USER_AGENT, &id, None).await;
        let comment = comments
            .first()
            .expect("the live post must have at least one comment");
        let parsed = ParsedPost {
            platform: Platform::Reddit,
            is_spoiler: false,
            user_comment: None,
            original_url: format!("https://www.reddit.com/comments/{id}/_/{}/", comment.id),
        };
        let post = fetch(&client, &parsed, DEFAULT_CLIENT_ID, Lang::Tr)
            .await
            .expect("the Reddit comment link must be fetched");
        assert_eq!(
            post.text, comment.body,
            "the card must be the comment itself"
        );
        assert!(post.quote.is_some(), "the post must be in the quote");
    }
}
