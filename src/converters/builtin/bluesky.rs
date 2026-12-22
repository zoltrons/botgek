//! Bluesky (AT Protocol) post data.
//!
//! Uses the public XRPC endpoints of the official AppView (`public.api.bsky.app`): the post thread
//! comes from `getPostThread`, which resolves the handle itself.

use crate::locale::Lang;
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;

use super::{Author, BuiltinPost, LinkPreview, Media, MediaKind, Stats, parse_timestamp};
use crate::converters::parser::{ParsedPost, Platform};

const API_BASE: &str = "https://public.api.bsky.app/xrpc";
const THREAD_DEPTH: u8 = 2;
const THREAD_PARENT_HEIGHT: u8 = 1;
/// How many posts of the author's thread are read downwards for the thread position (`🧵 2/4`).
const OP_THREAD_BELOW: u8 = 20;
/// Timeout of the thread position request. It runs after the card is sent; without a result the
/// card has no position.
const OP_THREAD_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(4_000);

static BSKY_URL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"bsky\.app/profile/([^/\s]+)/post/([A-Za-z0-9]+)").expect("valid bluesky regex")
});

/// Fetches post data from the Bluesky AppView.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let captures = BSKY_URL_REGEX
        .captures(&parsed.original_url)
        .ok_or_else(|| {
            format!(
                "Bluesky post address could not be resolved: {}",
                parsed.original_url
            )
        })?;
    let handle = captures
        .get(1)
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| format!("Bluesky username not found: {}", parsed.original_url))?;
    let rkey = captures
        .get(2)
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| format!("Bluesky post id not found: {}", parsed.original_url))?;

    // The AppView resolves the handle in an at-URI itself: a separate `getProfile` (handle → DID)
    // request would cost the post one round trip. The same form also works with a DID.
    let uri = format!("at://{handle}/app.bsky.feed.post/{rkey}");
    let url = format!(
        "{API_BASE}/app.bsky.feed.getPostThread?depth={THREAD_DEPTH}&parentHeight={THREAD_PARENT_HEIGHT}&uri={}",
        urlencoding::encode(&uri)
    );
    let value: serde_json::Value = super::get_json(client, &url).await?;

    let response: ThreadResponse = serde_json::from_value(value)
        .map_err(|e| format!("Bluesky response could not be parsed ({rkey}): {e}"))?;

    response
        .thread
        .post
        .as_ref()
        .ok_or_else(|| format!("Bluesky post not found ({rkey}); it may be deleted or blocked"))?;

    let mut post = thread_view_to_post(&response.thread, &handle, lang);
    // The position is resolved after the card is sent (`enrich`), so the thread request does not
    // delay it.
    post.thread_lookup = in_own_thread(&post);
    Ok(post)
}

/// Resolves the thread position after the card is sent; `None` if the post is not in a thread.
pub async fn enrich(client: &reqwest::Client, post: &BuiltinPost) -> Option<BuiltinPost> {
    if !post.thread_lookup {
        return None;
    }
    let captures = BSKY_URL_REGEX.captures(&post.url)?;
    let uri = format!("at://{}/app.bsky.feed.post/{}", &captures[1], &captures[2]);
    let mut enriched = post.clone();
    // A failed request leaves the marker on: the cached post tries again on the next share.
    if let Ok(position) = op_thread_position(client, &uri).await {
        enriched.thread_lookup = false;
        enriched.thread_position = position;
    }
    Some(enriched)
}

