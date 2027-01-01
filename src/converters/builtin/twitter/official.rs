//! X's own web API: fills what vxTwitter leaves out (verified mark, views, community note, links in
//! long posts) and translates.
//!
//! The post is read without an account. A Grok translation that X has ready needs a login
//! (`X_AUTH_TOKEN`); the account is used for nothing else. A new translation is never requested
//! here: X writes it only once and refuses everyone else meanwhile, so that is left to Fx.
//!
//! The endpoints are the private ones of the x.com web client and can change without notice. Every
//! failure returns `None`, and the card goes out with the plain Vx data.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tracing::{debug, warn};

use super::{
    BuiltinPost, Media, MediaKind, Platform, Request, apply_translation, non_empty, reply_parent,
    status_url, strip_trailing_media_links, translation_missing, x_author,
};
use crate::converters::builtin::{get_text_with_timeout, read_limited_text, unescape_html};

const API: &str = "https://api.x.com";
/// Id of the web client's `TweetResultByRestId` query.
const TWEET_QUERY: &str = "U8lc5aomF5krJzZ9vJ9wxg";
/// Public key of the x.com web client, the same for every visitor.
const BEARER: &str = "Bearer AAAAAAAAAAAAAAAAAAAAANRILgAAAAAAnNwIzUejRCOuH5E6I8xnZz4puTs%3D1Zv7ttfk8LF81IUq16cHjhLTvJu4FA33AGWWjCpTnA";
/// Longest wait for the post; it runs next to the Vx request (~300 ms) and usually ends with it.
/// Only the first request with a new guest token takes ~600 ms.
pub(super) const POST_WAIT: Duration = Duration::from_millis(800);
/// Longest extra wait for a ready translation (~300 ms), only for a post that needs one.
const TRANSLATION_WAIT: Duration = Duration::from_millis(700);
/// After X refuses the login, it is left alone for this long.
const LOGIN_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// The request limit counts per guest token (500 posts per window).
const GUEST_TTL: Duration = Duration::from_secs(2 * 60 * 60);

static LOGIN_REFUSED: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
/// X only compares the header with the cookie, so a random value of our own is enough.
static CSRF: LazyLock<Option<String>> = LazyLock::new(|| crate::utils::random_hex(16).ok());
static GUEST: tokio::sync::Mutex<Option<(String, Instant)>> = tokio::sync::Mutex::const_new(None);

/// The post and its quote with the fields Vx lacks; date and other counts are left empty.
pub(super) async fn fetch(req: &Request<'_>) -> Option<BuiltinPost> {
    let mut post = fetch_plain(req.client, req.id, POST_WAIT).await?;
    if translation_missing(&post, req.engine) {
        post = translate(req, &post).await;
    }
    Some(post)
}

/// Fetches a single post from X without translation (also used for the replied-to parent post).
pub(super) async fn fetch_plain(
    client: &reqwest::Client,
    id: &str,
    wait: Duration,
) -> Option<BuiltinPost> {
    tokio::time::timeout(wait, fetch_post(client, id))
        .await
        .unwrap_or_else(|_| Err("no response in time".into()))
        .inspect_err(|err| debug!("X did not return the post ({id}): {err}"))
        .ok()
}

async fn fetch_post(client: &reqwest::Client, id: &str) -> Result<BuiltinPost, String> {
    let tweet = parse_tweet(&get(client, &tweet_url(id)?).await?)?;
    to_post(tweet).ok_or_else(|| "the post is not visible".into())
}

fn tweet_url(id: &str) -> Result<String, String> {
    let variables = serde_json::json!({
        "tweetId": id,
        "includePromotedContent": false,
        "withBirdwatchNotes": true,
        "withVoice": false,
        "withCommunity": false,
    });
    let features = serde_json::json!({
        "longform_notetweets_consumption_enabled": true,
        "view_counts_everywhere_api_enabled": true,
        "responsive_web_grok_show_grok_translated_post": true,
    });
    url::Url::parse_with_params(
        &format!("{API}/graphql/{TWEET_QUERY}/TweetResultByRestId"),
        [
            ("variables", variables.to_string()),
            ("features", features.to_string()),
        ],
    )
    .map(String::from)
    .map_err(|err| err.to_string())
}

fn parse_tweet(body: &str) -> Result<Tweet, String> {
    let response: Response =
        serde_json::from_str(body).map_err(|err| format!("unexpected response: {err}"))?;
    let tweet = response.data.tweet_result.result;
    Ok(tweet.ok_or("the post is missing")?.unwrap())
}

/// Adds the ready translations of the post and its visible quote, in parallel. The others come from
/// the shared Fx request, with an edit.
async fn translate(req: &Request<'_>, post: &BuiltinPost) -> BuiltinPost {
    let quote = async {
        match post.quote.as_deref() {
            Some(quote) if req.engine.show_quote => Some(Box::new(translate_one(req, quote).await)),
            _ => post.quote.clone(),
        }
    };
    let (mut translated, quote) = tokio::join!(translate_one(req, post), quote);
    translated.quote = quote;
    translated
}

