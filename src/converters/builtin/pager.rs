//! Image gallery paging: for posts with more images than the gallery limit (10), ◀ ▶ buttons
//! replace the gallery content in place. No state is kept in the message: the `custom_id` carries
//! the page and post link, and a click fetches the post again (from the cache).
//!
//! Text paging for Reddit, Steam news and quoted X posts: "Devamını oku" / "Tam gönderiyi gör" opens
//! the full text in a message visible only to the clicking user, with ◀ ▶ pages (see
//! [`text_page`]); the card does not change.

use serde_json::{Value, json};

use super::components::{self, ACTION_ROW, MEDIA_GALLERY, action_button};
use super::render::{escape_markdown, remote_gif_url};
use super::{BuiltinPost, MediaKind, reddit, steam_news, twitter, v2};
use crate::config::Config;
use crate::converters::parser::{Platform, parse_message};
use crate::locale::Lang;
use crate::settings::EngineSettings;
use crate::utils::truncate_chars;

/// `id`s of the components updated in place (see `miniflux::BODY_COMPONENT_ID`).
pub const GALLERY_COMPONENT_ID: u64 = 7411;
const PAGER_COMPONENT_ID: u64 = 7412;
/// `imgs:{page}:{link (without https://)}`; Discord limits `custom_id` to 100 characters.
pub const CUSTOM_ID_PREFIX: &str = "imgs:";
const CUSTOM_ID_LIMIT: usize = 100;
/// A Media Gallery holds at most 10 items: up to 10 images make one gallery, more go onto extra
/// pages.
const GALLERY_LIMIT: usize = 10;
/// `rtext:{page}:{s = hidden | a = open}:{path}` (see [`text_path`]).
pub const TEXT_CUSTOM_ID_PREFIX: &str = "rtext:";
/// An embed description has at most 4096 characters; for hidden text the title (≤ 300) goes into it
/// too.
const TEXT_PAGE_CHARS: usize = 3500;
const EMBED_TITLE_LIMIT: usize = 256;

/// Pageable images of the post: only if all media are plain images (no video/GIF).
pub fn all_images(post: &BuiltinPost) -> Vec<&str> {
    if post
        .media
        .iter()
        .any(|media| media.kind != MediaKind::Image)
    {
        return Vec::new();
    }
    post.media.iter().map(|media| media.url.as_str()).collect()
}

/// Page button row; `None` if there is nothing to page or the `custom_id` does not fit.
pub fn pager_row(post: &BuiltinPost, page: usize) -> Option<Value> {
    let total = all_images(post).len();
    let pages = total.div_ceil(GALLERY_LIMIT);
    let rest = post.url.strip_prefix("https://")?;
    let target = |page: usize| format!("{CUSTOM_ID_PREFIX}{page}:{rest}");
    if pages < 2 || target(pages - 1).len() > CUSTOM_ID_LIMIT {
        return None;
    }
    let mut row = nav_row(page, pages, target, &format!("{CUSTOM_ID_PREFIX}i"));
    row["id"] = json!(PAGER_COMPONENT_ID);
    Some(row)
}

/// ◀ n/N ▶ row; `target` supplies the `custom_id` of a page button, `indicator` that of the
/// disabled middle one.
fn nav_row(page: usize, pages: usize, target: impl Fn(usize) -> String, indicator: &str) -> Value {
    json!({
        "type": ACTION_ROW,
        "components": [
            action_button("◀", target(page.saturating_sub(1)), page == 0),
            action_button(&format!("{}/{pages}", page + 1), indicator.to_string(), true),
            action_button("▶", target((page + 1).min(pages - 1)), page + 1 >= pages),
        ],
    })
}