/// Is the post a reply to the author's own post (a continued thread)? Only then is the thread
/// position fetched; a post that is not a reply (including the first of a thread) is not edited
/// later.
fn in_own_thread(post: &BuiltinPost) -> bool {
    let author = post.author.handle.trim();
    !author.is_empty()
        && post
            .reply_to
            .as_deref()
            .is_some_and(|parent| parent.author.handle.eq_ignore_ascii_case(author))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadV2 {
    thread: Vec<ThreadV2Item>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadV2Item {
    depth: i32,
    value: ThreadV2Value,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadV2Value {
    #[serde(rename = "opThread")]
    op_thread: bool,
}

/// `getPostThreadV2` marks the posts of the author's thread with `opThread`: the ones above plus
/// the post itself give the position, all of them the total. `Err`: the request failed.
async fn op_thread_position(client: &reqwest::Client, uri: &str) -> Result<Option<(u32, u32)>, ()> {
    let url = format!(
        "{API_BASE}/app.bsky.unspecced.getPostThreadV2?below={OP_THREAD_BELOW}&branchingFactor=1&anchor={}",
        urlencoding::encode(uri)
    );
    match tokio::time::timeout(OP_THREAD_TIMEOUT, super::get_json::<ThreadV2>(client, &url)).await {
        Ok(Ok(thread)) => Ok(op_position(&thread)),
        Ok(Err(err)) => {
            tracing::debug!("Bluesky thread position could not be fetched: {err}");
            Err(())
        }
        Err(_) => {
            tracing::debug!("Bluesky thread position did not arrive in time");
            Err(())
        }
    }
}

fn op_position(thread: &ThreadV2) -> Option<(u32, u32)> {
    let op: Vec<&ThreadV2Item> = thread
        .thread
        .iter()
        .filter(|item| item.value.op_thread)
        .collect();
    if !op.iter().any(|item| item.depth == 0) || op.len() < 2 {
        return None;
    }
    let index = op.iter().filter(|item| item.depth <= 0).count();
    Some((index as u32, op.len() as u32))
}

// Conversion

fn post_view_to_post(post: &PostView, fallback_handle: &str, lang: Lang) -> BuiltinPost {
    let profile = post.author.as_ref();
    let handle = profile
        .and_then(|p| p.handle.clone())
        .unwrap_or_else(|| fallback_handle.to_string());

    let mut author = Author::new(
        profile
            .and_then(|p| p.display_name.clone())
            .unwrap_or_else(|| handle.clone()),
        handle.clone(),
    );
    author.avatar = profile.and_then(|p| p.avatar.clone());
    author.verified = profile
        .and_then(|p| p.verification.as_ref())
        .and_then(|v| v.verified_status.as_deref())
        == Some("valid");
    author.profile_url = Some(format!("https://bsky.app/profile/{handle}"));

    let mut built = BuiltinPost::new(Platform::Bluesky, web_url(post, &handle), author);

    let record = post.record.as_ref();
    let text = record.and_then(|r| r.text.clone()).unwrap_or_default();
    built.text = apply_link_facets(&text, record.and_then(|r| r.facets.as_deref()));
    built.created_at = record
        .and_then(|r| r.created_at.as_deref())
        .and_then(parse_timestamp)
        .or_else(|| post.indexed_at.as_deref().and_then(parse_timestamp));
    built.stats = Stats {
        replies: post.reply_count.unwrap_or(0),
        reposts: post.repost_count.unwrap_or(0),
        likes: post.like_count.unwrap_or(0),
        quotes: post.quote_count.unwrap_or(0),
        views: None,
    };
    built.sensitive = has_adult_label(post.labels.as_deref())
        || has_adult_label(profile.and_then(|p| p.labels.as_deref()));

    if let Some(embed) = post.embed.as_ref() {
        let parts = embed_to_parts(embed, lang);
        built.media = parts.media;

        // A link card is drawn as title + description + site name, like on X; its thumbnail goes
        // into the gallery if the post has no media of its own (`plan_media`).
        if let Some(card) = parts.external.as_ref()
            && let Some(uri) = card.uri.as_deref().filter(|uri| uri.starts_with("http"))
        {
            let clean = |value: &Option<String>| {
                value
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            };
            built.link_preview = Some(LinkPreview {
                url: uri.to_string(),
                title: clean(&card.title),
                description: clean(&card.description),
                image: clean(&card.thumb),
                site_name: url::Url::parse(uri).ok().and_then(|url| {
                    url.host_str()
                        .map(|host| host.trim_start_matches("www.").to_string())
                }),
            });
        }

        built.quote = parts.quote.map(Box::new);
    }

    built
}

/// Converts the requested post plus the single bounded parent/repost relation returned by
/// AppView. Replies are represented as a compact label because the shared model has one quote
/// slot and no thread collection.
fn thread_view_to_post(thread: &ThreadView, fallback_handle: &str, lang: Lang) -> BuiltinPost {
    let Some(post) = thread.post.as_ref() else {
        return BuiltinPost::new(
            Platform::Bluesky,
            format!("https://bsky.app/profile/{fallback_handle}"),
            Author::new(fallback_handle, fallback_handle),
        );
    };
    let mut built = post_view_to_post(post, fallback_handle, lang);

    // The replied-to post is not a quote: it goes into the separate `reply_to` field, so the post
    // keeps its own quote and the card shows the parent post as context.
    if let Some(parent) = thread
        .parent
        .as_deref()
        .and_then(|parent| parent.post.as_ref())
    {
        built.reply_to = quote_from_post_view(parent, lang).map(Box::new);
    } else if post
        .record
        .as_ref()
        .and_then(|record| record.reply.as_ref())
        .is_some()
    {
        built.extra_label = Some(lang.pick("Yanıt", "Reply").to_string());
    }

    // A thread fetched with limited depth returns only some of the replies; the real number is in
    // `replyCount`. It is shown on the metrics line, so the footer has no extra `+N replies`.
    if post.reply_count.is_none() {
        built.stats.replies = thread
            .replies
            .as_ref()
            .map_or(0, |replies| replies.len() as u64);
    }

    if let Some(reason) = thread.reason.as_ref().or(post.reason.as_ref())
        && reason
            .kind
            .as_deref()
            .is_some_and(|kind| kind.contains("reasonRepost"))
    {
        let by = reason
            .by
            .as_ref()
            .and_then(|profile| profile.handle.as_deref())
            .map_or_else(
                || lang.pick("başka kullanıcı", "another user").to_string(),
                |handle| format!("@{handle}"),
            );
        let repost_label = format!("Repost • {by}");
        built.extra_label = Some(if thread.parent.is_some() {
            match built.extra_label.take() {
                Some(label) => format!("{repost_label} • {label}"),
                None => repost_label,
            }
        } else {
            // A repost reason is authoritative when AppView does not provide a parent.
            // The record may still carry a reply reference from the original post; do not
            // present that stale relation as if the repost itself were a reply.
            repost_label
        });
    }

    built
}

/// Builds a shareable web address from an `at://…` post URI.
fn web_url(post: &PostView, handle: &str) -> String {
    let rkey = post
        .uri
        .as_deref()
        .and_then(|uri| uri.rsplit('/').next())
        .unwrap_or_default();
    if rkey.is_empty() {
        format!("https://bsky.app/profile/{handle}")
    } else {
        format!("https://bsky.app/profile/{handle}/post/{rkey}")
    }
}

/// Turns the links in the facet data into markdown links (byte ranges are processed from end to
/// start, so earlier offsets stay valid).
fn apply_link_facets(text: &str, facets: Option<&[Facet]>) -> String {
    let Some(facets) = facets else {
        return text.to_string();
    };

    let mut ranges: Vec<(usize, usize, String)> = Vec::new();
    for facet in facets {
        let Some(index) = facet.index.as_ref() else {
            continue;
        };
        let (Some(start), Some(end)) = (index.byte_start, index.byte_end) else {
            continue;
        };
        let uri = facet
            .features
            .as_deref()
            .unwrap_or_default()
            .iter()
            .find(|feature| {
                // Types other than "#link" (mention/tag) are skipped; without type information the
                // presence of the uri field decides.
                feature
                    .kind
                    .as_deref()
                    .is_none_or(|kind| kind.ends_with("#link"))
            })
            .and_then(|feature| feature.uri.clone());

        if let Some(uri) = uri
            && start < end
            && end <= text.len()
            && text.is_char_boundary(start)
            && text.is_char_boundary(end)
        {
            ranges.push((start, end, uri));
        }
    }

    ranges.sort_by_key(|range| std::cmp::Reverse((range.0, range.1)));

    // Ranges were validated against the original text, so only those that do not overlap an already
    // applied range may touch the rewritten text; duplicate or nested facets would slice multi-byte
    // text outside a character boundary.
    let mut out = text.to_string();
    let mut applied_start = usize::MAX;
    for (start, end, uri) in ranges {
        if end > applied_start {
            continue;
        }
        applied_start = start;
        let label = out[start..end].replace(']', "\\]");
        let uri = uri.replace(['<', '>'], "");
        out.replace_range(start..end, &format!("[{label}](<{uri}>)"));
    }
    out
}

/// Bluesky's adult content labels.
fn has_adult_label(labels: Option<&[Label]>) -> bool {
    labels.unwrap_or_default().iter().any(|label| {
        matches!(
            label.val.as_deref(),
            Some("porn" | "sexual" | "nudity" | "graphic-media")
        )
    })
}

/// Parsed form of the embed data.
#[derive(Debug, Default)]
struct EmbedParts {
    media: Vec<Media>,
    external: Option<EmbedExternal>,
    quote: Option<BuiltinPost>,
}

/// Splits the `post.embed` view into media / link card / quote.
fn embed_to_parts(embed: &EmbedView, lang: Lang) -> EmbedParts {
    let mut parts = EmbedParts::default();
    let kind = embed.kind.as_deref().unwrap_or_default();

    // A record (quote) embed arrives as "#record#view" / "#recordWithMedia#view"; the presence of
    // the field serves as a fallback signal.
    let record_with_media =
        kind.contains("recordWithMedia") || (embed.record.is_some() && embed.media.is_some());
    let record_only = !record_with_media && (kind.contains("record") || embed.record.is_some());

    if record_with_media {
        if let Some(media) = embed.media.as_deref() {
            let nested = embed_to_parts(media, lang);
            parts.media.extend(nested.media);
            parts.external = nested.external;
        }
        parts.quote = embed
            .record
            .as_ref()
            .and_then(|record| quote_from_embed_record(record, lang));
        return parts;
    }

    if record_only {
        parts.quote = embed
            .record
            .as_ref()
            .and_then(|record| quote_from_embed_record(record, lang));
        if parts.quote.is_none() {
            parts.external = embed
                .record
                .as_ref()
                .and_then(|record| graph_record_card(record, lang));
        }
        return parts;
    }

    if let Some(external) = embed.external.as_ref() {
        parts.external = Some(external.clone());
    }

    for images in [embed.images.as_deref(), embed.items.as_deref()]
        .into_iter()
        .flatten()
    {
        for image in images {
            if let Some(url) = image.fullsize.as_deref() {
                let (width, height) = aspect_dimensions(image.aspect_ratio.as_ref());
                parts.media.push(Media {
                    alt: image.alt.clone(),
                    kind: MediaKind::Image,
                    url: url.to_string(),
                    poster: None,
                    width,
                    height,
                    duration: None,
                });
            }
        }
    }

    let video = &embed.video;
    if let Some(url) = video.playlist.as_deref().and_then(video_blob_url) {
        let (width, height) = aspect_dimensions(video.aspect_ratio.as_ref());
        parts.media.push(Media {
            alt: video.alt.clone(),
            kind: MediaKind::Video,
            url,
            poster: video.thumbnail.clone(),
            width,
            height,
            duration: None,
        });
    }

    parts
}

/// Bluesky offers video only as HLS (`.m3u8`), which Discord cannot play. The blob address of the
/// original MP4 is built from the DID and CID in the playlist address (as FxBluesky/xsky.app do):
/// `bsky.social` redirects the request to the user's PDS, which returns `video/mp4`.
fn video_blob_url(playlist: &str) -> Option<String> {
    let path = playlist.split("/watch/").nth(1)?;
    let mut parts = path.split('/');
    let did = urlencoding::decode(parts.next()?).ok()?;
    let cid = parts.next()?;
    let valid = |value: &str| {
        !value.is_empty()
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'_' | b'-')
            })
    };
    (did.starts_with("did:") && valid(&did) && valid(cid))
        .then(|| format!("https://bsky.social/xrpc/com.atproto.sync.getBlob?did={did}&cid={cid}"))
}

