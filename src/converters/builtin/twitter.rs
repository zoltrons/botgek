//! Twitter / X post data.
//!
//! - **FxTwitter** (`api.fxtwitter.com`): main source. Full text, media, first-level quote, views,
//!   community note; the language endpoint (`/tr`) returns X's Grok translation. Each tweet gets a
//!   **single** Fx request ([`fx_once`]): the first card data, a late translation and the gaps left
//!   by Vx all wait for the same response. With translation on, the request has the language suffix
//!   (a superset of the plain response).
//! - **VxTwitter** (`api.vxtwitter.com`): the only fallback, data only. Its translation is not
//!   used. `/dönüştür kaynak:vx` makes it the main source. It cuts long posts at their first late
//!   link and has no view count or verified mark.
//! - **X itself** ([`official`]): requested together with Vx, fills its gaps and translates before
//!   the card is sent. What it misses, enrichment fills from the Fx response.

use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use tracing::{debug, warn};

use super::media::card_image_url;
use super::preview::meta_value;
use super::translate::needs_translation;
use super::{
    Author, BuiltinPost, LinkPreview, Media, MediaKind, Stats, Translation, parse_timestamp,
    strip_trailing_media_links,
};
use crate::converters::parser::{ParsedPost, Platform};
use crate::settings::EngineSettings;

mod official;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct XDetails {
    pub bookmarks: Option<u64>,
    pub poll: Option<XPoll>,
    /// X can supply views before the shared Fx response supplies other fields.
    awaiting_fx: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct XPoll {
    pub choices: Vec<(String, u64)>,
    pub total: u64,
    pub ends: Option<i64>,
}

fn parse_poll(raw: &serde_json::Value) -> Option<XPoll> {
    let options = raw["choices"].as_array()?;
    if !(2..=4).contains(&options.len()) {
        return None;
    }
    let mut choices = Vec::new();
    let mut total = 0u64;
    for option in options {
        let label = option["label"].as_str()?.trim();
        if label.is_empty() || label.chars().count() > 100 {
            return None;
        }
        let votes = option["count"].as_u64()?;
        total = total.checked_add(votes)?;
        choices.push((
            label.split_whitespace().collect::<Vec<_>>().join(" "),
            votes,
        ));
    }
    let ends = raw["ends_at"].as_str().and_then(parse_timestamp);
    Some(XPoll {
        choices,
        total,
        ends,
    })
}

pub(super) async fn fresh_poll(client: &reqwest::Client, id: &str) -> Result<XPoll, String> {
    if !valid_id(id) {
        return Err("invalid poll id".into());
    }
    let url = format!("{FXTWITTER_URL}/i/status/{id}");
    let response: FxResponse = tokio::time::timeout(FX_TIMEOUT, super::get_json(client, &url))
        .await
        .map_err(|_| "poll timeout")??;
    response
        .tweet
        .and_then(|tweet| parse_poll(&tweet.poll))
        .ok_or_else(|| "poll unavailable".into())
}

const FXTWITTER_URL: &str = "https://api.fxtwitter.com";
const VXTWITTER_URL: &str = "https://api.vxtwitter.com";

static TWEET_URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:twitter\.com|x\.com)/([A-Za-z0-9_]{1,20})/status/(\d{1,25})")
        .expect("valid tweet regex")
});
static URL_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s<>()\[\]]+").expect("valid URL regex"));

/// Time given to the main source; when it runs out, ready fallback data carries the card. Fx is
/// bimodal: a cached tweet takes ~60 ms, a first request ~2.6 s (measured live, 2026-12). With
/// nothing in between, longer patience only delays the card; it goes out when Vx (~300 ms) arrives
/// and enrichment fills the gaps (`fill_gaps`).
const PRIMARY_PATIENCE: Duration = Duration::from_millis(150);
/// Limit of the shared Fx request (cold requests measured at 2.4–5.5 s).
const FX_TIMEOUT: Duration = Duration::from_secs(8);
/// How long an Fx response is shared: the card's enrichment (at most [`FX_TIMEOUT`]) gets the same
/// response without a new request. Kept short so Apps → Yenile sees fresh counts a few seconds
/// later.
const FX_SHARE_TTL: Duration = Duration::from_secs(15);

type FxReply = Option<Result<BuiltinPost, String>>;

/// Fx responses in flight or just finished (`id/lang/address` → response channel).
static FX_REPLIES: LazyLock<moka::sync::Cache<String, tokio::sync::watch::Receiver<FxReply>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(256)
            .time_to_live(FX_SHARE_TTL)
            .build()
    });
/// Longest wait for the stored verified marks; a busy database must not hold up the card.
const BADGE_WAIT: Duration = Duration::from_millis(100);
/// Longest wait for a replied-to parent post before the card is sent. X's own endpoint responds in
/// ~240 ms (measured live, 2026-12), so waiting up to this budget avoids an "(edited)" mark on
/// almost every reply card while staying near the 1 s target. Past this budget `enrich` fills the
/// parent in the background.
const PARENT_INLINE_WAIT: Duration = Duration::from_millis(500);
/// The external link card is fetched in `enrich` and never delays the card.
const LINK_PREVIEW_TIMEOUT: Duration = Duration::from_secs(2);
/// Requests after the card is sent (thread, parent post, late translation) are not on the critical
/// path.
const ENRICH_TIMEOUT: Duration = Duration::from_millis(4_000);
/// Grok sometimes returns one endlessly repeated letter. A longer run than this is such a failure,
/// unless the post has one too.
const LONGEST_RUN: usize = 20;
const TITLE_LIMIT: usize = 180;
const DESCRIPTION_LIMIT: usize = 400;
const OWN_HOSTS: [&str; 4] = ["x.com", "twitter.com", "t.co", "twimg.com"];
const TRAILING_PUNCTUATION: [char; 6] = ['.', ',', ';', ':', '!', '?'];

/// A fetched X post.
pub struct Fetched {
    pub post: BuiltinPost,
    /// `false`: fallback data or a missing translation; the next share tries the main source again.
    pub cacheable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Fx,
    Vx,
}