/// Button click: fetches the post again and replaces the gallery items and the page row.
pub async fn turn_page(
    client: &reqwest::Client,
    config: &Config,
    engine: &EngineSettings,
    custom_id: &str,
    components: &mut Value,
) -> Result<(), String> {
    let (page, rest) = custom_id
        .strip_prefix(CUSTOM_ID_PREFIX)
        .and_then(|tail| tail.split_once(':'))
        .ok_or("invalid page id")?;
    let page: usize = page.parse().map_err(|_| "invalid page")?;
    let parsed = parse_message(&format!("https://{rest}")).ok_or("link could not be parsed")?;
    let post = super::fetch(client, &parsed, engine, config).await?;
    let images = all_images(&post);
    let row = pager_row(&post, page).ok_or("no images to page")?;
    let slice = images
        .get(page * GALLERY_LIMIT..)
        .filter(|s| !s.is_empty())
        .ok_or("no such page")?;
    let slice = &slice[..slice.len().min(GALLERY_LIMIT)];
    if swap(components, slice, &row, &post) {
        Ok(())
    } else {
        Err("gallery not found in the message".into())
    }
}

/// Splits text into pages of at most `max` characters, preferably at a paragraph, then a line, then
/// a space.
pub fn paginate(text: &str, max: usize) -> Vec<String> {
    let mut pages = Vec::new();
    let mut rest = text.trim();
    while rest.chars().count() > max {
        let limit = rest.char_indices().nth(max).map_or(rest.len(), |(i, _)| i);
        let window = &rest[..limit];
        let half = window.len() / 2;
        let cut = ["\n\n", "\n", " "]
            .iter()
            .find_map(|sep| window.rfind(sep).filter(|at| *at >= half))
            .unwrap_or(limit);
        pages.push(rest[..cut].trim().to_string());
        rest = rest[cut..].trim_start();
    }
    pages.push(rest.to_string());
    pages
}

/// A `||spoiler||` split at a page boundary stays closed on both sides.
fn close_spoilers(pages: &mut [String]) {
    let mut open = false;
    for page in pages {
        if open {
            page.insert_str(0, "||");
        }
        open = page.matches("||").count() % 2 == 1;
        if open {
            page.push_str("||");
        }
    }
}

/// Short path, without the domain, of a post whose text can be paged.
fn text_path(url: &str) -> Option<String> {
    reddit::compact_path(url)
        .or_else(|| steam_news::compact_path(url))
        .or_else(|| twitter::compact_path(url))
}

/// Inverse of [`text_path`]; `None` unless the path has exactly the short form the card produces.
fn text_url(path: &str) -> Option<String> {
    let host = match path.split('/').next()? {
        "comments" => "www.reddit.com",
        "news" => "store.steampowered.com",
        "games" => "steamcommunity.com",
        "i" => "x.com",
        _ => return None,
    };
    let url = format!("https://{host}/{path}");
    (text_path(&url).as_deref() == Some(path)).then_some(url)
}

/// "Devamını oku" row below a shortened body; `None` if no post path can be derived.
pub fn read_more_row(post: &BuiltinPost, hidden: bool, lang: Lang) -> Option<Value> {
    let button = text_button(&post.url, hidden, lang.pick("Devamını oku", "Read more"))?;
    Some(json!({ "type": ACTION_ROW, "components": [button] }))
}

/// Button that opens the full text of the post at `url`; `None` if no post path can be derived.
pub fn text_button(url: &str, hidden: bool, label: &str) -> Option<Value> {
    let path = text_path(url)?;
    let flag = if hidden { 's' } else { 'a' };
    let id = format!("{TEXT_CUSTOM_ID_PREFIX}0:{flag}:{path}");
    Some(action_button(label, id, false))
}

pub(super) fn thread_button(post: &BuiltinPost, hidden: bool, lang: Lang) -> Option<Value> {
    let (_, total) = post.thread_position.filter(|(_, n)| *n > 1)?;
    let path = twitter::compact_path(&post.url)?;
    let id = path.strip_prefix("i/status/")?;
    let label = lang.pick(
        format!("Zinciri oku · {total}"),
        format!("Read thread · {total}"),
    );
    let flag = if hidden { 's' } else { 'a' };
    Some(action_button(
        &label,
        format!("rtext:0:{flag}:thread/{id}/{id}"),
        false,
    ))
}

