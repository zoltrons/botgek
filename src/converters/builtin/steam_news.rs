//! Steam haber/duyuru kartı: mağaza haberi (`store.steampowered.com/news/app/{id}/view/{olay}`) ve
//! topluluk duyurusu (`steamcommunity.com/games/{id}/announcements/detail/{duyuru}`).
//!
//! Veri `store.steampowered.com/events/ajaxgetpartnerevent` (anahtarsız) uç noktasından gelir;
//! `lang_list=21_0` Türkçe çeviri varsa onu, yoksa İngilizceyi döndürür. Gövde Steam BBCode'udur,
//! Discord markdown'ına çevrilir: başı kartta, devamı açılır bölümdedir; oraya da sığmayan metin
//! "Devamını oku" ile sayfa sayfa okunur ([`super::pager`]). Oyunun adı ayrıca `GetItems`'tan
//! (paralel) alınır; gelmezse künyede yalnızca tür görünür.

use serde_json::{Value, json};

use super::components::{MEDIA_GALLERY, collapsible, link_button, row, split_preview, text};
use super::pager;
use super::render::escape_markdown;
use super::steam::{STEAM_BLUE, date, store_item, store_url};
use super::{Author, BuiltinPost, CustomCard};
use crate::converters::parser::{ParsedPost, Platform};

const EVENT_API: &str = "https://store.steampowered.com/events/ajaxgetpartnerevent/";
/// Steam dil sırası: Türkçe (21), yoksa İngilizce (0).
const LANGUAGES: &str = "21_0";
const TURKISH: usize = 21;
const CLAN_IMAGES: &str = "https://clan.akamai.steamstatic.com/images";
/// Kartta görünen baş kısım.
const PREVIEW_CHARS: usize = 400;
/// Karttaki toplam gövde; Discord'un 4000 karakterlik sınırından başlık ve kullanıcı notuna pay kalır.
const CARD_BODY_LIMIT: usize = 3200;

/// Bağlantının kimliği: mağaza haberi olay kimliği, topluluk duyurusu duyuru kimliği taşır.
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

/// Alan adı olmadan kısa yol ("Devamını oku" düğmesinin kimliğinde taşınır).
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
    /// Unix saniye.
    posted: Option<i64>,
    image: Option<String>,
    /// Gövdenin tamamı (Discord markdown).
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
        return Err(format!("Steam haberi bulunamadı ({})", link.gid));
    }
    let game = item
        .ok()
        .and_then(|item| item["name"].as_str().map(str::to_string));
    let news = read_event(&event["event"], game).ok_or("Steam haberi okunamadı")?;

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
        // `clan_steamid` 64 bitlik grup kimliği; alt 32 bit hesap kimliğidir.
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

/// Dil dizisinden Türkçe, yoksa İngilizce, yoksa ilk dolu öğe.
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

/// Gövdedeki ilk görsel: `[img]url[/img]` ya da `[img src="url"]`.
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