fn aspect_dimensions(ratio: Option<&AspectRatio>) -> (Option<u32>, Option<u32>) {
    match ratio {
        Some(ratio) => (ratio.width, ratio.height),
        None => (None, None),
    }
}

/// Turns the embed's `record` field into a quote.
///
/// In `record#view` this field is the `viewRecord` itself; in `recordWithMedia#view` it is a
/// `record#view` wrapper of the form `{ "record": viewRecord }`.
fn quote_from_embed_record(value: &serde_json::Value, lang: Lang) -> Option<BuiltinPost> {
    let view_record = value
        .get("record")
        .filter(|inner| inner.is_object())
        .unwrap_or(value);
    let view = PostView::deserialize(view_record).ok()?;
    quote_from_post_view(&view, lang)
}

/// An embedded record that is not a post (starter pack, feed, list) is shown as a link card.
fn graph_record_card(value: &serde_json::Value, lang: Lang) -> Option<EmbedExternal> {
    let text = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let uri = value.get("uri")?.as_str()?;
    let mut segments = uri.strip_prefix("at://")?.split('/');
    let (owner, collection, rkey) = (segments.next()?, segments.next()?, segments.next()?);
    let creator = text(value.pointer("/creator/handle")).unwrap_or_else(|| owner.to_string());
    let (path, label, name, description) = match collection {
        "app.bsky.graph.starterpack" => (
            format!("starter-pack/{creator}/{rkey}"),
            lang.pick("Başlangıç paketi", "Starter pack"),
            text(value.pointer("/record/name")),
            text(value.pointer("/record/description")),
        ),
        "app.bsky.feed.generator" => (
            format!("profile/{creator}/feed/{rkey}"),
            lang.pick("Akış", "Feed"),
            text(value.get("displayName")),
            text(value.get("description")),
        ),
        "app.bsky.graph.list" => (
            format!("profile/{creator}/lists/{rkey}"),
            lang.pick("Liste", "List"),
            text(value.get("name")),
            text(value.get("description")),
        ),
        _ => return None,
    };
    let safe = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':')
            })
    };
    if !safe(&creator) || !safe(rkey) {
        return None;
    }
    Some(EmbedExternal {
        uri: Some(format!("https://bsky.app/{path}")),
        title: Some(match name {
            Some(name) => format!("{label}: {name}"),
            None => label.to_string(),
        }),
        description,
        thumb: text(value.get("avatar")),
    })
}