fn thread_controls(
    ids: &[String],
    index: usize,
    anchor: &str,
    flag: &str,
    lang: Lang,
) -> Vec<Value> {
    let prefix = format!("rtext:0:{flag}:thread/{anchor}/");
    let mut rows = vec![nav_row(
        index,
        ids.len(),
        |n| {
            if n == index {
                "rtext:thread:edge".to_string()
            } else {
                format!("{prefix}{}", ids[n])
            }
        },
        "rtext:thread",
    )];
    if ids.len() > 2 {
        let start = index.saturating_sub(12).min(ids.len().saturating_sub(25));
        let options: Vec<_> = ids
            .iter()
            .enumerate()
            .skip(start)
            .take(25)
            .map(|(n, id)| {
                let label = lang.pick(format!("{}. gönderi", n + 1), format!("Post {}", n + 1));
                json!({"label":label,"value":id,"default":n==index})
            })
            .collect();
        rows.push(components::row(vec![
            json!({"type":components::STRING_SELECT,
            "custom_id":format!("{prefix}pick"),"options":options,
            "placeholder":lang.pick("Gönderiye git","Go to post")}),
        ]));
    }
    rows
}

pub fn thread_selection(id: &str, values: &[String]) -> Option<String> {
    let [selected] = values else { return None };
    let prefix = id.strip_suffix("pick")?;
    (prefix.contains(":thread/") && twitter::valid_id(selected))
        .then(|| format!("{prefix}{selected}"))
}

/// Click on a [`text_button`] or a page: fetches the post again and returns the message body of that
/// page.
pub async fn text_page(
    client: &reqwest::Client,
    config: &Config,
    engine: &EngineSettings,
    custom_id: &str,
) -> Result<Value, String> {
    let mut parts = custom_id
        .strip_prefix(TEXT_CUSTOM_ID_PREFIX)
        .ok_or("invalid text id")?
        .splitn(3, ':');
    let (Some(page), Some(flag), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("invalid text id".into());
    };
    let page: usize = page.parse().map_err(|_| "invalid page")?;
    if !matches!(flag, "a" | "s") {
        return Err("invalid visibility".into());
    }
    if let Some(id) = path.strip_prefix("poll/") {
        let poll = twitter::fresh_poll(client, id).await?;
        let children = v2::poll_components(&poll, id, engine.lang, flag == "s");
        return Ok(
            json!({"flags":v2::COMPONENTS_V2_FLAG,"components":[components::container(None,children)],"allowed_mentions":{"parse":[]}}),
        );
    }
    let mut controls = Vec::new();
    let url = if let Some(thread) = path.strip_prefix("thread/") {
        let (anchor, target) = thread.split_once('/').ok_or("invalid thread path")?;
        let ids = twitter::thread_ids(client, anchor)
            .await
            .ok_or("thread unavailable")?;
        let index = ids
            .iter()
            .position(|id| id == target)
            .ok_or("post missing from thread")?;
        if ids.len() > 1 {
            controls = thread_controls(&ids, index, anchor, flag, engine.lang);
        }
        format!("https://x.com/i/status/{target}")
    } else {
        text_url(path).ok_or("invalid post path")?
    };
    let parsed = parse_message(&url).ok_or("link could not be parsed")?;
    let mut post = super::fetch(client, &parsed, engine, config).await?;
    // The fast X fallback has no translation, but the card may show one: wait for it here.
    if post.platform == Platform::Twitter
        && twitter::translation_missing(&post, engine)
        && let Some(full) = super::enrich(client, &post, engine).await
    {
        post = std::sync::Arc::new(full);
    }
    // X text is plain; Reddit and Steam bodies are markdown on purpose.
    let text = if post.platform == Platform::Twitter {
        v2::escape_block_markers(&post.text)
    } else {
        post.text.clone()
    };
    let mut pages = paginate(&text, TEXT_PAGE_CHARS);
    close_spoilers(&mut pages);
    let hidden = flag == "s" || post.sensitive || post.source_spoiler;
    let mut payload = text_payload(&post, &pages, page, hidden, path);
    if !controls.is_empty() {
        payload["components"]
            .as_array_mut()
            .ok_or("missing reader components")?
            .extend(controls);
    }
    Ok(payload)
}