pub(super) async fn translate_one(req: &Request<'_>, post: &BuiltinPost) -> BuiltinPost {
    let engine = req.engine;
    let mut post = post.clone();
    let needed = super::needs_translation(
        post.language.as_deref(),
        &engine.translation_target,
        &engine.translation_skip,
    );
    let (Some(id), Some(login)) = (
        super::extract_tweet_id(&post.url).filter(|_| needed),
        req.x_auth_token,
    ) else {
        return post;
    };
    let request = ready_translation(req.client, login, &id, &engine.translation_target);
    match tokio::time::timeout(TRANSLATION_WAIT, request).await {
        Ok(Ok(Some(found))) => apply_translation(
            &mut post,
            Some(&expand_links(&found.translation, &found.entities.urls, "")),
            found.source_language.as_deref(),
            engine,
        ),
        Ok(Ok(None)) => debug!("X has no translation ready ({id})"),
        Ok(Err(err)) => debug!("X did not return the translation ({id}): {err}"),
        Err(_) => debug!("X did not return the translation in time ({id})"),
    }
    post
}

/// The post once more, with the login: only then does X add the Grok translation it has ready, in
/// the client language.
async fn ready_translation(
    client: &reqwest::Client,
    login: &str,
    id: &str,
    target: &str,
) -> Result<Option<Translated>, String> {
    let csrf = CSRF.as_deref().ok_or("no random value")?;
    if login_refused().is_some_and(|at| at.elapsed() < LOGIN_BACKOFF) {
        return Err("X refused the login a short while ago".into());
    }
    let url = tweet_url(id)?;
    let response = client
        .get(&url)
        .header("authorization", BEARER)
        .header("user-agent", crate::converters::builtin::USER_AGENT)
        .header("cookie", format!("auth_token={login}; ct0={csrf}"))
        .header("x-csrf-token", csrf)
        .header("x-twitter-auth-type", "OAuth2Session")
        .header("x-twitter-client-language", target)
        .timeout(TRANSLATION_WAIT)
        .send()
        .await
        .map_err(|err| format!("request failed: {err}"))?;
    let status = response.status();
    if matches!(status.as_u16(), 401 | 403 | 429) {
        refuse_login(status);
    }
    if !status.is_success() {
        return Err(format!("unexpected status {status}"));
    }
    let tweet = parse_tweet(&read_limited_text(response, &url).await?)?;
    Ok(tweet.grok.data)
}

fn login_refused() -> Option<Instant> {
    *LOGIN_REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn refuse_login(status: reqwest::StatusCode) {
    *LOGIN_REFUSED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
    warn!(
        "X refused the login (X_AUTH_TOKEN) with {status}; FxTwitter translates for {} min",
        LOGIN_BACKOFF.as_secs() / 60
    );
    // 429 is only the request limit; the login itself still works.
    if status != reqwest::StatusCode::TOO_MANY_REQUESTS {
        crate::alerts::notify(
            "x_auth_token",
            "X oturumu (`X_AUTH_TOKEN`) reddedildi; süresi dolmuş veya hesap kilitlenmiş olabilir. \
             Yenileyene kadar çeviriler FxTwitter'dan, karta sonradan gelir."
                .to_string(),
        );
    }
}

async fn get(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let guest = guest_token(client).await?;
    let headers = [("authorization", BEARER), ("x-guest-token", guest.as_str())];
    let body = get_text_with_timeout(client, url, POST_WAIT, &headers).await;
    if body.is_err() {
        // The token may have expired or used up its limit: the next request takes a new one.
        let mut stored = GUEST.lock().await;
        if stored.as_ref().is_some_and(|(token, _)| *token == guest) {
            *stored = None;
        }
    }
    body
}

async fn guest_token(client: &reqwest::Client) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Activated {
        guest_token: String,
    }
    let mut stored = GUEST.lock().await;
    if let Some((token, taken)) = stored.as_ref()
        && taken.elapsed() < GUEST_TTL
    {
        return Ok(token.clone());
    }
    let url = format!("{API}/1.1/guest/activate.json");
    let response = client
        .post(&url)
        .header("authorization", BEARER)
        .header("user-agent", crate::converters::builtin::USER_AGENT)
        .timeout(POST_WAIT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|err| format!("no guest token: {err}"))?;
    let body = read_limited_text(response, &url).await?;
    let activated: Activated =
        serde_json::from_str(&body).map_err(|err| format!("no guest token: {err}"))?;
    *stored = Some((activated.guest_token.clone(), Instant::now()));
    Ok(activated.guest_token)
}