/// Shared context of the source requests for a single post.
struct Request<'a> {
    client: &'a reqwest::Client,
    url: &'a str,
    id: &'a str,
    engine: &'a EngineSettings,
    /// Login for Grok translations; only [`official`] uses it.
    x_auth_token: Option<&'a str>,
}

impl Source {
    /// With `language` the language (translated) endpoint is used.
    async fn get(self, req: &Request<'_>, language: Option<&str>) -> Result<BuiltinPost, String> {
        let Request {
            client,
            url,
            id,
            engine,
            ..
        } = *req;
        let suffix = language.map(|lang| format!("/{lang}")).unwrap_or_default();
        match self {
            Self::Fx => {
                let response: FxResponse =
                    super::get_json(client, &format!("{FXTWITTER_URL}/i/status/{id}{suffix}"))
                        .await?;
                if response.code.is_some_and(|code| code != 200) {
                    return Err(format!(
                        "fxtwitter did not return the post ({id}, code {:?}): {}",
                        response.code, response.message
                    ));
                }
                let tweet = response
                    .tweet
                    .ok_or_else(|| format!("no post in the fxtwitter response: {id}"))?;
                let mut post = fx_to_post(&tweet, url, engine);
                hide_reply_mentions(&mut post);
                Ok(post)
            }
            Self::Vx => {
                // vx needs a username in the path only for its shape; any segment works.
                let handle = TWEET_URL_REGEX
                    .captures(url)
                    .map_or("i".to_string(), |caps| caps[1].to_string());
                let vx_url = format!("{VXTWITTER_URL}/{handle}/status/{id}{suffix}");
                // A failed Vx request ends the wait for X: its data cannot carry a card alone.
                let (tweet, official) =
                    tokio::try_join!(super::get_json::<VxTweet>(client, &vx_url), async {
                        Ok(official::fetch(req).await)
                    })?;
                if tweet.tweet_id.is_none() {
                    return Err(format!("no post id in the vxtwitter response: {id}"));
                }
                let mut post = vx_to_post(&tweet, url);
                if let Some(official) = official {
                    complete_from_x(&mut post, &official, engine);
                }
                hide_reply_mentions(&mut post);
                Ok(post)
            }
        }
    }
}

/// Fx's single request and Vx run in parallel; the first usable data carries the card.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    engine: &EngineSettings,
    x_auth_token: Option<&str>,
) -> Result<Fetched, String> {
    let url = parsed.original_url.as_str();
    let id =
        extract_tweet_id(url).ok_or_else(|| format!("Twitter id could not be resolved: {url}"))?;
    let req = Request {
        client,
        url,
        id: &id,
        engine,
        x_auth_token,
    };
    let first = async {
        if engine.x_alternative_source {
            first_data(Source::Vx.get(&req, None), fx_once(&req)).await
        } else {
            first_data(fx_once(&req), Source::Vx.get(&req, None)).await
        }
    };
    let (post, from_fallback) = tokio::time::timeout(super::FETCH_FIRST_DATA_BUDGET, first)
        .await
        .map_err(|_| format!("X data did not arrive in time: {id}"))??;
    let mut fetched = Fetched {
        cacheable: !from_fallback && !translation_missing(&post, engine),
        post,
    };
    fetched.post.x.awaiting_fx = from_fallback != engine.x_alternative_source;
    fetched.post.thread_lookup = looks_like_thread(&fetched.post);
    // Fx data (the fallback of the alternative source) and Vx data completed by X have the marks.
    let need_badges = fetched.post.x.awaiting_fx && fetched.post.stats.views.is_none();
    let parent_id = missing_parent_id(&fetched.post);
    let (parent, ()) = tokio::join!(
        async { inline_parent_post(client, parent_id.as_deref()?, engine, x_auth_token).await },
        async {
            if need_badges {
                apply_known_badges(&mut fetched.post).await;
            }
        }
    );
    if let Some(parent) = parent {
        fetched.post.reply_to = Some(Box::new(parent));
    }
    Ok(fetched)
}

/// Account name and verified mark of the post and its quotes, in chain order.
fn badges(post: &BuiltinPost) -> Vec<(String, bool)> {
    super::avatar_emoji::chain(post)
        .map(|post| (post.author.handle.to_lowercase(), post.author.verified))
        .filter(|(handle, _)| !handle.is_empty())
        .collect()
}

/// Vx does not tell whether an account is verified: without X's own data the mark stored from an
/// earlier Fx response is used. An account seen for the first time gets it on its next card (no edit for it, like the
/// avatar).
async fn apply_known_badges(post: &mut BuiltinPost) {
    let accounts = badges(post);
    let lookup = crate::store::blocking(move || {
        accounts
            .into_iter()
            .map(|(handle, _)| handle)
            .filter(|handle| crate::store::is_verified(handle))
            .collect::<Vec<_>>()
    });
    let Ok(verified) = tokio::time::timeout(BADGE_WAIT, lookup).await else {
        debug!("Verified marks were not read in time: {}", post.url);
        return;
    };
    mark_verified(post, &verified);
}

fn mark_verified(post: &mut BuiltinPost, verified: &[String]) {
    let mut next = Some(post);
    while let Some(post) = next {
        post.author.verified |= verified.contains(&post.author.handle.to_lowercase());
        next = post.quote.as_deref_mut();
    }
}

/// Fx language suffix: with auto translation on, the language endpoint (a superset of the plain
/// response) is requested.
fn fx_language(engine: &EngineSettings) -> Option<String> {
    engine
        .auto_translate
        .then(|| engine.translation_target.clone())
}

/// Sharing key. The link is not part of it: Vx may write `twitter.com/…` and the user `x.com/…`;
/// the Fx response carries its own link, so it does not depend on the one requested.
fn fx_key(id: &str, language: Option<&str>) -> String {
    format!("{id}/{}", language.unwrap_or_default())
}