fn text_payload(
    post: &BuiltinPost,
    pages: &[String],
    page: usize,
    spoiler: bool,
    path: &str,
) -> Value {
    let page = page.min(pages.len() - 1);
    let title = post
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(&post.author.name);
    // An embed title cannot be a spoiler: on a hidden post the title is hidden together with the
    // text.
    let title = truncate_chars(
        title,
        if post.platform == Platform::Twitter {
            120
        } else {
            EMBED_TITLE_LIMIT
        },
    );
    let title = title.as_str();
    let embed = if spoiler {
        let body = format!("**{}**\n{}", escape_markdown(title), pages[page]);
        json!({ "description": format!("||{}||", body.replace("||", "")) })
    } else {
        json!({
            "title": truncate_chars(title, EMBED_TITLE_LIMIT),
            "url": post.url,
            "description": pages[page],
        })
    };
    let mut components = Vec::new();
    if pages.len() > 1 {
        let flag = if spoiler { 's' } else { 'a' };
        let target = |to: usize| format!("{TEXT_CUSTOM_ID_PREFIX}{to}:{flag}:{path}");
        components.push(nav_row(
            page,
            pages.len(),
            target,
            &format!("{TEXT_CUSTOM_ID_PREFIX}i"),
        ));
    }
    if post.platform == Platform::Twitter {
        let body = if spoiler {
            embed["description"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        } else {
            let title = escape_markdown(title);
            format!("**[{title}]({})**\n{}", post.url, pages[page])
        };
        let mut children = vec![components::text(body)];
        children.extend(
            post.media
                .chunks(GALLERY_LIMIT)
                .take(10)
                .map(|items| gallery(items, spoiler)),
        );
        children.append(&mut components);
        return json!({
            "flags": v2::COMPONENTS_V2_FLAG,
            "components": [components::container(None, children)],
            "allowed_mentions": { "parse": [] },
        });
    }
    json!({ "embeds": [embed], "components": components, "allowed_mentions": { "parse": [] } })
}

/// All media of the post in their own order; an embed could not play the videos. Hidden media have
/// no alt text, because it would reveal the content.
pub(super) fn gallery(media: &[super::Media], spoiler: bool) -> Value {
    let item = |media: &super::Media| {
        let url = match media.kind {
            MediaKind::Gif => remote_gif_url(&media.url),
            MediaKind::Image => super::media::card_image_url(&media.url),
            MediaKind::Video => media.url.clone(),
        };
        let mut item = v2::media_item(&url, spoiler);
        if !spoiler
            && let Some(alt) = media
                .alt
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            item["description"] = json!(truncate_chars(alt, 1024));
        }
        item
    };
    let items: Vec<Value> = media.iter().take(GALLERY_LIMIT).map(item).collect();
    json!({ "type": MEDIA_GALLERY, "items": items })
}