fn to_post(tweet: Tweet) -> Option<BuiltinPost> {
    let Tweet {
        rest_id,
        core,
        legacy,
        long_text,
        views,
        birdwatch_pivot,
        quoted_status_result,
        ..
    } = tweet;
    // Vx draws a pure retweet as the original post.
    if let Some(original) = legacy.retweeted_status_result.result {
        let mut post = to_post(original.unwrap())?;
        post.quote = None;
        return Some(post);
    }
    let user = core.user_results.result;
    let url = status_url(Some(&user.core.screen_name), &rest_id)?;
    let author = x_author(
        non_empty(Some(user.core.name.as_str())).as_deref(),
        &user.core.screen_name,
        None,
        user.is_blue_verified || user.verification.verified,
    );
    let mut post = BuiltinPost::new(Platform::Twitter, url, author);
    // The links of a long post are listed next to its full text, not in `legacy`.
    let (text, entities) = match long_text.note_tweet_results.result {
        Some(note) => (note.text, note.entity_set),
        None => (legacy.full_text, legacy.entities),
    };
    let quote_link = legacy.quoted_status_permalink.url;
    post.text = expand_links(&text, &entities.urls, &quote_link);
    post.language = non_empty(legacy.lang.as_deref());
    post.sensitive = legacy.possibly_sensitive;
    post.stats.quotes = legacy.quote_count;
    post.stats.views = views.count.and_then(|count| count.parse().ok());
    post.x.bookmarks = legacy.bookmark_count.filter(|&n| n > 0);
    post.community_note =
        birdwatch_pivot.and_then(|note| non_empty(Some(note.subtitle.text.as_str())));
    post.media = legacy
        .extended_entities
        .media
        .iter()
        .filter_map(official_media)
        .collect();
    post.reply_to = reply_parent(
        legacy.in_reply_to_screen_name.as_deref(),
        legacy.in_reply_to_status_id_str.as_deref(),
    );
    post.quote = quoted_status_result
        .result
        .and_then(|quote| to_post(quote.unwrap()))
        .map(|mut quote| {
            quote.quote = None;
            Box::new(quote)
        });
    Some(post)
}

fn official_media(item: &MediaItem) -> Option<Media> {
    let url = non_empty(item.media_url_https.as_deref())?;
    let kind = match item.kind.as_str() {
        "video" => MediaKind::Video,
        "animated_gif" => MediaKind::Gif,
        _ => MediaKind::Image,
    };
    let poster = (kind != MediaKind::Image).then(|| url.clone());
    Some(Media {
        kind,
        url,
        poster,
        width: None,
        height: None,
        duration: None,
        alt: None,
    })
}

/// Replaces the `t.co` links with their targets and drops the quoted post's link and the trailing
/// media link, which the card draws itself.
fn expand_links(text: &str, links: &[Link], quote_link: &str) -> String {
    let mut text = unescape_html(text);
    if !quote_link.is_empty() {
        text = text.replace(quote_link, "");
    }
    for link in links.iter().filter(|link| !link.url.is_empty()) {
        text = text.replace(&link.url, &link.expanded_url);
    }
    strip_trailing_media_links(&text)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Response {
    data: Data,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Data {
    tweet_result: Results<Visible>,
}

/// X wraps every object in `{"result": …}`; a deleted or hidden one is missing.
#[derive(Debug, Deserialize)]
#[serde(default)]
struct Results<T> {
    result: Option<T>,
}

impl<T> Default for Results<T> {
    fn default() -> Self {
        Self { result: None }
    }
}

/// A post with limited replies comes inside a `tweet` field.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Visible {
    tweet: Option<Tweet>,
    #[serde(flatten)]
    plain: Tweet,
}

impl Visible {
    fn unwrap(self) -> Tweet {
        self.tweet.unwrap_or(self.plain)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Tweet {
    rest_id: String,
    core: Core,
    legacy: Legacy,
    #[serde(rename = "note_tweet")]
    long_text: NoteTweet,
    views: Views,
    birdwatch_pivot: Option<CommunityNote>,
    quoted_status_result: Box<Results<Visible>>,
    /// Only with a login.
    #[serde(rename = "grok_translated_post_with_availability")]
    grok: Grok,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Grok {
    data: Option<Translated>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Translated {
    translation: String,
    source_language: Option<String>,
    entities: Entities,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Core {
    user_results: UserResults,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UserResults {
    result: User,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct User {
    core: UserCore,
    is_blue_verified: bool,
    verification: Verification,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct UserCore {
    name: String,
    screen_name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Verification {
    verified: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Legacy {
    full_text: String,
    lang: Option<String>,
    possibly_sensitive: bool,
    bookmark_count: Option<u64>,
    quote_count: u64,
    entities: Entities,
    extended_entities: MediaEntities,
    in_reply_to_screen_name: Option<String>,
    in_reply_to_status_id_str: Option<String>,
    quoted_status_permalink: Permalink,
    retweeted_status_result: Box<Results<Visible>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MediaEntities {
    media: Vec<MediaItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct MediaItem {
    media_url_https: Option<String>,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Permalink {
    url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct NoteTweet {
    note_tweet_results: Results<Note>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Note {
    text: String,
    entity_set: Entities,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Entities {
    urls: Vec<Link>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Link {
    url: String,
    expanded_url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Views {
    count: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct CommunityNote {
    subtitle: NoteText,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct NoteText {
    text: String,
}

#[cfg(test)]
mod tests;