/// The **single** Fx request for this tweet. It runs in its own task, so it is not cut off when the
/// card goes out with Vx data; enrichment ([`enrich`]) waits for the same response. The response is
/// shared for [`FX_SHARE_TTL`]; an error reaches only the current waiters and the next call
/// requests again.
async fn fx_once(req: &Request<'_>) -> Result<BuiltinPost, String> {
    let language = fx_language(req.engine);
    let key = fx_key(req.id, language.as_deref());
    let mut reply = FX_REPLIES.get_with(key.clone(), || {
        let (sender, receiver) = tokio::sync::watch::channel(None);
        let (client, url, id) = (req.client.clone(), req.url.to_string(), req.id.to_string());
        let engine = req.engine.clone();
        tokio::spawn(async move {
            let req = Request {
                client: &client,
                url: &url,
                id: &id,
                engine: &engine,
                x_auth_token: None,
            };
            let result =
                tokio::time::timeout(FX_TIMEOUT, Source::Fx.get(&req, language.as_deref()))
                    .await
                    .unwrap_or_else(|_| Err(format!("fxtwitter did not respond in time: {id}")));
            let failed = result.is_err();
            let badges = result.as_ref().map(badges).unwrap_or_default();
            let _ = sender.send(Some(result));
            // The waiters got the error; the next share (after a brief outage) should try again.
            if failed {
                FX_REPLIES.invalidate(&key);
            }
            crate::store::blocking(move || {
                for (handle, verified) in badges {
                    crate::store::record_verified(&handle, verified);
                }
            })
            .await;
        });
        receiver
    });
    let result = reply
        .wait_for(Option::is_some)
        .await
        .map_err(|_| "the fxtwitter task ended without a response".to_string())?
        .clone();
    result.unwrap_or_else(|| Err("the fxtwitter response is empty".into()))
}

/// First usable data; the second value tells whether it came from the fallback. Both run in
/// parallel from the start: the main source is awaited until [`PRIMARY_PATIENCE`], then the first
/// successful response wins.
async fn first_data(
    primary: impl Future<Output = Result<BuiltinPost, String>>,
    fallback: impl Future<Output = Result<BuiltinPost, String>>,
) -> Result<(BuiltinPost, bool), String> {
    let deadline = tokio::time::Instant::now() + PRIMARY_PATIENCE;
    tokio::pin!(primary);
    tokio::pin!(fallback);
    let (mut main, mut backup) = (None, None);
    loop {
        match (main.take(), backup.take()) {
            (Some(Ok(post)), _) => return Ok((post, false)),
            (Some(Err(err)), Some(result)) => {
                warn!("X main source failed, using the fallback: {err}");
                return result
                    .map(|post| (post, true))
                    .map_err(|fb_err| format!("{err} | {fb_err}"));
            }
            (None, Some(Ok(post))) if tokio::time::Instant::now() >= deadline => {
                return Ok((post, true));
            }
            pending => (main, backup) = pending,
        }
        tokio::select! {
            biased;
            result = &mut primary, if main.is_none() => main = Some(result),
            result = &mut fallback, if backup.is_none() => backup = Some(result),
            () = tokio::time::sleep_until(deadline), if tokio::time::Instant::now() < deadline => {}
        }
    }
}

fn post_needs_translation(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    engine.auto_translate
        && post.translation.is_none()
        && !post.text.trim().is_empty()
        && needs_translation(
            post.language.as_deref(),
            &engine.translation_target,
            &engine.translation_skip,
        )
}

/// Does the post or its visible quote have text that needs a translation but has none?
pub(super) fn translation_missing(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    post_needs_translation(post, engine)
        || (engine.show_quote
            && post
                .quote
                .as_deref()
                .is_some_and(|quote| post_needs_translation(quote, engine)))
}

/// Does a post without media, quote or preview have an external link?
fn needs_link_preview(post: &BuiltinPost) -> bool {
    post.media.is_empty()
        && post.quote.is_none()
        && post.link_preview.is_none()
        && external_link(&post.text).is_some()
}

/// Only the author's reply to their own tweet counts as a thread.
fn looks_like_thread(post: &BuiltinPost) -> bool {
    post.reply_to.as_deref().is_some_and(|parent| {
        parent
            .author
            .handle
            .eq_ignore_ascii_case(post.author.handle.trim())
    })
}

/// Extra data resolved in parallel after the card is sent: thread position, parent post text, late
/// translation and external link preview. `None` if there is nothing to add.
pub async fn enrich(
    client: &reqwest::Client,
    post: &BuiltinPost,
    engine: &EngineSettings,
) -> Option<BuiltinPost> {
    if !needs_enrichment(post, engine) {
        return None;
    }
    let id = extract_tweet_id(&post.url)?;
    let parent_id = parent_id_to_enrich(post, engine);
    let preview_url = needs_link_preview(post)
        .then(|| external_link(&post.text))
        .flatten();
    let req = Request {
        client,
        url: &post.url,
        id: &id,
        engine,
        x_auth_token: None,
    };
    let (parent, position, preview, full) = tokio::join!(
        // `fetch` already tried X inline for a known `parent_id`; go straight to Fx here.
        async { parent_post(client, parent_id.as_deref()?, engine, false).await },
        async {
            if !post.thread_lookup {
                return None;
            }
            Some(thread_position(client, &id).await)
        },
        async { fetch_link_preview(preview_url.as_deref()?).await },
        async {
            if !(translation_missing(post, engine) || has_gaps(post)) {
                return None;
            }
            // No separate timeout: the request ends within its own `FX_TIMEOUT` (a cold `/tr` can
            // take 5.5 s and there is no other translation source, so a shorter wait would waste
            // the response).
            fx_once(&req)
                .await
                .inspect_err(|err| debug!("Background Fx request failed: {err}"))
                .ok()
        },
    );
    let mut enriched = post.clone();
    if let Some(full) = full {
        complete_from_fx(&mut enriched, &full, engine);
        enriched.x.awaiting_fx = false;
    }
    let parent = match parent {
        Some(parent) => Some(parent),
        // Only fetch here when `full` just discovered a parent that was not tried above.
        None if parent_id.is_none() => match parent_id_to_enrich(&enriched, engine) {
            Some(id) => parent_post(client, &id, engine, !engine.auto_translate).await,
            None => None,
        },
        None => None,
    };
    if let Some(parent) = parent {
        apply_parent(&mut enriched, parent, engine);
    }
    // A failed request leaves the marker on: the cached post tries again on the next share.
    if let Some(Some(position)) = position {
        enriched.thread_lookup = false;
        enriched.thread_position = position.or(post.thread_position);
    }
    if let Some(preview) = preview {
        if let Some(url) = preview_url.as_deref()
            && let Some(rest) = strip_trailing_link(&enriched.text, url)
        {
            enriched.text = rest;
        }
        enriched.link_preview = Some(preview);
    }
    Some(enriched)
}