/// Turns a quoted post (embed record) into the post model.
fn quote_from_post_view(view: &PostView, lang: Lang) -> Option<BuiltinPost> {
    let record = view.record.as_ref().or(view.value.as_ref())?;
    let text = record.text.clone().unwrap_or_default();

    // `viewRecord` has its media in the `embeds` array, `postView` in the single `embed` field.
    let media: Vec<Media> = view
        .embed
        .iter()
        .chain(view.embeds.iter().flatten())
        .flat_map(|embed| embed_to_parts(embed, lang).media)
        .collect();
    if text.trim().is_empty() && media.is_empty() {
        return None;
    }

    let handle = view
        .author
        .as_ref()
        .and_then(|author| author.handle.clone())
        .unwrap_or_default();

    let mut author = Author::new(
        view.author
            .as_ref()
            .and_then(|author| author.display_name.clone())
            .unwrap_or_else(|| handle.clone()),
        handle.clone(),
    );
    author.avatar = view
        .author
        .as_ref()
        .and_then(|author| author.avatar.clone());
    author.verified = view
        .author
        .as_ref()
        .and_then(|author| author.verification.as_ref())
        .and_then(|verification| verification.verified_status.as_deref())
        == Some("valid");

    author.profile_url = (!handle.is_empty()).then(|| format!("https://bsky.app/profile/{handle}"));
    let mut quote = BuiltinPost::new(Platform::Bluesky, web_url(view, &handle), author);
    quote.text = apply_link_facets(&text, record.facets.as_deref());
    quote.media = media;
    quote.sensitive = has_adult_label(view.labels.as_deref())
        || has_adult_label(
            view.author
                .as_ref()
                .and_then(|author| author.labels.as_deref()),
        );

    Some(quote)
}

