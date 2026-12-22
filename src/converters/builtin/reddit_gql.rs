//! Comment context from Reddit's Android GraphQL operation `PostComments`.
//!
//! Reddit answers anonymous clients on the `/comments/` JSON path with `403` (HTML), with an
//! encoded separator (`/comments%2F...`) too. Post data comes from
//! `oauth.reddit.com/by_id/t3_{id}.json` (see [`super::reddit`]); the text of a single comment
//! comes from the Android app's persisted `PostComments` operation on `gql-fed.reddit.com`. The
//! approach was verified in redlib PR #603; this client reads only the comments botgek needs (no
//! post conversion, no RTJSON/HTML).

use tracing::debug;

use super::{Media, MediaKind, REQUEST_TIMEOUT, parse_timestamp, read_limited_text};

/// GraphQL endpoint of the Reddit Android app.
const GQL_URL: &str = "https://gql-fed.reddit.com/";
/// Hash of the persisted Android operation `PostComments`. Raw GraphQL queries are rejected; if
/// Reddit rotates the operation the request fails and the comment context is skipped (the card is
/// still made).
const POST_COMMENTS_HASH: &str = "314f29c2494fd78c7844ef2c6b09acb4bef5b37ab50b4ddc01691d6d5c8433f8";
/// Comments per request and tree depth (Reddit's maximums).
const COMMENT_COUNT: u32 = 200;
const MAX_DEPTH: u32 = 10;

/// A single comment from the GraphQL response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Comment {
    /// Comment id (without the `t1_` prefix).
    pub id: String,
    pub author: String,
    pub body: String,
    /// Id of the replied-to comment (without the `t1_` prefix); `None` for a top-level comment.
    pub parent_id: Option<String>,
    pub score: Option<i64>,
    pub permalink: Option<String>,
    /// Unix time (`createdAt`).
    pub created_at: Option<i64>,
    /// Media embedded in the text (`content.richtextMedia`): videos and images/GIFs.
    pub media: Vec<Media>,
}

/// Fetches the comments of a post; with `focused`, the branch of that comment (including its
/// ancestors from the root).
///
/// Any error returns an empty list: the comment context is not a mandatory part of the card.
pub(super) async fn comments(
    client: &reqwest::Client,
    token: &str,
    user_agent: &str,
    post_id: &str,
    focused: Option<&str>,
) -> Vec<Comment> {
    let response = client
        .post(GQL_URL)
        .header("authorization", format!("bearer {token}"))
        .header("user-agent", user_agent)
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .timeout(REQUEST_TIMEOUT)
        .json(&query_body(post_id, focused))
        .send()
        .await;

    let response = match response {
        Ok(response) if response.status().is_success() => response,
        Ok(response) => {
            debug!(
                "Reddit GraphQL comment request rejected: {}",
                response.status()
            );
            return Vec::new();
        }
        Err(err) => {
            debug!("Reddit GraphQL comment request failed: {err}");
            return Vec::new();
        }
    };

    let text = match read_limited_text(response, GQL_URL).await {
        Ok(text) => text,
        Err(err) => {
            debug!("Reddit GraphQL response unreadable: {err}");
            return Vec::new();
        }
    };
    let json: serde_json::Value = match serde_json::from_str(&text) {
        Ok(json) => json,
        Err(err) => {
            debug!("Reddit GraphQL response is not JSON: {err}");
            return Vec::new();
        }
    };

    parse_comments(&json)
}

/// Body of the persisted `PostComments` request.
///
/// With `focused` Reddit returns only that comment's branch. `isFocusedThreadOnly` is off: when on,
/// the branch starts at the focused comment and the replied-to parent is missing.
fn query_body(post_id: &str, focused: Option<&str>) -> serde_json::Value {
    let mut variables = serde_json::json!({
        "id": format!("t3_{post_id}"),
        "sortType": "CONFIDENCE",
        "count": COMMENT_COUNT,
        "maxDepth": MAX_DEPTH,
        "includeConsistencyToken": false,
        "includePremiumAvatarTreatment": false,
    });
    if let Some(comment_id) = focused {
        variables["focusedCommentContext"] = serde_json::json!({
            "commentId": format!("t1_{comment_id}"),
            "isFocusedThreadOnly": false,
        });
    }
    serde_json::json!({
        "operationName": "PostComments",
        "variables": variables,
        "extensions": {
            "persistedQuery": { "version": 1, "sha256Hash": POST_COMMENTS_HASH }
        }
    })
}