pub fn needs_enrichment(post: &BuiltinPost, engine: &EngineSettings) -> bool {
    has_gaps(post)
        || post.thread_lookup
        || post
            .reply_to
            .as_deref()
            .is_some_and(|parent| parent_needs_enrichment(parent, engine))
        || translation_missing(post, engine)
        || needs_link_preview(post)
}

/// Did the card go out with plain Vx data? Vx has no view count; an old tweet without views on Fx also
/// matches, but that costs only one background request (the card is not edited).
fn has_gaps(post: &BuiltinPost) -> bool {
    post.x.awaiting_fx || post.stats.views.is_none()
}

/// Fills Vx's gaps from Fx: views, verified mark, community note and cut-off long text. The text changes only if
/// Fx's text continues Vx's: a mere formatting difference must not trigger an edit.
fn fill_gaps(post: &mut BuiltinPost, full: &BuiltinPost) {
    post.stats.views = post.stats.views.or(full.stats.views);
    post.x.bookmarks = post.x.bookmarks.or(full.x.bookmarks);
    if post.x.poll.is_none() {
        post.x.poll.clone_from(&full.x.poll);
    }
    if post.stats.quotes == 0 {
        post.stats.quotes = full.stats.quotes;
    }
    post.author.verified |= full.author.verified;
    if post.community_note.is_none() {
        post.community_note.clone_from(&full.community_note);
    }
    if post.reply_to.is_none() {
        post.reply_to.clone_from(&full.reply_to);
    }
    let cut = post.text.trim_end().trim_end_matches(['…', '.']).trim_end();
    // Fx already stripped leading `@user` reply mentions while a plain Vx post without `reply_to`
    // kept them; compare against the mention-stripped prefix too so cut-off long replies recover.
    let stripped = post.reply_to.is_some().then(|| strip_reply_mentions(cut));
    let exact = full.text.starts_with(cut);
    let (continues, base_len) = if exact {
        (true, post.text.chars().count())
    } else if let Some(clean) = stripped.as_deref()
        && !clean.is_empty()
        && full.text.starts_with(clean)
    {
        (true, clean.chars().count())
    } else {
        (false, 0)
    };
    if continues && full.text.chars().count() > base_len {
        post.text.clone_from(&full.text);
    }
}

/// Completes Vx data with X's own before the card is sent. The quote is filled only here: a late
/// change in it would edit the card.
fn complete_from_x(post: &mut BuiltinPost, full: &BuiltinPost, engine: &EngineSettings) {
    if let (Some(quote), Some(full)) = (post.quote.as_deref_mut(), full.quote.as_deref()) {
        fill_gaps(quote, full);
    }
    complete_from_fx(post, full, engine);
}

/// Completes the card with a single Fx response: Vx's gaps and a missing translation (root and
/// quote). The order matters: the translation step strips the link card's address from the text
/// again; filling the gaps later would bring it back.
fn complete_from_fx(post: &mut BuiltinPost, full: &BuiltinPost, engine: &EngineSettings) {
    fill_gaps(post, full);
    apply_translation_from(post, full, engine);
}

/// Copies `candidate`'s translation only into missing fields (root and/or quote).
fn apply_translation_from(
    target: &mut BuiltinPost,
    candidate: &BuiltinPost,
    engine: &EngineSettings,
) {
    let copy = |target: &mut BuiltinPost, candidate: &BuiltinPost| {
        if target.translation.is_none()
            && candidate.translation.is_some()
            && !candidate.text.trim().is_empty()
        {
            target.text.clone_from(&candidate.text);
            target.translation.clone_from(&candidate.translation);
            target.author.verified |= candidate.author.verified;
        }
    };
    copy(target, candidate);
    // The translated text must not bring the leading reply mentions back.
    hide_reply_mentions(target);
    // The link card carries the address: the translation must not bring the trailing bare address
    // back.
    if target.link_preview.is_some()
        && let Some(url) = external_link(&target.text)
        && let Some(rest) = strip_trailing_link(&target.text, &url)
    {
        target.text = rest;
    }
    if engine.show_quote
        && let (Some(target), Some(candidate)) =
            (target.quote.as_deref_mut(), candidate.quote.as_deref())
    {
        copy(target, candidate);
    }
}

/// The source gave only the id of the parent post.
fn parent_missing(parent: &BuiltinPost) -> bool {
    parent.text.trim().is_empty() && parent.media.is_empty()
}

fn parent_needs_enrichment(parent: &BuiltinPost, engine: &EngineSettings) -> bool {
    parent_missing(parent) || post_needs_translation(parent, engine)
}

fn missing_parent_id(post: &BuiltinPost) -> Option<String> {
    post.reply_to
        .as_deref()
        .filter(|parent| parent_missing(parent))
        .and_then(|parent| extract_tweet_id(&parent.url))
}

fn parent_id_to_enrich(post: &BuiltinPost, engine: &EngineSettings) -> Option<String> {
    post.reply_to
        .as_deref()
        .filter(|parent| parent_needs_enrichment(parent, engine))
        .and_then(|parent| extract_tweet_id(&parent.url))
}

fn apply_parent(enriched: &mut BuiltinPost, parent: BuiltinPost, engine: &EngineSettings) {
    if enriched.reply_to.as_deref().is_none_or(parent_missing) {
        enriched.reply_to = Some(Box::new(parent));
    } else if let Some(existing) = enriched.reply_to.as_deref_mut() {
        apply_translation_from(existing, &parent, engine);
    }
}

