//! Steam news/announcement card: store news (`store.steampowered.com/news/app/{id}/view/{event}`)
//! and community announcements
//! (`steamcommunity.com/games/{id}/announcements/detail/{announcement}`).
//!
//! Data comes from `store.steampowered.com/events/ajaxgetpartnerevent` (no key); `lang_list=21_0`
//! returns the Turkish translation if there is one, otherwise English. The body is Steam BBCode
//! converted to Discord markdown:
//! the start is on the card, the rest in the collapsible section, and text that does not fit there
//! either is read page by page with "Devamını oku" ([`super::pager`]). The game's name comes from
//! `GetItems` in parallel; without it the details show only the type.

use serde_json::{Value, json};

use super::components::{MEDIA_GALLERY, collapsible, link_button, row, split_preview, text};
use super::pager;
use super::render::escape_markdown;
use super::steam::{STEAM_BLUE, date, store_item, store_url};
use super::{Author, BuiltinPost, CustomCard};
use crate::converters::parser::{ParsedPost, Platform};

const EVENT_API: &str = "https://store.steampowered.com/events/ajaxgetpartnerevent/";
/// Steam language order: Turkish (21), otherwise English (0).
const LANGUAGES: &str = "21_0";
const TURKISH: usize = 21;
const CLAN_IMAGES: &str = "https://clan.akamai.steamstatic.com/images";
/// Start of the body visible on the card.
const PREVIEW_CHARS: usize = 400;
/// Total body on the card; leaves room for title and user note within Discord's 4000 character
/// limit.
const CARD_BODY_LIMIT: usize = 3200;

/// Id in the link: store news has an event id, a community announcement an announcement id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NewsLink {
    appid: u64,
    gid: u64,
    announcement: bool,
}

impl NewsLink {
    pub(super) fn from_url(url: &str) -> Option<Self> {
        let (rest, announcement) = if let Some(rest) = url.split("/news/app/").nth(1) {
            (rest.replacen("/view/", "/", 1), false)
        } else {
            let rest = url.split("steamcommunity.com/games/").nth(1)?;
            (rest.replacen("/announcements/detail/", "/", 1), true)
        };
        let mut parts = rest.split(['/', '?', '#']);
        Some(Self {
            appid: parts.next()?.parse().ok()?,
            gid: parts.next()?.parse().ok()?,
            announcement,
        })
    }
}