/// Extracts the comments from the `commentForest.trees` nodes.
///
/// The tree is a flat list (with `depth`/`parentId`); only text and author are used, so no nesting
/// is built. Deleted/removed nodes and nodes without text are skipped.
fn parse_comments(json: &serde_json::Value) -> Vec<Comment> {
    let Some(trees) = json
        .pointer("/data/postInfoById/commentForest/trees")
        .and_then(serde_json::Value::as_array)
    else {
        return Vec::new();
    };

    trees
        .iter()
        .filter_map(|tree| {
            let node = tree.get("node")?;
            // `more` nodes have no `node` field; deleted comments have another type.
            if node.get("__typename").and_then(serde_json::Value::as_str) != Some("Comment") {
                return None;
            }
            let id = node.get("id")?.as_str()?.strip_prefix("t1_")?.to_string();
            let author = node.pointer("/authorInfo/name")?.as_str()?.trim();
            let body = node.pointer("/content/markdown")?.as_str()?.trim();
            if body.is_empty() || body == "[removed]" || body == "[deleted]" {
                return None;
            }
            Some(Comment {
                id,
                author: author.to_string(),
                body: body.to_string(),
                parent_id: tree
                    .get("parentId")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| id.strip_prefix("t1_"))
                    .map(str::to_string),
                score: node.get("score").and_then(serde_json::Value::as_i64),
                permalink: node
                    .get("permalink")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                created_at: node
                    .get("createdAt")
                    .and_then(serde_json::Value::as_str)
                    .and_then(parse_timestamp),
                media: node
                    .pointer("/content/richtextMedia")
                    .and_then(serde_json::Value::as_array)
                    .map(|assets| assets.iter().filter_map(rich_media).collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// Turns a `richtextMedia` item into media for the card; unknown types are skipped.
///
/// A video (`VideoAsset`) has only an HLS list: that is its address until [`playable`] turns it
/// into the silent MP4 in the same folder before the card uses it. When sending,
/// [`super::reddit_video`] makes an MP4 with sound from the list in that folder.
fn rich_media(asset: &serde_json::Value) -> Option<Media> {
    let text = |key: &str| asset.get(key).and_then(serde_json::Value::as_str);
    let size = |key: &str| {
        asset
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    };
    let (width, height) = (size("width"), size("height"));
    let (kind, url) = match text("__typename")? {
        "VideoAsset" => {
            let playlist = text("hlsUrl")?;
            (playlist.starts_with("https://v.redd.it/") && playlist.contains("/HLSPlaylist"))
                .then_some(())?;
            (MediaKind::Video, playlist.to_string())
        }
        "ImageAsset" => (MediaKind::Image, text("url")?.to_string()),
        _ => return None,
    };
    url.starts_with("https://").then_some(Media {
        alt: None,
        kind,
        url,
        poster: None,
        width,
        height,
        duration: None,
    })
}

/// MP4 address in the list's folder: `…/v1/HLSPlaylist.m3u8?signature` + `CMAF_720.mp4` →
/// `…/v1/CMAF_720.mp4`.
fn mp4_url(playlist: &str, master: &str) -> Option<String> {
    let folder = &playlist[..=playlist.find("/HLSPlaylist")?];
    Some(format!(
        "{folder}{}",
        super::reddit_video::top_video_mp4(master)?
    ))
}

/// Reads the HLS list of video items and turns it into the silent MP4 address of the highest
/// quality. A video with an unreadable list is dropped: a guessed name could leave a broken player
/// in Discord.
pub(super) async fn playable(client: &reqwest::Client, media: &[Media]) -> Vec<Media> {
    let mut out = Vec::with_capacity(media.len());
    for item in media {
        if item.kind != MediaKind::Video {
            out.push(item.clone());
            continue;
        }
        let master = super::get_text(client, &item.url).await;
        if let Some(url) = master.ok().and_then(|master| mp4_url(&item.url, &master)) {
            out.push(Media {
                url,
                ..item.clone()
            });
        } else {
            debug!("List of the Reddit comment video unreadable: {}", item.url);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_body_asks_for_the_focused_comment_branch() {
        let body = query_body("1xfsgvu", Some("abc123"));
        assert_eq!(body["operationName"], "PostComments");
        assert_eq!(body["variables"]["id"], "t3_1xfsgvu");
        assert_eq!(
            body["variables"]["focusedCommentContext"]["commentId"],
            "t1_abc123"
        );
        assert_eq!(
            body["variables"]["focusedCommentContext"]["isFocusedThreadOnly"],
            false
        );
        assert_eq!(
            body["extensions"]["persistedQuery"]["sha256Hash"],
            POST_COMMENTS_HASH
        );

        // Without a focus the context variable is not sent at all (the whole tree is requested).
        let plain = query_body("1xfsgvu", None);
        assert!(plain["variables"].get("focusedCommentContext").is_none());
        assert_eq!(plain["variables"]["count"], COMMENT_COUNT);
        assert_eq!(plain["variables"]["maxDepth"], MAX_DEPTH);
    }

    #[test]
    fn parse_comments_keeps_only_renderable_comments() {
        let json = serde_json::json!({
            "data": { "postInfoById": { "commentForest": { "trees": [
                { "depth": 0, "node": {
                    "__typename": "Comment", "id": "t1_aaa",
                    "authorInfo": { "name": "author" }, "score": 5,
                    "permalink": "/r/x/comments/p/_/aaa/",
                    "createdAt": "2026-11-27T13:10:26.276000+0000",
                    "content": { "markdown": "  text  ", "richtextMedia": [
                        { "__typename": "VideoAsset", "width": 720, "height": 786,
                          "hlsUrl": "https://v.redd.it/link/p/asset/v1/HLSPlaylist.m3u8?a=imza" },
                        { "__typename": "ImageAsset", "width": 200, "height": 200,
                          "url": "https://external-preview.redd.it/g.gif?s=1" },
                        { "__typename": "Bilinmeyen", "url": "https://x" }
                    ] } } },
                { "depth": 1, "parentId": "t1_aaa", "node": {
                    "__typename": "Comment", "id": "t1_ddd",
                    "authorInfo": { "name": "yanitci" },
                    "content": { "markdown": "reply" } } },
                { "depth": 1, "node": { "__typename": "MoreComments" } },
                { "depth": 1, "more": { "count": 3, "cursor": "abc" } },
                { "depth": 1, "node": {
                    "__typename": "Comment", "id": "t1_bbb",
                    "authorInfo": { "name": "deleted_user" },
                    "content": { "markdown": "[removed]" } } },
                { "depth": 2, "node": { "__typename": "DeletedComment" } },
                { "depth": 2, "node": {
                    "__typename": "Comment", "id": "t1_ccc",
                    "authorInfo": { "name": "bos" },
                    "content": { "markdown": "   " } } }
            ] } } }
        });

        assert_eq!(
            parse_comments(&json),
            vec![
                Comment {
                    id: "aaa".to_string(),
                    author: "author".to_string(),
                    body: "text".to_string(),
                    parent_id: None,
                    score: Some(5),
                    permalink: Some("/r/x/comments/p/_/aaa/".to_string()),
                    created_at: Some(1_795_785_026),
                    media: vec![
                        Media {
                            alt: None,
                            kind: MediaKind::Video,
                            url: "https://v.redd.it/link/p/asset/v1/HLSPlaylist.m3u8?a=imza"
                                .to_string(),
                            poster: None,
                            width: Some(720),
                            height: Some(786),
                            duration: None,
                        },
                        Media {
                            alt: None,
                            kind: MediaKind::Image,
                            url: "https://external-preview.redd.it/g.gif?s=1".to_string(),
                            poster: None,
                            width: Some(200),
                            height: Some(200),
                            duration: None,
                        },
                    ],
                },
                Comment {
                    id: "ddd".to_string(),
                    author: "yanitci".to_string(),
                    body: "reply".to_string(),
                    parent_id: Some("aaa".to_string()),
                    score: None,
                    permalink: None,
                    created_at: None,
                    media: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn video_playlist_becomes_the_top_variant_mp4() {
        let master = "#EXT-X-STREAM-INF:BANDWIDTH=1\nCMAF_270.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=9\nCMAF_1080.m3u8";
        assert_eq!(
            mp4_url(
                "https://v.redd.it/link/p/asset/v1/HLSPlaylist.m3u8?a=imza",
                master
            )
            .as_deref(),
            Some("https://v.redd.it/link/p/asset/v1/CMAF_1080.mp4")
        );
        let foreign = serde_json::json!({ "__typename": "VideoAsset",
            "hlsUrl": "https://evil.example/HLSPlaylist.m3u8" });
        assert_eq!(rich_media(&foreign), None);
    }

    #[test]
    fn parse_comments_tolerates_unexpected_shapes() {
        for json in [
            serde_json::json!({}),
            serde_json::json!({ "data": null }),
            serde_json::json!({ "errors": [{ "message": "boom" }] }),
            serde_json::json!({ "data": { "postInfoById": { "commentForest": { "trees": [] } } } }),
        ] {
            assert!(parse_comments(&json).is_empty(), "{json}");
        }
    }
}