async fn inline_parent_post(
    client: &reqwest::Client,
    id: &str,
    engine: &EngineSettings,
    x_auth_token: Option<&str>,
) -> Option<BuiltinPost> {
    let mut parent = official::fetch_plain(client, id, PARENT_INLINE_WAIT).await?;
    finish_parent(&mut parent);
    if post_needs_translation(&parent, engine) && x_auth_token.is_some() {
        let req = Request {
            client,
            url: &parent.url,
            id,
            engine,
            x_auth_token,
        };
        parent = official::translate_one(&req, &parent).await;
        hide_reply_mentions(&mut parent);
    }
    Some(parent)
}

fn finish_parent(parent: &mut BuiltinPost) {
    hide_reply_mentions(parent);
    // Only one level of context.
    parent.reply_to = None;
    parent.quote = None;
}

async fn parent_post(
    client: &reqwest::Client,
    id: &str,
    engine: &EngineSettings,
    try_x: bool,
) -> Option<BuiltinPost> {
    let url = format!("https://x.com/i/status/{id}");
    let req = Request {
        client,
        url: &url,
        id,
        engine,
        x_auth_token: None,
    };
    let budget = if engine.auto_translate {
        FX_TIMEOUT
    } else {
        ENRICH_TIMEOUT
    };
    let mut parent = tokio::time::timeout(budget, async {
        if try_x && let Some(post) = official::fetch_plain(client, id, official::POST_WAIT).await {
            return Some(post);
        }
        Source::Fx
            .get(&req, None)
            .await
            .inspect_err(|err| debug!("Replied-to X post could not be fetched ({id}): {err}"))
            .ok()
    })
    .await
    .ok()??;
    finish_parent(&mut parent);
    Some(parent)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxThread {
    thread: Vec<FxThreadItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxThreadItem {
    id: String,
}

/// `None`: the request failed (the next share tries again). `Some(None)`: the thread is a single
/// post.
async fn thread_position(client: &reqwest::Client, id: &str) -> Option<Option<(u32, u32)>> {
    let ids = thread_ids(client, id).await?;
    Some(position_in(ids.iter().map(String::as_str), id))
}

/// Reuse the position lookup for reader clicks without caching private response state.
pub(super) async fn thread_ids(
    client: &reqwest::Client,
    id: &str,
) -> Option<std::sync::Arc<Vec<String>>> {
    type Ids = std::sync::Arc<Vec<String>>;
    static THREADS: LazyLock<moka::sync::Cache<String, Ids>> = LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(300))
            .build()
    });
    if !valid_id(id) {
        return None;
    }
    if let Some(ids) = THREADS.get(id) {
        return Some(ids);
    }
    let url = format!("{FXTWITTER_URL}/2/thread/{id}");
    let thread: FxThread = tokio::time::timeout(ENRICH_TIMEOUT, super::get_json(client, &url))
        .await
        .ok()?
        .inspect_err(|err| debug!("X thread position could not be fetched ({id}): {err}"))
        .ok()?;
    let ids: Ids = std::sync::Arc::new(thread.thread.into_iter().map(|item| item.id).collect());
    if !valid_thread_ids(&ids, id) {
        return None;
    }
    THREADS.insert(id.to_owned(), ids.clone());
    Some(ids)
}

fn valid_thread_ids(ids: &[String], anchor: &str) -> bool {
    let mut seen = std::collections::HashSet::with_capacity(ids.len());
    ids.len() <= 1000
        && ids
            .iter()
            .all(|item| valid_id(item) && seen.insert(item.as_str()))
        && seen.contains(anchor)
}

pub(super) fn valid_id(id: &str) -> bool {
    (1..=25).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

/// 1-based position and total; `None` if the list has one item.
fn position_in<'a>(ids: impl Iterator<Item = &'a str>, id: &str) -> Option<(u32, u32)> {
    let ids: Vec<&str> = ids.collect();
    let index = ids.iter().position(|item| *item == id)?;
    (ids.len() > 1).then(|| (index as u32 + 1, ids.len() as u32))
}

async fn fetch_link_preview(url: &str) -> Option<LinkPreview> {
    let (target, html) = tokio::time::timeout(LINK_PREVIEW_TIMEOUT, super::safe_http::preview(url))
        .await
        .ok()?
        .inspect_err(|err| debug!("Link preview could not be fetched ({url}): {err}"))
        .ok()?;
    build_link_preview(&target, &html)
}

/// Makes third-party OG tags safe for Markdown; the target address is percent-encoded so the page
/// cannot inject a fake masked link. `og:url` cannot replace the validated address.
fn build_link_preview(target: &str, html: &str) -> Option<LinkPreview> {
    let page = url::Url::parse(target).ok()?;
    let graph = super::opengraph::parse_open_graph(html);
    let preview = LinkPreview {
        site_name: meta_value(graph.site_name, 80)
            .or_else(|| host_label(target))
            .map(|site| super::preview::escape_preview_markdown(&site)),
        title: meta_value(graph.title, TITLE_LIMIT).map(|title| super::preview::plain_text(&title)),
        description: meta_value(graph.description, DESCRIPTION_LIMIT)
            .map(|text| super::preview::escape_preview_markdown(&text)),
        image: graph.image.and_then(|raw| link_preview_image(&page, &raw)),
        url: super::preview::link_url(&page),
    };
    (!preview.is_empty()).then_some(preview)
}

/// A relative or cut-off image address makes Discord reject the whole card with 400.
fn link_preview_image(page: &url::Url, raw: &str) -> Option<String> {
    let image = page.join(raw.trim()).ok()?;
    (matches!(image.scheme(), "http" | "https")
        && image.host_str().is_some()
        && image.as_str().len() <= 2048)
        .then(|| image.to_string())
}

/// If the text ends with `url`, the text without it; the match must be a whole word.
fn strip_trailing_link(text: &str, url: &str) -> Option<String> {
    let rest = text
        .trim_end()
        .trim_end_matches(TRAILING_PUNCTUATION)
        .strip_suffix(url)?;
    (rest.is_empty() || rest.ends_with(char::is_whitespace)).then(|| rest.trim_end().to_string())
}

/// First non-X link in the text.
fn external_link(text: &str) -> Option<String> {
    URL_REGEX
        .find_iter(text)
        .map(|found| found.as_str().trim_end_matches(TRAILING_PUNCTUATION))
        .find(|url| {
            url::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(|host| !is_own_host(host)))
                .unwrap_or(false)
        })
        .map(str::to_string)
}