// JSON model

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadResponse {
    thread: ThreadView,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ThreadView {
    #[serde(rename = "type", alias = "$type")]
    kind: Option<String>,
    post: Option<PostView>,
    parent: Option<Box<ThreadView>>,
    replies: Option<Vec<ThreadView>>,
    reason: Option<RepostReason>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PostView {
    uri: Option<String>,
    author: Option<ProfileView>,
    record: Option<PostRecord>,
    /// In quote embeds the content is in the `value` field (raw record).
    value: Option<PostRecord>,
    embed: Option<EmbedView>,
    /// In quote records (`viewRecord`) embedded content arrives as an array.
    embeds: Option<Vec<EmbedView>>,
    labels: Option<Vec<Label>>,
    #[serde(rename = "replyCount")]
    reply_count: Option<u64>,
    #[serde(rename = "repostCount")]
    repost_count: Option<u64>,
    #[serde(rename = "likeCount")]
    like_count: Option<u64>,
    #[serde(rename = "quoteCount")]
    quote_count: Option<u64>,
    #[serde(rename = "indexedAt")]
    indexed_at: Option<String>,
    reason: Option<RepostReason>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ProfileView {
    handle: Option<String>,
    #[serde(rename = "displayName")]
    display_name: Option<String>,
    avatar: Option<String>,
    verification: Option<Verification>,
    labels: Option<Vec<Label>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Verification {
    #[serde(rename = "verifiedStatus")]
    verified_status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Label {
    val: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PostRecord {
    text: Option<String>,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    facets: Option<Vec<Facet>>,
    reply: Option<ReplyRef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ReplyRef {
    root: Option<ReplyTarget>,
    parent: Option<ReplyTarget>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ReplyTarget {
    uri: Option<String>,
    cid: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RepostReason {
    #[serde(rename = "$type", alias = "type")]
    kind: Option<String>,
    by: Option<ProfileView>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Facet {
    index: Option<FacetIndex>,
    features: Option<Vec<FacetFeature>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FacetIndex {
    #[serde(rename = "byteStart")]
    byte_start: Option<usize>,
    #[serde(rename = "byteEnd")]
    byte_end: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct FacetFeature {
    #[serde(rename = "type", alias = "$type")]
    kind: Option<String>,
    uri: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct EmbedView {
    #[serde(rename = "type", alias = "$type")]
    kind: Option<String>,
    images: Option<Vec<EmbedImage>>,
    /// `gallery#view` images (same form as `images`).
    items: Option<Vec<EmbedImage>>,
    /// The `video#view` fields are on the embed itself (no nested `video` object).
    #[serde(flatten)]
    video: EmbedVideo,
    external: Option<EmbedExternal>,
    /// Kept raw because it is a `viewRecord` or a `record#view` wrapper depending on the embed
    /// type.
    record: Option<serde_json::Value>,
    media: Option<Box<EmbedView>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct EmbedImage {
    fullsize: Option<String>,
    alt: Option<String>,
    #[serde(rename = "aspectRatio")]
    aspect_ratio: Option<AspectRatio>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct EmbedVideo {
    playlist: Option<String>,
    alt: Option<String>,
    thumbnail: Option<String>,
    #[serde(rename = "aspectRatio")]
    aspect_ratio: Option<AspectRatio>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
struct EmbedExternal {
    uri: Option<String>,
    title: Option<String>,
    description: Option<String>,
    thumb: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct AspectRatio {
    width: Option<u32>,
    height: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread_from(json: &str) -> PostView {
        let response: ThreadResponse =
            serde_json::from_str(json).expect("the sample JSON must be valid");
        response.thread.post.expect("the post must be found")
    }

    #[test]
    fn basic_post_with_facets_is_converted() {
        let json = r#"{
            "thread": {
                "type": "app.bsky.feed.defs#threadViewPost",
                "post": {
                    "uri": "at://did:plc:z72i7hdynmk6r22z27h6tvur/app.bsky.feed.post/3mw2cdr44fc2a",
                    "author": {
                        "handle": "bsky.app",
                        "displayName": "Bluesky",
                        "avatar": "https://cdn.bsky.app/img/avatar/x.jpg",
                        "verification": { "verifiedStatus": "valid" }
                    },
                    "record": {
                        "text": "Please vote now: https://example.com/vt 🌟",
                        "createdAt": "2026-09-21T18:04:06.128Z",
                        "facets": [{
                            "index": { "byteStart": 17, "byteEnd": 39 },
                            "features": [{ "$type": "app.bsky.richtext.facet#link", "uri": "https://example.com/vt" }]
                        }]
                    },
                    "replyCount": 87,
                    "repostCount": 84,
                    "likeCount": 712,
                    "quoteCount": 45,
                    "indexedAt": "2026-09-21T18:04:06.866Z"
                }
            }
        }"#;

        let post = post_view_to_post(&thread_from(json), "bsky.app", Lang::Tr);

        assert_eq!(post.platform, Platform::Bluesky);
        assert_eq!(
            post.url,
            "https://bsky.app/profile/bsky.app/post/3mw2cdr44fc2a"
        );
        assert_eq!(post.author.label(), "Bluesky (@bsky.app)");
        assert!(post.author.verified);
        assert!(
            post.text
                .contains("[https://example.com/vt](<https://example.com/vt>)")
        );
        assert_eq!(post.stats.likes, 712);
        assert_eq!(post.stats.reposts, 84);
        assert_eq!(post.stats.replies, 87);
        assert_eq!(post.stats.quotes, 45);
        assert_eq!(post.created_at, Some(1790013846));
        assert!(!post.sensitive);
        assert!(post.media.is_empty());
    }

    #[test]
    fn adult_label_of_a_quoted_post_is_kept() {
        let quote = |post_label: &str, author_label: &str| {
            let record = serde_json::json!({
                "uri": "at://did:plc:a/app.bsky.feed.post/1",
                "author": {"handle": "a.example", "labels": [{"val": author_label}]},
                "value": {"text": "quote"},
                "labels": [{"val": post_label}],
            });
            quote_from_embed_record(&record, Lang::Tr)
                .expect("the quote must be read")
                .sensitive
        };
        assert!(quote("porn", "x"));
        assert!(quote("x", "sexual"));
        assert!(!quote("x", "x"));
    }

    #[test]
    fn images_and_labels_are_extracted() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/rkey1",
                "author": { "handle": "photo.bsky.social", "displayName": "Foto" },
                "record": { "text": "Manzaralar", "createdAt": "2024-05-06T12:34:56Z" },
                "labels": [{ "val": "graphic-media" }],
                "embed": {
                    "type": "app.bsky.embed.images#view",
                    "images": [
                        { "fullsize": "https://cdn.bsky.app/img/1.jpg", "aspectRatio": { "width": 1200, "height": 800 } },
                        { "fullsize": "https://cdn.bsky.app/img/2.jpg" }
                    ]
                }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "photo.bsky.social", Lang::Tr);
        assert!(post.sensitive, "an adult label must make it a spoiler");
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.media[0].url, "https://cdn.bsky.app/img/1.jpg");
        assert_eq!(post.media[0].width, Some(1200));
        assert_eq!(post.media[1].width, None);
    }

    #[test]
    fn external_card_becomes_a_link_preview() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/rkey2",
                "author": { "handle": "news.bsky.social" },
                "record": { "text": "", "createdAt": "2024-05-06T12:34:56Z" },
                "embed": { "type": "app.bsky.embed.external#view", "external": {
                    "uri": "https://example.com/news",
                    "title": "Important news",
                    "description": "News summary",
                    "thumb": "https://cdn.bsky.app/thumb.jpg"
                } }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "news.bsky.social", Lang::Tr);
        let preview = post
            .link_preview
            .expect("the link card must become a preview");
        assert_eq!(preview.url, "https://example.com/news");
        assert_eq!(preview.title.as_deref(), Some("Important news"));
        assert_eq!(preview.description.as_deref(), Some("News summary"));
        assert_eq!(
            preview.image.as_deref(),
            Some("https://cdn.bsky.app/thumb.jpg")
        );
        assert_eq!(preview.site_name.as_deref(), Some("example.com"));
        // The description is not copied into the body and the thumbnail is not media: both appear
        // once, in the preview.
        assert!(post.text.is_empty());
        assert!(post.media.is_empty());
    }

    #[test]
    fn quoted_post_is_added_as_quote() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/main",
                "author": { "handle": "main.bsky.social", "displayName": "Main" },
                "record": { "text": "Look at this", "createdAt": "2024-05-06T12:34:56Z" },
                "embed": { "type": "app.bsky.embed.record#view", "record": {
                    "uri": "at://did:plc:def/app.bsky.feed.post/quote",
                    "author": { "handle": "quoted.bsky.social", "displayName": "Quoted" },
                    "value": { "text": "quoted text", "createdAt": "2024-05-05T10:00:00Z" }
                } }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "ana.bsky.social", Lang::Tr);
        let quote = post.quote.expect("the quote must be added");
        assert_eq!(quote.text, "quoted text");
        assert_eq!(quote.author.label(), "Quoted (@quoted.bsky.social)");
        assert_eq!(
            quote.url,
            "https://bsky.app/profile/quoted.bsky.social/post/quote"
        );
    }

    #[test]
    fn video_plays_as_mp4_blob_with_poster() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/vid",
                "author": { "handle": "video.bsky.social" },
                "record": { "text": "video", "createdAt": "2024-05-06T12:34:56Z" },
                "embed": {
                    "$type": "app.bsky.embed.video#view",
                    "cid": "bafkreivid",
                    "playlist": "https://video.bsky.app/watch/did%3Aplc%3Aabc/bafkreivid/playlist.m3u8",
                    "thumbnail": "https://video.bsky.app/watch/did%3Aplc%3Aabc/bafkreivid/thumbnail.jpg",
                    "aspectRatio": { "width": 720, "height": 1280 }
                }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "video.bsky.social", Lang::Tr);
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].kind, MediaKind::Video);
        assert_eq!(
            post.media[0].url,
            "https://bsky.social/xrpc/com.atproto.sync.getBlob?did=did:plc:abc&cid=bafkreivid"
        );
        assert_eq!(
            post.media[0].poster.as_deref(),
            Some("https://video.bsky.app/watch/did%3Aplc%3Aabc/bafkreivid/thumbnail.jpg")
        );
        assert_eq!(post.media[0].height, Some(1280));
    }

    #[test]
    fn gallery_items_become_images_with_alt_text() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/gal",
                "author": { "handle": "gallery.bsky.social" },
                "record": { "text": "gallery" },
                "embed": { "$type": "app.bsky.embed.gallery#view", "items": [
                    { "fullsize": "https://cdn.bsky.app/img/1.jpg", "alt": "one" },
                    { "fullsize": "https://cdn.bsky.app/img/2.jpg", "alt": "" }
                ] }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "gallery.bsky.social", Lang::Tr);
        assert_eq!(post.media.len(), 2);
        assert_eq!(post.media[0].url, "https://cdn.bsky.app/img/1.jpg");
        assert_eq!(post.media[0].alt.as_deref(), Some("one"));
    }

    #[test]
    fn reply_that_quotes_keeps_both_parent_and_quote() {
        let json = r#"{
            "thread": {
                "parent": { "post": {
                    "uri": "at://did:plc:p/app.bsky.feed.post/p1",
                    "author": { "handle": "parent.bsky.social" },
                    "record": { "text": "parent" }
                }},
                "post": {
                    "uri": "at://did:plc:m/app.bsky.feed.post/m1",
                    "author": { "handle": "main.bsky.social" },
                    "record": { "text": "reply and quote", "reply": { "parent": { "uri": "at://did:plc:p/app.bsky.feed.post/p1" } } },
                    "embed": { "$type": "app.bsky.embed.record#view", "record": {
                        "uri": "at://did:plc:q/app.bsky.feed.post/q1",
                        "author": { "handle": "quote.bsky.social" },
                        "value": { "text": "quote" }
                    } }
                }
            }
        }"#;
        let response: ThreadResponse = serde_json::from_str(json).expect("valid");
        let post = thread_view_to_post(&response.thread, "ana.bsky.social", Lang::Tr);
        assert_eq!(post.reply_to.expect("parent post").text, "parent");
        assert_eq!(post.quote.expect("quote").text, "quote");
    }

    #[test]
    fn only_a_reply_to_the_authors_own_post_looks_up_the_thread() {
        let post = |author: &str, parent: Option<&str>| {
            let mut post = BuiltinPost::new(
                Platform::Bluesky,
                "https://bsky.app/profile/a/post/1",
                Author::new(author, author),
            );
            post.reply_to = parent.map(|handle| {
                Box::new(BuiltinPost::new(
                    Platform::Bluesky,
                    "https://bsky.app/profile/b/post/0",
                    Author::new(handle, handle),
                ))
            });
            post
        };
        assert!(in_own_thread(&post(
            "author.bsky.social",
            Some("AUTHOR.bsky.social")
        )));
        assert!(!in_own_thread(&post(
            "author.bsky.social",
            Some("baska.bsky.social")
        )));
        // A post that is not a reply (including the first of a thread) is not edited later.
        assert!(!in_own_thread(&post("author.bsky.social", None)));
        assert!(!in_own_thread(&post("", Some(""))));
    }

    #[test]
    fn op_thread_position_counts_the_authors_chain() {
        let thread: ThreadV2 = serde_json::from_str(
            r#"{ "thread": [
                { "depth": -2, "value": { "opThread": true } },
                { "depth": -1, "value": { "opThread": true } },
                { "depth": 0, "value": { "opThread": true } },
                { "depth": 1, "value": { "opThread": true } },
                { "depth": 1, "value": { "opThread": false } },
                { "depth": 2, "value": { "opThread": false } }
            ] }"#,
        )
        .unwrap();
        assert_eq!(op_position(&thread), Some((3, 4)));

        // A reply to someone else (post not in the author's thread) and a one-post thread yield no
        // position.
        let other: ThreadV2 = serde_json::from_str(
            r#"{ "thread": [
                { "depth": -1, "value": { "opThread": true } },
                { "depth": 0, "value": { "opThread": false } }
            ] }"#,
        )
        .unwrap();
        assert_eq!(op_position(&other), None);
        let single: ThreadV2 = serde_json::from_str(
            r#"{ "thread": [ { "depth": 0, "value": { "opThread": true } } ] }"#,
        )
        .unwrap();
        assert_eq!(op_position(&single), None);
    }

    #[test]
    fn starter_pack_embed_becomes_a_link_card() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/sp",
                "author": { "handle": "bsky.app" },
                "record": { "text": "pack" },
                "embed": { "$type": "app.bsky.embed.record#view", "record": {
                    "uri": "at://did:plc:abc/app.bsky.graph.starterpack/3mzd",
                    "creator": { "handle": "bsky.app" },
                    "record": { "$type": "app.bsky.graph.starterpack", "name": "Election", "description": "Reporters" }
                } }
            }}}
        "#;
        let post = post_view_to_post(&thread_from(json), "bsky.app", Lang::Tr);
        assert!(post.quote.is_none());
        let preview = post.link_preview.expect("link card");
        assert_eq!(preview.url, "https://bsky.app/starter-pack/bsky.app/3mzd");
        assert_eq!(preview.title.as_deref(), Some("Başlangıç paketi: Election"));
        let english = post_view_to_post(&thread_from(json), "bsky.app", Lang::En);
        assert_eq!(
            english.link_preview.unwrap().title.as_deref(),
            Some("Starter pack: Election")
        );
        assert_eq!(preview.description.as_deref(), Some("Reporters"));
    }

    #[test]
    fn video_blob_url_rejects_unexpected_paths() {
        assert_eq!(video_blob_url("https://video.bsky.app/other/x"), None);
        assert_eq!(
            video_blob_url("https://video.bsky.app/watch/did%3Aplc%3Aa/b&c=1/playlist.m3u8"),
            None
        );
    }

    #[test]
    fn at_uri_query_component_is_encoded() {
        assert_eq!(
            urlencoding::encode("at://did:plc:abc/app.bsky.feed.post/1"),
            "at%3A%2F%2Fdid%3Aplc%3Aabc%2Fapp.bsky.feed.post%2F1"
        );
    }

    #[test]
    fn bounded_thread_fixture_preserves_parent_and_repost_relation() {
        let json = r#"{
            "thread": {
                "type": "app.bsky.feed.defs#threadViewPost",
                "reason": { "$type": "app.bsky.feed.defs#reasonRepost", "by": { "handle": "resharer.bsky.social" } },
                "parent": { "post": {
                    "uri": "at://did:plc:parent/app.bsky.feed.post/parent1",
                    "author": { "handle": "parent.bsky.social", "displayName": "Parent" },
                    "record": { "text": "Parent post", "createdAt": "2024-05-06T12:34:56Z" }
                }},
                "replies": [
                    { "post": { "uri": "at://did:plc:reply/app.bsky.feed.post/reply1", "author": { "handle": "reply.bsky.social" }, "record": { "text": "reply" } } },
                    { "post": { "uri": "at://did:plc:reply/app.bsky.feed.post/reply2", "author": { "handle": "reply2.bsky.social" }, "record": { "text": "reply 2" } } }
                ],
                "post": {
                    "uri": "at://did:plc:main/app.bsky.feed.post/main1",
                    "author": { "handle": "main.bsky.social" },
                    "record": { "text": "Main post", "reply": { "parent": { "uri": "at://did:plc:parent/app.bsky.feed.post/parent1" } } }
                }
            }
        }"#;
        let response: ThreadResponse =
            serde_json::from_str(json).expect("the thread fixture must be valid");
        let post = thread_view_to_post(&response.thread, "main.bsky.social", Lang::Tr);
        let parent = post
            .reply_to
            .expect("the parent post must be kept as reply context");
        assert_eq!(parent.text, "Parent post");
        assert_eq!(
            parent.author.profile_url.as_deref(),
            Some("https://bsky.app/profile/parent.bsky.social")
        );
        assert!(
            post.quote.is_none(),
            "the parent post must not occupy the quote slot"
        );
        // The reply relation is drawn as context on the card; only the repost stays in the footer.
        assert_eq!(
            post.extra_label.as_deref(),
            Some("Repost • @resharer.bsky.social")
        );
        assert_eq!(post.stats.replies, 2);

        let repost = RepostReason {
            kind: Some("app.bsky.feed.defs#reasonRepost".to_string()),
            by: Some(ProfileView {
                handle: Some("resharer.bsky.social".to_string()),
                ..Default::default()
            }),
        };
        let mut repost_thread = response.thread;
        repost_thread.parent = None;
        repost_thread.replies = None;
        repost_thread.reason = Some(repost);
        let repost_post = thread_view_to_post(&repost_thread, "main.bsky.social", Lang::Tr);
        assert_eq!(
            repost_post.extra_label.as_deref(),
            Some("Repost • @resharer.bsky.social")
        );
    }

    fn link_facet(start: usize, end: usize, uri: &str) -> Facet {
        Facet {
            index: Some(FacetIndex {
                byte_start: Some(start),
                byte_end: Some(end),
            }),
            features: Some(vec![FacetFeature {
                kind: Some("app.bsky.richtext.facet#link".to_string()),
                uri: Some(uri.to_string()),
            }]),
        }
    }

    #[test]
    fn duplicate_and_overlapping_facets_do_not_panic_on_multibyte_text() {
        let text = "abcde日日日";
        let duplicate = [
            link_facet(5, 14, "https://a.example"),
            link_facet(5, 14, "https://a.example"),
        ];
        assert_eq!(
            apply_link_facets(text, Some(&duplicate)),
            "abcde[日日日](<https://a.example>)"
        );

        let overlapping = [
            link_facet(5, 14, "https://a.example"),
            link_facet(0, 8, "https://b.example"),
        ];
        assert_eq!(
            apply_link_facets(text, Some(&overlapping)),
            "abcde[日日日](<https://a.example>)"
        );

        let disjoint = [
            link_facet(0, 2, "https://b.example"),
            link_facet(5, 14, "https://a.example"),
        ];
        assert_eq!(
            apply_link_facets(text, Some(&disjoint)),
            "[ab](<https://b.example>)cde[日日日](<https://a.example>)"
        );
    }

    #[test]
    fn record_with_media_keeps_quote_and_quoted_images() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/main",
                "author": { "handle": "main.bsky.social" },
                "record": { "text": "Quote with photo", "createdAt": "2024-05-06T12:34:56Z" },
                "embed": {
                    "$type": "app.bsky.embed.recordWithMedia#view",
                    "media": {
                        "$type": "app.bsky.embed.images#view",
                        "images": [{ "thumb": "https://cdn.bsky.app/t/1.jpg", "fullsize": "https://cdn.bsky.app/img/1.jpg", "alt": "" }]
                    },
                    "record": {
                        "$type": "app.bsky.embed.record#view",
                        "record": {
                            "$type": "app.bsky.embed.record#viewRecord",
                            "uri": "at://did:plc:def/app.bsky.feed.post/quote",
                            "cid": "bafyreia",
                            "author": { "did": "did:plc:def", "handle": "quoted.bsky.social", "displayName": "Quoted" },
                            "value": { "$type": "app.bsky.feed.post", "text": "quoted text", "createdAt": "2024-05-05T10:00:00Z" },
                            "labels": [],
                            "indexedAt": "2024-05-05T10:00:01Z",
                            "embeds": [{
                                "$type": "app.bsky.embed.images#view",
                                "images": [{ "thumb": "https://cdn.bsky.app/t/q.jpg", "fullsize": "https://cdn.bsky.app/img/q.jpg", "alt": "" }]
                            }]
                        }
                    }
                }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "ana.bsky.social", Lang::Tr);
        assert_eq!(post.media.len(), 1);
        assert_eq!(post.media[0].url, "https://cdn.bsky.app/img/1.jpg");
        let quote = post.quote.expect("the recordWithMedia quote must be kept");
        assert_eq!(quote.text, "quoted text");
        assert_eq!(quote.author.label(), "Quoted (@quoted.bsky.social)");
        assert_eq!(quote.media.len(), 1);
        assert_eq!(quote.media[0].url, "https://cdn.bsky.app/img/q.jpg");
    }

    #[test]
    fn quote_with_only_images_is_kept() {
        let json = r#"{
            "thread": { "post": {
                "uri": "at://did:plc:abc/app.bsky.feed.post/main",
                "author": { "handle": "main.bsky.social" },
                "record": { "text": "Look", "createdAt": "2024-05-06T12:34:56Z" },
                "embed": {
                    "$type": "app.bsky.embed.record#view",
                    "record": {
                        "$type": "app.bsky.embed.record#viewRecord",
                        "uri": "at://did:plc:def/app.bsky.feed.post/photo",
                        "author": { "handle": "photo.bsky.social" },
                        "value": { "$type": "app.bsky.feed.post", "text": "", "createdAt": "2024-05-05T10:00:00Z" },
                        "embeds": [{
                            "$type": "app.bsky.embed.images#view",
                            "images": [
                                { "fullsize": "https://cdn.bsky.app/img/a.jpg" },
                                { "fullsize": "https://cdn.bsky.app/img/b.jpg" }
                            ]
                        }]
                    }
                }
            }}}
        "#;

        let post = post_view_to_post(&thread_from(json), "ana.bsky.social", Lang::Tr);
        let quote = post.quote.expect("an image-only quote must be kept");
        assert!(quote.text.is_empty());
        assert_eq!(quote.media.len(), 2);
        assert_eq!(quote.media[1].url, "https://cdn.bsky.app/img/b.jpg");
    }

    #[test]
    fn reply_count_is_a_metric_not_a_footer_label() {
        let json = r#"{
            "thread": {
                "post": {
                    "uri": "at://did:plc:main/app.bsky.feed.post/main1",
                    "author": { "handle": "main.bsky.social" },
                    "record": { "text": "Main post" },
                    "replyCount": 87
                },
                "replies": [
                    { "post": { "uri": "at://did:plc:reply/app.bsky.feed.post/reply1", "record": { "text": "reply" } } }
                ]
            }
        }"#;
        let response: ThreadResponse =
            serde_json::from_str(json).expect("the thread fixture must be valid");
        let post = thread_view_to_post(&response.thread, "main.bsky.social", Lang::Tr);
        assert_eq!(post.stats.replies, 87);
        assert_eq!(post.extra_label, None);
    }
}