/// Short path without the domain (carried in the id of the "Devamını oku" button).
pub(super) fn compact_path(url: &str) -> Option<String> {
    let NewsLink {
        appid,
        gid,
        announcement,
    } = NewsLink::from_url(url)?;
    Some(if announcement {
        format!("games/{appid}/announcements/detail/{gid}")
    } else {
        format!("news/app/{appid}/view/{gid}")
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct News {
    title: String,
    game: Option<String>,
    kind: &'static str,
    /// Unix seconds.
    posted: Option<i64>,
    image: Option<String>,
    /// The whole body (Discord markdown).
    body: String,
}

pub(super) async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    link: NewsLink,
) -> Result<BuiltinPost, String> {
    let id = if link.announcement {
        "announcement_gid"
    } else {
        "event_gid"
    };
    let url = format!(
        "{EVENT_API}?appid={}&{id}={}&lang_list={LANGUAGES}",
        link.appid, link.gid
    );
    let (event, item) = tokio::join!(
        super::get_json::<Value>(client, &url),
        store_item(client, link.appid)
    );
    let event = event?;
    if event["success"].as_u64() != Some(1) {
        return Err(format!("Steam news not found ({})", link.gid));
    }
    let game = item
        .ok()
        .and_then(|item| item["name"].as_str().map(str::to_string));
    let news = read_event(&event["event"], game).ok_or("Steam news unreadable")?;

    let mut post = BuiltinPost::new(
        Platform::Steam,
        parsed.original_url.clone(),
        Author::new("Steam", ""),
    );
    post.title = Some(news.title.clone());
    post.extra_label = Some("Steam".to_string());
    let read_more = pager::read_more_row(&post, false);
    post.custom_card = Some(build_card(
        &news,
        &parsed.original_url,
        link.appid,
        read_more,
    ));
    post.text = news.body;
    Ok(post)
}

fn read_event(event: &Value, game: Option<String>) -> Option<News> {
    let body = &event["announcement_body"];
    let title = body["headline"]
        .as_str()
        .or_else(|| event["event_name"].as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())?
        .to_string();
    let clan = body["clanid"].as_str().map(str::to_string).or_else(|| {
        // `clan_steamid` is a 64-bit group id; its lower 32 bits are the account id.
        event["clan_steamid"]
            .as_str()?
            .parse::<u64>()
            .ok()
            .map(|id| (id & 0xFFFF_FFFF).to_string())
    });
    let raw = body["body"].as_str().unwrap_or_default();

    let meta: Value = event["jsondata"]
        .as_str()
        .and_then(|j| serde_json::from_str(j).ok())
        .unwrap_or(Value::Null);
    let image = ["localized_capsule_image", "localized_title_image"]
        .into_iter()
        .find_map(|key| localized(&meta[key]))
        .zip(clan.as_deref())
        .map(|(file, clan)| format!("{CLAN_IMAGES}/{clan}/{file}"))
        .or_else(|| first_image(raw));

    Some(News {
        title,
        game,
        kind: kind(event["event_type"].as_u64()),
        posted: body["posttime"]
            .as_i64()
            .or_else(|| event["rtime32_start_time"].as_i64())
            .filter(|t| *t > 0),
        image,
        body: bbcode_to_markdown(raw),
    })
}

/// From a language array: Turkish, otherwise English, otherwise the first non-empty item.
fn localized(list: &Value) -> Option<String> {
    let list = list.as_array()?;
    [TURKISH, 0]
        .into_iter()
        .filter_map(|index| list.get(index))
        .chain(list.iter())
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .map(str::to_string)
}

fn kind(event_type: Option<u64>) -> &'static str {
    match event_type {
        Some(12) => "Yama notları",
        Some(13) => "Güncelleme",
        Some(14) => "Büyük güncelleme",
        Some(28) => "Haber",
        _ => "Duyuru",
    }
}

fn clan_image(url: &str) -> String {
    url.trim()
        .trim_matches('"')
        .replace("{STEAM_CLAN_IMAGE}", CLAN_IMAGES)
}

/// First image in the body: `[img]url[/img]` or `[img src="url"]`.
fn first_image(body: &str) -> Option<String> {
    let start = body.find("[img")?;
    let tag_end = start + body[start..].find(']')?;
    let tag = &body[start..tag_end];
    let url = if let Some((_, src)) = tag.split_once("src=") {
        clan_image(src.split_whitespace().next()?)
    } else {
        let rest = &body[tag_end + 1..];
        clan_image(&rest[..rest.find("[/img]")?])
    };
    url.starts_with("https://").then_some(url)
}

/// Steam BBCode → Discord markdown. Headings become bold lines (so they do not compete with the
/// card's title), list items `- `, links `[text](address)`; images, videos and tables are skipped.
/// Plain text is escaped.
fn bbcode_to_markdown(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut skip = 0usize;
    let mut heading = 0usize;
    let mut in_item = false;
    // Open links: (start of the text in the output, address).
    let mut links: Vec<(usize, Option<String>)> = Vec::new();
    let mut rest = body;
    while let Some(open) = rest.find('[') {
        if skip == 0 {
            out.push_str(&escape_markdown(&rest[..open]));
        }
        let after = &rest[open..];
        let Some(close) = after.find(']') else {
            if skip == 0 {
                out.push_str(&escape_markdown(after));
            }
            rest = "";
            break;
        };
        let tag = &after[1..close];
        rest = &after[close + 1..];
        let closing = tag.starts_with('/');
        let tag_body = tag.trim_start_matches('/');
        let (name, arg) = match tag_body.find(['=', ' ']) {
            Some(i) => (&tag_body[..i], Some(&tag_body[i + 1..])),
            None => (tag_body, None),
        };
        let name = name.to_ascii_lowercase();
        // Unknown text in brackets ("[Beta]") stays as is.
        let known = matches!(
            name.as_str(),
            "h1" | "h2"
                | "h3"
                | "h4"
                | "b"
                | "i"
                | "u"
                | "strike"
                | "s"
                | "url"
                | "list"
                | "olist"
                | "*"
                | "p"
                | "br"
                | "hr"
                | "img"
                | "video"
                | "previewyoutube"
                | "table"
                | "tr"
                | "td"
                | "th"
                | "quote"
                | "code"
                | "spoiler"
                | "noparse"
                | "expand"
                | "carousel"
                | "dynamiclink"
        );
        if !known {
            if skip == 0 {
                out.push_str(&escape_markdown(&format!("[{tag}]")));
            }
            continue;
        }
        let media = matches!(
            name.as_str(),
            "img" | "video" | "previewyoutube" | "table" | "carousel" | "dynamiclink"
        );
        if media {
            // `[img src=…][/img]`, `[img]url[/img]`: content is skipped until the closing tag.
            if closing {
                skip = skip.saturating_sub(1);
            } else if !tag.ends_with('/') {
                skip += 1;
            }
            continue;
        }
        if skip > 0 {
            continue;
        }
        match (name.as_str(), closing) {
            ("h1" | "h2" | "h3" | "h4", false) => {
                heading += 1;
                out.push_str("\n\n**");
            }
            ("h1" | "h2" | "h3" | "h4", true) => {
                heading = heading.saturating_sub(1);
                out.push_str("**\n");
            }
            // Emphasis inside a heading must not make it bold twice.
            ("b" | "i" | "u", _) if heading > 0 => {}
            ("b", _) => out.push_str("**"),
            ("i", _) => out.push('*'),
            ("u", _) => out.push_str("__"),
            ("strike" | "s", _) => out.push_str("~~"),
            ("url", false) => {
                let href = arg.map(clan_image).filter(|h| h.starts_with("http"));
                links.push((out.len(), href));
            }
            ("url", true) => {
                if let Some((start, href)) = links.pop() {
                    let label = out[start..].trim().to_string();
                    let href = href.unwrap_or_else(|| label.replace('\\', ""));
                    out.truncate(start);
                    if href.starts_with("http") && !label.is_empty() {
                        out.push_str(&format!("[{label}](<{href}>)"));
                    } else {
                        out.push_str(&label);
                    }
                }
            }
            ("*", false) => {
                // A source line break between items must not leave a blank line.
                if in_item {
                    out.truncate(out.trim_end().len());
                }
                in_item = true;
                out.push_str("\n- ");
            }
            ("list" | "olist" | "br" | "quote", _) | ("p", true) => {
                in_item = false;
                out.push('\n');
            }
            ("hr", false) => out.push_str("\n\n"),
            ("spoiler", _) => out.push_str("||"),
            ("code", _) => out.push('`'),
            _ => {}
        }
    }
    if skip == 0 {
        out.push_str(&escape_markdown(rest));
    }
    normalize(&out)
}

/// Drops trailing whitespace, keeps at most one blank line and removes empty emphasis marks.
fn normalize(text: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.trim_start_matches("**** ").to_string();
        let empty = line.is_empty() || line == "****" || line == "-";
        if empty {
            if lines.last().is_some_and(|l| !l.is_empty()) {
                lines.push(String::new());
            }
        } else {
            lines.push(line);
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// Shortens with [`cut`]; a `||` left open by the cut is closed so the spoiler stays hidden.
fn excerpt(text: &str, limit: usize) -> String {
    let mut out = cut(text, limit);
    if out.matches("||").count() % 2 == 1 {
        out.push_str("||");
    }
    out
}

/// Shortens at a paragraph (blank line) boundary; if the first paragraph alone is too long, cuts by
/// characters.
fn cut(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for paragraph in text.split("\n\n") {
        let next = if out.is_empty() {
            paragraph.chars().count()
        } else {
            out.chars().count() + 2 + paragraph.chars().count()
        };
        if next > limit {
            if out.is_empty() {
                return crate::utils::truncate_chars(paragraph, limit);
            }
            // A subheading whose text was cut off must not be left hanging.
            if let Some((kept, last)) = out.rsplit_once("\n\n")
                && is_heading(last)
            {
                out.truncate(kept.len());
            }
            out.push_str(" …");
            return out;
        }
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(paragraph);
    }
    out
}

/// A single-line bold paragraph: comes from a BBCode heading.
fn is_heading(paragraph: &str) -> bool {
    !paragraph.contains('\n')
        && paragraph.len() > 4
        && paragraph.starts_with("**")
        && paragraph.ends_with("**")
}

/// The start of the body is visible, the rest is under "Devamını göster". If the body does not fit
/// the card, the section ends with the `read_more` button.
fn body_components(body: &str, read_more: Option<Value>) -> Vec<Value> {
    if body.is_empty() {
        return Vec::new();
    }
    let shown = excerpt(body, CARD_BODY_LIMIT);
    let read_more = read_more.filter(|_| body.chars().count() > CARD_BODY_LIMIT);
    let Some((head, tail)) = split_preview(&shown, PREVIEW_CHARS) else {
        return std::iter::once(text(shown)).chain(read_more).collect();
    };
    // A subheading must not be left hanging in the visible part; it moves into the section with its
    // text.
    let (head, tail) = match head.rsplit_once("\n\n") {
        Some((kept, last)) if is_heading(last) => (kept.trim_end(), format!("{last}\n\n{tail}")),
        _ => (head, tail.to_string()),
    };
    let mut inside = vec![text(tail)];
    inside.extend(read_more);
    vec![text(head), collapsible("Devamını göster", inside)]
}

fn build_card(news: &News, url: &str, appid: u64, read_more: Option<Value>) -> CustomCard {
    // The title is plain white; the "Steam'de aç" button carries the link.
    let mut header = format!("## {}", escape_markdown(&news.title));
    let mut facts: Vec<String> = Vec::new();
    if let Some(game) = &news.game {
        facts.push(escape_markdown(game));
    }
    facts.push(news.kind.to_string());
    if let Some(posted) = news.posted {
        facts.push(date(posted));
    }
    header.push_str(&format!("\n-# {}", facts.join(" · ")));

    let mut components = vec![text(header)];
    if let Some(image) = &news.image {
        components.push(json!({
            "type": MEDIA_GALLERY,
            "items": [{ "media": { "url": image }, "description": news.title }],
        }));
    }
    components.extend(body_components(&news.body, read_more));
    components.push(row(vec![
        link_button("Steam'de aç", url, None),
        link_button("Oyun sayfası", &store_url(appid), None),
    ]));

    CustomCard {
        components,
        accent_color: Some(STEAM_BLUE),
        video_components: None,
        buttons: Vec::new(),
        embed: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample shortened from a real `ajaxgetpartnerevent` response (SCP: Secret Laboratory,
    /// Turkish).
    const EVENT: &str = r#"{
        "gid": "685271070563894457", "clan_steamid": "103582791460901430",
        "event_name": "Özel Beta Fiyatı $10'a Düşürüldü // Betaya Nasıl Erişilir",
        "event_type": 28, "appid": 700330, "votes_up": 369,
        "jsondata": "{\"localized_capsule_image\":[\"0379c3270a1dff849b9fa5bb29ca1286fc43d84e.png\",null]}",
        "announcement_body": {
            "gid": "685271070563894458", "clanid": "31380022",
            "headline": "Özel Beta Fiyatı $10'a Düşürüldü // Betaya Nasıl Erişilir",
            "posttime": 1796149247, "commentcount": 90, "voteupcount": 369, "language": 21,
            "body": "[h2][u][b]Tüm Personelin Dikkatine![/b][/u][/h2]\n\nUmarız hepiniz, 15.0 Sürümü yani Megapatch III ile gelen yeni içerikleri oynamaktan keyif almışsınızdır.\n\n[img src=\"{STEAM_CLAN_IMAGE}/31380022/d636f2785c8ab30b0fcf0d4a3ac87e58224d3dfa.png\"][/img]\n\n[h1]Betaya nasıl erişebilirim?[/h1]\n\n[list]\n[*]Patreon aracılığıyla [url=\"http://patreon.scpslgame.com/\"]Patreon Portalı’na[/url] giriş yapın,\n[*]Beta sekmesini *seçin*.\n[/list]"
        }
    }"#;

    #[test]
    fn store_and_community_links_carry_the_right_id() {
        assert_eq!(
            NewsLink::from_url(
                "https://store.steampowered.com/news/app/700330/view/685271070563894457"
            ),
            Some(NewsLink {
                appid: 700330,
                gid: 685271070563894457,
                announcement: false
            })
        );
        assert_eq!(
            NewsLink::from_url(
                "https://steamcommunity.com/games/730/announcements/detail/694279538276829776"
            ),
            Some(NewsLink {
                appid: 730,
                gid: 694279538276829776,
                announcement: true
            })
        );
        assert_eq!(
            NewsLink::from_url("https://store.steampowered.com/app/730/"),
            None
        );
    }

    #[test]
    fn event_reads_turkish_headline_and_capsule() {
        let event: Value = serde_json::from_str(EVENT).unwrap();
        let news = read_event(&event, Some("SCP: Secret Laboratory".into())).unwrap();
        assert_eq!(news.kind, "Haber");
        assert_eq!(
            news.image.as_deref(),
            Some(
                "https://clan.akamai.steamstatic.com/images/31380022/0379c3270a1dff849b9fa5bb29ca1286fc43d84e.png"
            )
        );
        let card = build_card(
            &news,
            "https://store.steampowered.com/news/app/700330/view/685271070563894457",
            700330,
            None,
        );
        let header = card.components[0]["content"].as_str().unwrap();
        assert_eq!(
            header,
            "## Özel Beta Fiyatı $10'a Düşürüldü // Betaya Nasıl Erişilir\n-# SCP: Secret Laboratory · Haber · 1 Ara 2026"
        );
        assert_eq!(card.components[1]["type"], MEDIA_GALLERY);
    }

    #[test]
    fn bbcode_becomes_clean_discord_markdown() {
        let event: Value = serde_json::from_str(EVENT).unwrap();
        let md = bbcode_to_markdown(event["announcement_body"]["body"].as_str().unwrap());
        assert_eq!(
            md,
            "**Tüm Personelin Dikkatine!**\n\nUmarız hepiniz, 15.0 Sürümü yani Megapatch III ile gelen yeni içerikleri oynamaktan keyif almışsınızdır.\n\n**Betaya nasıl erişebilirim?**\n\n- Patreon aracılığıyla [Patreon Portalı’na](<http://patreon.scpslgame.com/>) giriş yapın,\n- Beta sekmesini \\*seçin\\*."
        );
    }

    #[test]
    fn unknown_brackets_bare_urls_and_images_are_handled() {
        assert_eq!(bbcode_to_markdown("[Beta] notes"), "\\[Beta\\] notes");
        assert_eq!(
            bbcode_to_markdown("[url]https://example.com/a[/url]"),
            "[https://example.com/a](<https://example.com/a>)"
        );
        assert_eq!(bbcode_to_markdown("a[img]https://x/y.png[/img]b"), "ab");
        assert_eq!(
            first_image("x [img]{STEAM_CLAN_IMAGE}/1/a.png[/img]").as_deref(),
            Some("https://clan.akamai.steamstatic.com/images/1/a.png")
        );
    }

    #[test]
    fn long_body_folds_and_only_an_oversized_one_gets_read_more() {
        let button = || Some(json!({ "type": 1 }));
        let paragraph = "A long paragraph. ".repeat(10);
        let short = body_components("Short.", button());
        assert_eq!(short, vec![text("Short.")]);

        let heading = format!("{paragraph}\n\n**Title**\n\n{}", paragraph.repeat(4));
        let parts = body_components(&heading, button());
        assert!(!parts[0]["content"].as_str().unwrap().contains("Title"));
        let inside = parts[1]["items"][0]["components"].as_array().unwrap();
        assert!(
            inside[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("**Title**")
        );
        assert_eq!(inside.len(), 1, "a body that fits has no button");

        let long = vec![paragraph.as_str(); 30].join("\n\n");
        let parts = body_components(&long, button());
        assert_eq!(parts[1]["items"][0]["components"][1]["type"], 1);
    }

    #[test]
    fn excerpt_cuts_at_paragraphs() {
        let text = "First paragraph.\n\nThe second paragraph is a bit longer.\n\nThird.";
        assert_eq!(excerpt(text, 40), "First paragraph. …");
        assert_eq!(excerpt(text, 500), text);
        let dangling = "Intro.\n\n**Subheading**\n\nA long paragraph goes on here.";
        assert_eq!(excerpt(dangling, 30), "Intro. …");
        assert_eq!(
            excerpt("a single, very long paragraph", 8).chars().count(),
            8
        );
    }

    #[test]
    fn excerpt_keeps_a_cut_spoiler_hidden() {
        for text in ["||the butler did it|| end", "||the butler\n\ndid it|| end"] {
            let cut = excerpt(text, 12);
            assert!(cut.starts_with("||") && cut.ends_with("||"), "{cut}");
            assert_eq!(cut.matches("||").count(), 2, "{cut}");
        }
    }

    #[tokio::test]
    #[ignore = "requires live Steam access; run explicitly"]
    async fn live_steam_news() {
        let client = reqwest::Client::new();
        for url in [
            "https://store.steampowered.com/news/app/700330/view/685271070563894457",
            "https://steamcommunity.com/games/700330/announcements/detail/685271070563894458",
            // Long patch notes: the "Devamını oku" pages.
            "https://steamcommunity.com/games/1091500/announcements/detail/671761540138929448",
        ] {
            let parsed = ParsedPost {
                platform: Platform::Steam,
                is_spoiler: false,
                user_comment: None,
                original_url: url.into(),
            };
            let post = super::super::steam::fetch(&client, &parsed)
                .await
                .expect("haber");
            let card = post.custom_card.unwrap();
            println!(
                "{}",
                serde_json::to_string_pretty(&card.components).unwrap()
            );
            if let Ok(dir) = std::env::var("STEAM_OUT") {
                std::fs::write(
                    format!("{dir}/news-{}.json", url.rsplit('/').next().unwrap()),
                    serde_json::to_string_pretty(&card.components).unwrap(),
                )
                .unwrap();
            }
        }
    }
}