/// Subdomains count too (`mobile.twitter.com`, `pbs.twimg.com`).
fn is_own_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    OWN_HOSTS.iter().any(|own| {
        host.strip_suffix(own)
            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('.'))
    })
}

/// Fallback label for a page without a site name: `https://www.bbc.com/x` → `bbc.com`.
fn host_label(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.trim_start_matches("www.");
    (!host.is_empty() && !is_own_host(host)).then(|| host.to_string())
}

/// An empty display name falls back to the username.
fn x_author(name: Option<&str>, handle: &str, avatar: Option<String>, verified: bool) -> Author {
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(handle);
    let mut author = Author::new(name, handle);
    author.avatar = avatar;
    author.verified = verified;
    author.profile_url = (!handle.is_empty()).then(|| format!("https://x.com/{handle}"));
    author
}

/// The sources give only the username and id of the parent post.
fn reply_parent(handle: Option<&str>, id: Option<&str>) -> Option<Box<BuiltinPost>> {
    let handle = handle.map(str::trim).filter(|handle| !handle.is_empty())?;
    let url = status_url(Some(handle), id?)?;
    Some(Box::new(BuiltinPost::new(
        Platform::Twitter,
        url,
        x_author(None, handle, None, false),
    )))
}

/// The id must be numeric; an invalid username is replaced with X's `i` path.
fn status_url(handle: Option<&str>, id: &str) -> Option<String> {
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let handle = handle
        .filter(|handle| {
            !handle.is_empty()
                && handle
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .unwrap_or("i");
    Some(format!("https://x.com/{handle}/status/{id}"))
}

fn canonical_x_url(url: &str) -> String {
    if let Ok(mut parsed) = url::Url::parse(url)
        && let Some(host) = parsed.host_str()
        && (host == "twitter.com" || host.ends_with(".twitter.com"))
    {
        let _ = parsed.set_host(Some("x.com"));
        return parsed.into();
    }
    url.to_string()
}

/// Same rounding for every source: a 13.65 s video is "0:14" everywhere.
fn duration_secs(millis: u64) -> u64 {
    millis.div_ceil(1000)
}

fn extract_tweet_id(url: &str) -> Option<String> {
    TWEET_URL_REGEX
        .captures(url)
        .map(|caps| caps[2].to_string())
}

/// Short path for the text pager; the username is not needed to fetch the post.
pub fn compact_path(url: &str) -> Option<String> {
    extract_tweet_id(url).map(|id| format!("i/status/{id}"))
}

/// Tweet link in the text; on a bot card the `[Link](...)` line is searched first (the quote header
/// comes before it). fxtwitter/vxtwitter/fixupx domains match too.
pub fn find_tweet_url(text: &str) -> Option<String> {
    text.split("[Link](")
        .skip(1)
        .filter_map(|rest| rest.split(')').next())
        .find_map(|link| TWEET_URL_REGEX.captures(link))
        .or_else(|| TWEET_URL_REGEX.captures(text))
        .map(|caps| format!("https://x.com/{}/status/{}", &caps[1], &caps[2]))
}

/// Why `/gif-yap` found no result.
#[derive(Debug, PartialEq, Eq)]
pub enum GifError {
    /// The post could not be read (deleted, private, service error).
    Unreadable(String),
    /// All videos of the post are longer than `animated_webp::MAX_DURATION_MS`.
    TooLong,
}

/// `/gif-yap`: source MP4s (highest bitrate) of the tweet's videos, or else the quote's. The bot
/// itself turns them into animated WebP (`animated_webp`).
pub async fn gif_sources_for(client: &reqwest::Client, url: &str) -> Result<Vec<String>, GifError> {
    let id = extract_tweet_id(url)
        .ok_or_else(|| GifError::Unreadable("Not a valid X/Twitter post link.".into()))?;
    let response: FxResponse = super::get_json(client, &format!("{FXTWITTER_URL}/i/status/{id}"))
        .await
        .map_err(GifError::Unreadable)?;
    let tweet = response
        .tweet
        .ok_or_else(|| GifError::Unreadable(format!("no post in the fxtwitter response: {id}")))?;
    let mut videos = gif_sources(&tweet);
    if videos.is_empty()
        && let Some(quote) = tweet.quote.as_deref()
    {
        videos = gif_sources(quote);
    }
    let found = videos.len();
    let short = short_enough(videos);
    if found > 0 && short.is_empty() {
        return Err(GifError::TooLong);
    }
    Ok(short)
}

/// Drops videos over the duration limit (an unknown duration is checked during conversion).
fn short_enough(videos: Vec<(String, Option<f64>)>) -> Vec<String> {
    let max_secs = super::animated_webp::MAX_DURATION_MS as f64 / 1000.0;
    videos
        .into_iter()
        .filter(|(_, duration)| duration.is_none_or(|secs| secs <= max_secs))
        .map(|(url, _)| url)
        .collect()
}

/// Source mp4s of the videos to turn into GIFs (`video.twimg.com`): the highest-bitrate (source
/// quality) version of each and its duration in seconds. Videos that cannot be converted do not
/// count: if the tweet has no others, the quote is used.
fn gif_sources(tweet: &FxTweet) -> Vec<(String, Option<f64>)> {
    tweet
        .media
        .videos
        .iter()
        .filter_map(|video| {
            mp4s(video)
                .max_by_key(|format| format.bitrate.unwrap_or(0))
                .and_then(|format| format.url.as_deref())
                .or(video.url.as_deref())
                .filter(|url| super::media::is_twimg_mp4(url))
                .map(|url| (url.to_string(), video.duration))
        })
        .collect()
}

/// Applies the source's translation. Only for languages that need it, and only X's own (Grok)
/// translation; FxEmbed's DeepL fallback is ignored.
fn apply_translation(
    post: &mut BuiltinPost,
    text: Option<&str>,
    source: Option<&str>,
    engine: &EngineSettings,
) {
    // Grok sometimes returns the text untranslated; counting that as a translation would edit the
    // card for nothing.
    let text = text.map(str::trim).filter(|text| {
        !text.is_empty()
            && *text != post.text.trim()
            && longest_run(text) <= longest_run(&post.text).max(LONGEST_RUN)
    });
    if let Some(text) = text
        && needs_translation(
            post.language.as_deref(),
            &engine.translation_target,
            &engine.translation_skip,
        )
    {
        post.text = strip_trailing_media_links(text);
        post.translation = Some(Translation {
            source: source.map(str::to_string).or_else(|| post.language.clone()),
        });
    }
}

/// Length of the longest repetition of one character.
fn longest_run(text: &str) -> usize {
    let (mut longest, mut run, mut last) = (0, 0, None);
    for letter in text.chars() {
        run = if last == Some(letter) { run + 1 } else { 1 };
        longest = longest.max(run);
        last = Some(letter);
    }
    longest
}

fn non_empty(text: Option<&str>) -> Option<String> {
    text.map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

// FxTwitter

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxResponse {
    code: Option<u16>,
    message: String,
    tweet: Option<FxTweet>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxTweet {
    id: Option<String>,
    url: Option<String>,
    text: String,
    lang: Option<String>,
    created_at: Option<String>,
    created_timestamp: Option<i64>,
    author: FxAuthor,
    likes: u64,
    retweets: u64,
    replies: u64,
    quotes: u64,
    bookmarks: Option<u64>,
    poll: serde_json::Value,
    views: Option<u64>,
    possibly_sensitive: bool,
    community_note: Option<FxText>,
    media: FxMedia,
    quote: Option<Box<FxTweet>>,
    translation: Option<FxTranslation>,
    replying_to: Option<String>,
    replying_to_status: Option<String>,
    /// X Article: the text is only the article address, the content is here.
    article: Option<FxArticle>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxAuthor {
    name: Option<String>,
    screen_name: String,
    avatar_url: Option<String>,
    verification: FxVerification,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxVerification {
    verified: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxText {
    text: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxArticle {
    id: Option<String>,
    title: Option<String>,
    preview_text: Option<String>,
    cover_media: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxMedia {
    all: Vec<FxMediaItem>,
    photos: Vec<FxMediaItem>,
    videos: Vec<FxMediaItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxMediaItem {
    #[serde(rename = "type")]
    kind: String,
    url: Option<String>,
    thumbnail_url: Option<String>,
    #[serde(rename = "altText")]
    alt_text: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    /// Seconds (fractional).
    duration: Option<f64>,
    formats: Vec<FxFormat>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxFormat {
    url: Option<String>,
    container: Option<String>,
    bitrate: Option<u64>,
    width: Option<u32>,
    height: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FxTranslation {
    text: Option<String>,
    source_lang: Option<String>,
    /// X's own translation is `grok`; the FxEmbed fallback has another value such as `deepl`.
    provider: Option<String>,
}

fn fx_to_post(tweet: &FxTweet, fallback_url: &str, engine: &EngineSettings) -> BuiltinPost {
    let author = &tweet.author;
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        canonical_x_url(tweet.url.as_deref().unwrap_or(fallback_url)),
        x_author(
            author.name.as_deref(),
            &author.screen_name,
            author.avatar_url.clone(),
            author.verification.verified,
        ),
    );
    post.text = strip_trailing_media_links(&tweet.text);
    post.language = non_empty(tweet.lang.as_deref());
    post.created_at = tweet
        .created_timestamp
        .or_else(|| tweet.created_at.as_deref().and_then(parse_timestamp));
    post.stats = Stats {
        replies: tweet.replies,
        reposts: tweet.retweets,
        likes: tweet.likes,
        quotes: tweet.quotes,
        views: tweet.views,
    };
    post.x.bookmarks = tweet.bookmarks.filter(|n| *n > 0);
    post.x.poll = parse_poll(&tweet.poll);
    post.sensitive = tweet.possibly_sensitive;
    post.community_note = tweet
        .community_note
        .as_ref()
        .and_then(|note| non_empty(note.text.as_deref()));
    let items = if tweet.media.all.is_empty() {
        tweet
            .media
            .photos
            .iter()
            .chain(&tweet.media.videos)
            .collect::<Vec<_>>()
    } else {
        tweet.media.all.iter().collect()
    };
    post.media = items.into_iter().filter_map(fx_media).collect();
    post.link_preview = tweet.article.as_ref().and_then(fx_article_preview);
    post.reply_to = reply_parent(
        tweet.replying_to.as_deref(),
        tweet.replying_to_status.as_deref(),
    );
    post.quote = tweet.quote.as_deref().and_then(|quoted| {
        let url = quoted
            .url
            .as_deref()
            .filter(|url| !url.trim().is_empty())
            .map(canonical_x_url)
            .or_else(|| status_url(Some(&quoted.author.screen_name), quoted.id.as_deref()?))?;
        Some(Box::new(fx_to_post(quoted, &url, engine)))
    });
    fx_translation(&mut post, tweet.translation.as_ref(), engine);
    post
}

/// X does not show the leading `@user` list of a reply; the card's "Yanıtlanan" line says who was
/// replied to. Only on the main post: a quote block has no such line.
fn hide_reply_mentions(post: &mut BuiltinPost) {
    if post.reply_to.is_some() {
        post.text = strip_reply_mentions(&post.text);
    }
}

/// Drops the leading `@user` list; a text made only of mentions stays as is.
fn strip_reply_mentions(text: &str) -> String {
    let mut rest = text.trim_start();
    while let Some(after) = rest.strip_prefix('@') {
        let len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let tail = &after[len..];
        // "@bungie's": the mention is part of the sentence and stays.
        if len == 0 || !(tail.is_empty() || tail.starts_with(char::is_whitespace)) {
            break;
        }
        rest = tail.trim_start();
    }
    if rest.is_empty() {
        text.to_string()
    } else {
        rest.to_string()
    }
}

/// Without an X translation FxEmbed falls back to its own (DeepL); only X's Grok translation is
/// accepted.
fn fx_translation(
    post: &mut BuiltinPost,
    translation: Option<&FxTranslation>,
    engine: &EngineSettings,
) {
    let Some(translation) = translation else {
        return;
    };
    let provider = translation
        .provider
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if provider.contains("grok") || provider == "xai" || provider == "x-ai" {
        apply_translation(
            post,
            translation.text.as_deref(),
            translation.source_lang.as_deref(),
            engine,
        );
    } else {
        debug!(
            "Translation did not come from Grok ({provider:?}), not used: {}",
            post.url
        );
    }
}

/// An X Article becomes a link card with title, summary and cover, as in X's interface.
fn fx_article_preview(article: &FxArticle) -> Option<LinkPreview> {
    let page = url::Url::parse(&format!(
        "https://x.com/i/article/{}",
        article.id.as_deref()?
    ))
    .ok()?;
    let cover = article
        .cover_media
        .as_ref()
        .and_then(|cover| cover.pointer("/media_info/original_img_url")?.as_str());
    let preview = LinkPreview {
        site_name: Some("X Makalesi".to_string()),
        title: meta_value(article.title.clone(), TITLE_LIMIT)
            .map(|t| super::preview::plain_text(&t)),
        description: meta_value(article.preview_text.clone(), DESCRIPTION_LIMIT)
            .map(|text| super::preview::escape_preview_markdown(&text)),
        image: cover.and_then(|raw| link_preview_image(&page, raw)),
        url: super::preview::link_url(&page),
    };
    (!preview.is_empty()).then_some(preview)
}

fn mp4s(item: &FxMediaItem) -> impl Iterator<Item = &FxFormat> {
    item.formats
        .iter()
        .filter(|format| format.container.as_deref() == Some("mp4"))
}

fn fx_media(item: &FxMediaItem) -> Option<Media> {
    let url = item.url.as_deref()?;
    let (kind, url) = match item.kind.as_str() {
        // The image comes from the CDN in full resolution (name=orig).
        "photo" => (MediaKind::Image, card_image_url(url)),
        // The video is not downloaded but plays from the CDN: no Discord limit, so the highest
        // bitrate is picked.
        "video" => (
            MediaKind::Video,
            mp4s(item)
                .max_by_key(|format| format.bitrate.unwrap_or(0))
                .and_then(|format| format.url.clone())
                .unwrap_or_else(|| url.to_string()),
        ),
        // The GIF service address is derived from the `tweet_video` mp4.
        "gif" => (MediaKind::Gif, url.to_string()),
        _ => return None,
    };
    Some(Media {
        alt: item.alt_text.clone(),
        kind,
        url,
        poster: item.thumbnail_url.clone(),
        width: item.width,
        height: item.height,
        duration: item
            .duration
            .filter(|seconds| seconds.is_finite())
            .map(|seconds| duration_secs((seconds.max(0.0) * 1000.0).round() as u64)),
    })
}

// VxTwitter

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxTweet {
    #[serde(rename = "tweetID")]
    tweet_id: Option<String>,
    #[serde(rename = "tweetURL")]
    tweet_url: Option<String>,
    text: String,
    user_name: Option<String>,
    user_screen_name: String,
    user_profile_image_url: Option<String>,
    date_epoch: Option<i64>,
    likes: u64,
    retweets: u64,
    replies: u64,
    lang: Option<String>,
    possibly_sensitive: bool,
    media_extended: Vec<VxMedia>,
    qrt: Option<Box<VxTweet>>,
    #[serde(rename = "communityNote")]
    community_note: Option<String>,
    #[serde(rename = "replyingTo")]
    replying_to: Option<String>,
    #[serde(rename = "replyingToID")]
    replying_to_id: Option<String>,
    /// Filled only with X's Grok translation; no provider check needed. Pure retweet: vx puts the
    /// real content here and leaves the outer text empty.
    retweet: Option<Box<VxTweet>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxMedia {
    url: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    size: VxSize,
    thumbnail_url: Option<String>,
    duration_millis: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct VxSize {
    width: Option<u32>,
    height: Option<u32>,
}

fn vx_to_post(tweet: &VxTweet, fallback_url: &str) -> BuiltinPost {
    if let Some(inner) = tweet.retweet.as_deref() {
        let mut post = vx_to_post(inner, fallback_url);
        post.quote = None;
        return post;
    }
    let handle = tweet.user_screen_name.as_str();
    let url = non_empty(tweet.tweet_url.as_deref())
        .or_else(|| status_url(Some(handle), tweet.tweet_id.as_deref()?))
        .unwrap_or_else(|| fallback_url.to_string());
    let mut post = BuiltinPost::new(
        Platform::Twitter,
        canonical_x_url(&url),
        x_author(
            tweet.user_name.as_deref(),
            handle,
            tweet.user_profile_image_url.clone(),
            false,
        ),
    );
    post.text = strip_trailing_media_links(&super::unescape_html(&tweet.text));
    post.language = non_empty(tweet.lang.as_deref());
    post.created_at = tweet.date_epoch;
    post.stats = Stats {
        replies: tweet.replies,
        reposts: tweet.retweets,
        likes: tweet.likes,
        quotes: 0,
        views: None,
    };
    post.sensitive = tweet.possibly_sensitive;
    post.media = tweet.media_extended.iter().filter_map(vx_media).collect();
    post.quote = tweet
        .qrt
        .as_deref()
        .map(|quote| Box::new(vx_to_post(quote, "")));
    post.community_note = non_empty(tweet.community_note.as_deref());
    post.reply_to = reply_parent(
        tweet.replying_to.as_deref(),
        tweet.replying_to_id.as_deref(),
    );
    post
}

fn vx_media(item: &VxMedia) -> Option<Media> {
    let url = item.url.clone()?;
    let kind = match item.kind.as_deref() {
        Some("video") => MediaKind::Video,
        Some("gif") => MediaKind::Gif,
        Some("image") | None => MediaKind::Image,
        Some(other) => {
            debug!("Unknown vx media type skipped ({other}): {url}");
            return None;
        }
    };
    Some(Media {
        alt: None,
        kind,
        url,
        poster: item.thumbnail_url.clone(),
        width: item.size.width,
        height: item.size.height,
        duration: item.duration_millis.map(duration_secs),
    })
}

#[cfg(test)]
mod tests;