/// Steam BBCode → Discord markdown. Başlıklar kalın satır olur (kartın kendi başlığıyla yarışmasın),
/// liste öğeleri `- `, bağlantılar `[metin](adres)`; görsel, video ve tablo atlanır. Düz metin
/// kaçışlanır.
fn bbcode_to_markdown(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut skip = 0usize;
    let mut heading = 0usize;
    let mut in_item = false;
    // Açık bağlantılar: (çıktıdaki metin başlangıcı, adres).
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
        // Bilinmeyen köşeli parantez metni ("[Beta]") olduğu gibi kalır.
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
            // `[img src=…][/img]`, `[img]url[/img]`: kapanana dek içerik atlanır.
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
            // Başlığın içindeki vurgu ikinci kez kalınlaştırmasın.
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
                // Öğeler arasındaki kaynak satır sonu boş satır bırakmasın.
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

/// Satır sonu boşluklarını atar, en çok bir boş satır bırakır, boş vurgu işaretlerini temizler.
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

/// [`cut`] ile kısaltır; kesik ortasında kalan `||` kapatılır ki spoiler açıkta kalmasın.
fn excerpt(text: &str, limit: usize) -> String {
    let mut out = cut(text, limit);
    if out.matches("||").count() % 2 == 1 {
        out.push_str("||");
    }
    out
}

/// Paragraf (boş satır) sınırından kısaltır; ilk paragraf tek başına uzunsa karakterden keser.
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
            // Arkası kesilen ara başlık asılı kalmasın.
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

/// Tek satırlık kalın paragraf: BBCode başlığından gelir.
fn is_heading(paragraph: &str) -> bool {
    !paragraph.contains('\n')
        && paragraph.len() > 4
        && paragraph.starts_with("**")
        && paragraph.ends_with("**")
}

/// Gövdenin başı açıkta, devamı "Devamını göster" bölümünde. Karta sığmayan gövdede bölümün
/// sonuna `read_more` düğmesi gelir.
fn body_components(body: &str, read_more: Option<Value>) -> Vec<Value> {
    if body.is_empty() {
        return Vec::new();
    }
    let shown = excerpt(body, CARD_BODY_LIMIT);
    let read_more = read_more.filter(|_| body.chars().count() > CARD_BODY_LIMIT);
    let Some((head, tail)) = split_preview(&shown, PREVIEW_CHARS) else {
        return std::iter::once(text(shown)).chain(read_more).collect();
    };
    // Ara başlık açıkta asılı kalmasın, metniyle birlikte bölüme insin.
    let (head, tail) = match head.rsplit_once("\n\n") {
        Some((kept, last)) if is_heading(last) => (kept.trim_end(), format!("{last}\n\n{tail}")),
        _ => (head, tail.to_string()),
    };
    let mut inside = vec![text(tail)];
    inside.extend(read_more);
    vec![text(head), collapsible("Devamını göster", inside)]
}

fn build_card(news: &News, url: &str, appid: u64, read_more: Option<Value>) -> CustomCard {
    // Başlık düz beyaz; bağlantıyı "Steam'de aç" butonu taşır.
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

    /// Gerçek `ajaxgetpartnerevent` yanıtından (SCP: Secret Laboratory, Türkçe) kısaltılmış örnek.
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
        assert_eq!(bbcode_to_markdown("[Beta] notları"), "\\[Beta\\] notları");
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
        let paragraph = "Uzun bir paragraf. ".repeat(10);
        let short = body_components("Kısa.", button());
        assert_eq!(short, vec![text("Kısa.")]);

        let heading = format!("{paragraph}\n\n**Başlık**\n\n{}", paragraph.repeat(4));
        let parts = body_components(&heading, button());
        assert!(!parts[0]["content"].as_str().unwrap().contains("Başlık"));
        let inside = parts[1]["items"][0]["components"].as_array().unwrap();
        assert!(
            inside[0]["content"]
                .as_str()
                .unwrap()
                .starts_with("**Başlık**")
        );
        assert_eq!(inside.len(), 1, "sığan gövdede düğme yok");

        let long = vec![paragraph.as_str(); 30].join("\n\n");
        let parts = body_components(&long, button());
        assert_eq!(parts[1]["items"][0]["components"][1]["type"], 1);
    }

    #[test]
    fn excerpt_cuts_at_paragraphs() {
        let text = "Birinci paragraf.\n\nİkinci paragraf biraz daha uzun.\n\nÜçüncü.";
        assert_eq!(excerpt(text, 40), "Birinci paragraf. …");
        assert_eq!(excerpt(text, 500), text);
        let dangling = "Giriş.\n\n**Ara başlık**\n\nUzun bir paragraf burada devam ediyor.";
        assert_eq!(excerpt(dangling, 30), "Giriş. …");
        assert_eq!(excerpt("çok uzun tek paragraf", 8).chars().count(), 8);
    }

    #[test]
    fn excerpt_keeps_a_cut_spoiler_hidden() {
        for text in ["||katil uşak çıktı|| son", "||katil\n\nuşak çıktı|| son"] {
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
            // Uzun yama notu: "Devamını oku" sayfaları.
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