/// Replaces the gallery items (keeping their spoiler state) and the page row in the component tree.
fn swap(tree: &mut Value, urls: &[&str], row: &Value, post: &BuiltinPost) -> bool {
    match tree {
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |f, item| swap(item, urls, row, post) | f),
        Value::Object(object) => {
            match object.get("id").and_then(Value::as_u64) {
                Some(GALLERY_COMPONENT_ID) => {
                    let spoiler = object["items"][0]["spoiler"].as_bool().unwrap_or(false);
                    object.insert(
                        "items".into(),
                        urls.iter()
                            .map(|url| {
                                let mut item = v2::media_item(url, spoiler);
                                if !spoiler && let Some(alt) = v2::alt_text(post, url) {
                                    item["description"] = json!(alt);
                                }
                                item
                            })
                            .collect(),
                    );
                    return true;
                }
                Some(PAGER_COMPONENT_ID) => {
                    *tree = row.clone();
                    return false;
                }
                _ => {}
            }
            object
                .values_mut()
                .fold(false, |f, child| swap(child, urls, row, post) | f)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::{Author, Media};
    use crate::converters::parser::Platform;

    fn post(count: usize) -> BuiltinPost {
        let mut post = BuiltinPost::new(
            Platform::Bluesky,
            "https://bsky.app/profile/a.bsky.social/post/3abc",
            Author::new("a", "a"),
        );
        post.media = (0..count)
            .map(|i| Media {
                alt: None,
                kind: MediaKind::Image,
                url: format!("https://cdn/{i}.jpg"),
                poster: None,
                width: None,
                height: None,
                duration: None,
            })
            .collect();
        post
    }

    #[test]
    fn pager_only_for_more_images_than_page_size() {
        assert!(pager_row(&post(10), 0).is_none());
        let row = pager_row(&post(25), 0).unwrap();
        assert_eq!(row["components"][1]["label"], "1/3");
        assert_eq!(row["components"][0]["disabled"], true);
        let last = pager_row(&post(25), 2).unwrap();
        assert_eq!(last["components"][2]["disabled"], true);
    }

    #[test]
    fn reddit_text_pages_and_spoiler() {
        assert_eq!(
            reddit::compact_path("https://www.reddit.com/r/a/comments/abc/baslik/def/").as_deref(),
            Some("comments/abc/_/def")
        );
        let url = "https://www.reddit.com/comments/abc/_/def";
        assert_eq!(
            reddit::compact_path(url).as_deref(),
            Some("comments/abc/_/def")
        );
        assert_eq!(
            parse_message(url).map(|p| p.platform),
            Some(Platform::Reddit)
        );

        let mut post = post(0);
        post.title = Some("Title".into());
        let pages = vec!["one".to_string(), "two".to_string()];
        let open = text_payload(&post, &pages, 0, false, "comments/abc");
        assert_eq!(open["embeds"][0]["title"], "Title");
        assert_eq!(open["embeds"][0]["description"], "one");
        let row = &open["components"][0]["components"];
        assert_eq!(row[0]["disabled"], true);
        assert_eq!(row[2]["custom_id"], "rtext:1:a:comments/abc");

        let hidden = text_payload(&post, &pages, 9, true, "comments/abc");
        assert!(hidden["embeds"][0].get("title").is_none());
        assert_eq!(hidden["embeds"][0]["description"], "||**Title**\ntwo||");
        assert_eq!(hidden["components"][0]["components"][2]["disabled"], true);
    }

    #[test]
    fn full_tweet_shows_all_its_media() {
        let mut post = post(3);
        post.platform = Platform::Twitter;
        post.media[0].alt = Some("a cat".into());
        post.media[1].kind = MediaKind::Video;
        post.media[2].kind = MediaKind::Gif;
        post.media[2].url = "https://video.twimg.com/tweet_video/x.mp4".into();
        let pages = vec!["one".to_string(), "two".to_string()];

        let open = text_payload(&post, &pages, 0, false, "i/status/5");
        assert!(open.get("embeds").is_none());
        assert_eq!(open["flags"], v2::COMPONENTS_V2_FLAG);
        let children = &open["components"][0]["components"];
        assert!(children[0]["content"].as_str().unwrap().ends_with("\none"));
        let items = children[1]["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["description"], "a cat");
        assert_eq!(items[1]["media"]["url"], post.media[1].url.as_str());
        assert_eq!(
            items[2]["media"]["url"],
            remote_gif_url(&post.media[2].url).as_str()
        );
        assert_eq!(
            children[2]["components"][2]["custom_id"],
            "rtext:1:a:i/status/5"
        );

        let hidden = text_payload(&post, &pages, 0, true, "i/status/5");
        let children = &hidden["components"][0]["components"];
        assert!(children[0]["content"].as_str().unwrap().starts_with("||"));
        let items = children[1]["items"].as_array().unwrap();
        assert!(items.iter().all(|item| item["spoiler"] == true));
        assert!(items[0].get("description").is_none());
    }

    #[test]
    fn thread_reader_keeps_selection_bounded_and_private() {
        let ids: Vec<_> = (1..=50).map(|n| n.to_string()).collect();
        let rows = thread_controls(&ids, 49, "12", "s", Lang::Tr);
        let nav = &rows[0]["components"];
        assert_eq!(nav[0]["custom_id"], "rtext:0:s:thread/12/49");
        assert_eq!(nav[2]["disabled"], true);
        let menu = &rows[1]["components"][0];
        assert_eq!(menu["options"].as_array().unwrap().len(), 25);
        let id = menu["custom_id"].as_str().unwrap();
        assert_eq!(
            thread_selection(id, &["26".into()]).as_deref(),
            Some("rtext:0:s:thread/12/26")
        );
        assert!(thread_selection(id, &["../1".into()]).is_none());
        assert!(thread_selection(id, &[]).is_none());
        assert!(components::fits_message(&json!({"components":rows})));
    }

    #[test]
    fn text_paths_round_trip_and_reject_foreign_ones() {
        for path in [
            "comments/abc",
            "news/app/730/view/5",
            "games/730/announcements/detail/5",
            "i/status/5",
        ] {
            let url = text_url(path).unwrap();
            assert!(parse_message(&url).is_some(), "{url}");
        }
        for path in [
            "news/app/730/view/5/x",
            "news/app/x/view/5",
            "i/status/x",
            "../a",
            "",
        ] {
            assert_eq!(text_url(path), None, "{path}");
        }
    }

    #[test]
    fn spoiler_stays_closed_across_pages() {
        let mut pages = ["a ||b", "c", "d|| e"].map(String::from);
        close_spoilers(&mut pages);
        assert_eq!(pages, ["a ||b||", "||c||", "||d|| e"]);
    }

    #[test]
    fn swap_replaces_items_and_keeps_spoiler() {
        let mut tree = json!([{ "type": 12, "id": GALLERY_COMPONENT_ID,
            "items": [{ "media": { "url": "a" }, "spoiler": true }] },
            { "type": 1, "id": PAGER_COMPONENT_ID, "components": [] }]);
        assert!(swap(
            &mut tree,
            &["x", "y"],
            &json!({ "type": 1, "id": PAGER_COMPONENT_ID }),
            &post(2)
        ));
        assert_eq!(tree[0]["items"][1]["media"]["url"], "y");
        assert_eq!(tree[0]["items"][1]["spoiler"], true);
        let mut source = post(1);
        source.media[0].alt = Some("sunrise".into());
        tree[0]["items"][0]["spoiler"] = json!(false);
        assert!(swap(&mut tree, &all_images(&source), &json!({}), &source));
        assert_eq!(tree[0]["items"][0]["description"], "sunrise");
    }

    /// The fast fallback source carries the first response, without a translation.
    #[tokio::test]
    #[ignore = "requires live FxTwitter/vxTwitter access; run with DISCORD_TOKEN=x"]
    async fn live_full_post_is_translated() {
        let config = Config::from_env().expect("config");
        let engine = EngineSettings {
            x_alternative_source: true,
            translation_target: "tr".into(),
            ..EngineSettings::default()
        };
        let id = "rtext:0:a:i/status/2135329766949675294";
        let page = text_page(&reqwest::Client::new(), &config, &engine, id)
            .await
            .unwrap();
        let text = page["embeds"][0]["description"].as_str().unwrap();
        println!("{text}");
        assert!(!text.contains("よろしく"), "{text}");
    }
}
