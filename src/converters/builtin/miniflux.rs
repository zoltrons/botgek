//! Miniflux public share pages (`{http|https}://{host}[/sub/folder]/share/{code}`).
//!
//! The page has no OpenGraph tags (Discord's preview is empty), so the article is read from the
//! `entry-content` section. A long article is shortened and "Read more" opens pages of 3500
//! characters; the buttons update the message in place (see [`toggle`]).

use crate::locale::Lang;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use super::components::{
    action_button, collapsible, link_button, row, section, separator, show_more, split_preview,
    text, thumbnail,
};
use super::pager::paginate;
use super::{Author, BuiltinPost, CustomCard, render::escape_markdown, unescape_html};
use crate::converters::parser::{ParsedPost, Platform};
use crate::utils::truncate_chars;

/// `id`s of the components updated in place (see `spotify::TRACK_LIST_COMPONENT_ID`).
const BODY_COMPONENT_ID: u64 = 7401;
const ROW_COMPONENT_ID: u64 = 7402;
/// `miniflux:{more|less|pN}:{code}:{base}` (see [`split_share_url`]); Discord limits `custom_id` to
/// 100 characters.
pub const CUSTOM_ID_PREFIX: &str = "miniflux:";
const CUSTOM_ID_LIMIT: usize = 100;

/// Characters per page opened with "Read more". A V2 message has a total text limit of 4000; 500
/// characters are reserved for title, source line and user note.
const PAGE_CHARS: usize = 3500;
/// An article up to this length is shown in full; a longer one is cut to it and gets "Read
/// more".
const PREVIEW_CHARS: usize = 1000;
/// The page's `datetime` has no timezone; it is in the Miniflux account's timezone.
/// `MINIFLUX_UTC_OFFSET` (`+03:00`, `-05:30`, `3`) sets the offset; the default is Turkish time
/// (UTC+3).
static PAGE_UTC_OFFSET_SECS: LazyLock<i64> = LazyLock::new(|| {
    let Ok(raw) = std::env::var("MINIFLUX_UTC_OFFSET") else {
        return DEFAULT_UTC_OFFSET_SECS;
    };
    parse_utc_offset(&raw).unwrap_or_else(|| {
        tracing::warn!("MINIFLUX_UTC_OFFSET={raw:?} is invalid; using +03:00");
        DEFAULT_UTC_OFFSET_SECS
    })
});
const DEFAULT_UTC_OFFSET_SECS: i64 = 3 * 3600;

/// `+03:00` / `-05:30` / `3` → seconds; anything beyond ±14 hours is rejected.
fn parse_utc_offset(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    let (sign, rest) = match raw.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, raw.strip_prefix('+').unwrap_or(raw)),
    };
    let (hours, minutes) = rest.split_once(':').unwrap_or((rest, "0"));
    let (hours, minutes) = (hours.parse::<i64>().ok()?, minutes.parse::<i64>().ok()?);
    (hours <= 14 && (0..60).contains(&minutes) && !rest.starts_with(['+', '-']))
        .then(|| sign * (hours * 3600 + minutes * 60))
}

static TITLE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h1 id="page-header-title"[^>]*>\s*<a href="([^"]*)"[^>]*>(.*?)</a>"#)
        .expect("valid Miniflux title regex")
});
static FEED_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<span class="entry-website">.*?<a href="[^"]*">(.*?)</a>"#)
        .expect("valid Miniflux source regex")
});
static AUTHOR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<span class="entry-author">\s*[–-]?\s*<em>(.*?)</em>"#)
        .expect("valid Miniflux author regex")
});
static CONTENT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<article class="entry-content[^"]*"[^>]*>(.*)</article>"#)
        .expect("valid Miniflux content regex")
});
static DATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<time datetime="(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}):(\d{2})""#)
        .expect("valid Miniflux date regex")
});
static IMAGE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<img\s[^>]*?src="(https://[^"]+)""#).expect("valid Miniflux image regex")
});
static TOKEN_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<!--.*?-->|<(/?)([A-Za-z][A-Za-z0-9]*)([^>]*)>")
        .expect("valid Miniflux tag token regex")
});
static ATTR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\b(href|src)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("valid Miniflux attribute regex")
});
static TAG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<[^>]*>").expect("valid Miniflux tag regex"));
static BLANK_LINES_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n{3,}").expect("valid Miniflux blank line regex"));

struct Article {
    title: String,
    url: String,
    feed: String,
    author: Option<String>,
    image: Option<String>,
    created_at: Option<i64>,
    text: String,
}

/// Share address → (base, code). The base is `host[:port][/sub/folder]` for https and starts with
/// `http://` for http, so the bare host names in old buttons stay valid. Same rule as the parser:
/// the host is `miniflux.{domain}.{tld}` or the path has a folder named `miniflux`.
fn split_share_url(raw: &str) -> Option<(String, String)> {
    let url = Url::parse(raw).ok()?;
    let (prefix, code) = url.path().rsplit_once("/share/")?;
    let hostname = url.host_str()?;
    let segments_ok = prefix.split('/').skip(1).all(|segment| {
        !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
    });
    let miniflux = (hostname.starts_with("miniflux.") && hostname.split('.').count() >= 3)
        || prefix
            .split('/')
            .any(|segment| segment.eq_ignore_ascii_case("miniflux"));
    let valid = matches!(url.scheme(), "http" | "https")
        && url.query().is_none()
        && url.fragment().is_none()
        && code.len() == 40
        && code.bytes().all(|b| b.is_ascii_hexdigit())
        && (prefix.is_empty() || prefix.starts_with('/'))
        && segments_ok
        && miniflux;
    let host = match url.port() {
        Some(port) => format!("{hostname}:{port}"),
        None => hostname.to_string(),
    };
    let base = match url.scheme() {
        "http" => format!("http://{host}{prefix}"),
        _ => format!("{host}{prefix}"),
    };
    valid.then(|| (base, code.to_string()))
}

/// Inverse of [`split_share_url`].
fn share_url(base: &str, code: &str) -> String {
    if base.starts_with("http://") {
        format!("{base}/share/{code}")
    } else {
        format!("https://{base}/share/{code}")
    }
}

pub async fn fetch(parsed: &ParsedPost, lang: Lang) -> Result<BuiltinPost, String> {
    let (host, code) = split_share_url(&parsed.original_url).ok_or("invalid Miniflux address")?;
    let article = fetch_article(&parsed.original_url).await?;

    let mut post = BuiltinPost::new(
        Platform::Miniflux,
        parsed.original_url.clone(),
        Author::new(article.feed.clone(), ""),
    );
    post.title = Some(article.title.clone());
    post.created_at = article.created_at;
    post.text = truncate_chars(&article.text, PREVIEW_CHARS);
    post.extra_label = Some("Miniflux".to_string());
    post.custom_card = Some(build_card(&article, &host, &code, lang));
    Ok(post)
}

async fn fetch_article(share_url: &str) -> Result<Article, String> {
    let (_, html) = super::safe_http::preview(share_url).await?;
    parse_article(&html).ok_or_else(|| format!("Miniflux article unreadable: {share_url}"))
}

/// `<time datetime="2026-10-30 11:37:32">` → Unix seconds.
fn page_timestamp(html: &str) -> Option<i64> {
    let caps = DATE_REGEX.captures(html)?;
    let n = |i: usize| caps[i].parse::<i64>().ok();
    let days = super::days_from_civil(n(1)?, n(2)?, n(3)?);
    Some(days * 86400 + n(4)? * 3600 + n(5)? * 60 + n(6)? - *PAGE_UTC_OFFSET_SECS)
}

fn parse_article(html: &str) -> Option<Article> {
    let title = TITLE_REGEX.captures(html)?;
    let url = Url::parse(&unescape_html(&title[1]))
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))?;
    let content = CONTENT_REGEX.captures(html)?.get(1)?.as_str();
    let text = html_to_text(content);
    let one_line = |raw: &str| {
        unescape_html(&TAG_REGEX.replace_all(raw, ""))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    Some(Article {
        title: one_line(&title[2]),
        url: super::preview::link_url(&url),
        feed: FEED_REGEX
            .captures(html)
            .map(|caps| one_line(&caps[1]))
            .filter(|feed| !feed.is_empty())
            .unwrap_or_else(|| "Miniflux".to_string()),
        author: AUTHOR_REGEX
            .captures(html)
            .map(|caps| one_line(&caps[1]))
            .filter(|author| !author.is_empty()),
        created_at: page_timestamp(html),
        image: IMAGE_REGEX
            .captures(content)
            .map(|caps| unescape_html(&caps[1])),
        text,
    })
}

/// Converts article HTML to Discord markdown: headings/bold/italics/code/links/lists are kept,
/// `blockquote` and embedded content (iframe, video, audio) become `>` quotes, and mention syntax
/// is neutralized.
fn html_to_text(raw: &str) -> String {
    let mut md = Markdown::default();
    let mut last = 0;
    for caps in TOKEN_REGEX.captures_iter(raw) {
        let whole = caps.get(0).expect("match");
        md.text(&raw[last..whole.start()]);
        last = whole.end();
        if let Some(tag) = caps.get(2) {
            md.tag(
                &tag.as_str().to_ascii_lowercase(),
                caps[1].is_empty(),
                &caps[3],
            );
        }
    }
    md.text(&raw[last..]);
    md.finish()
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    ATTR_REGEX.captures_iter(attrs).find_map(|caps| {
        caps[1].eq_ignore_ascii_case(name).then(|| {
            unescape_html(
                caps.get(2)
                    .or_else(|| caps.get(3))
                    .map_or("", |m| m.as_str()),
            )
        })
    })
}

/// Only http(s) addresses; characters that break Markdown are percent-encoded.
fn safe_link(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.as_str().len() <= 1500)
        .then(|| super::preview::link_url(&url))
}

#[derive(Default)]
struct Markdown {
    out: String,
    /// Outer buffers of the enclosing `blockquote`s.
    quotes: Vec<String>,
    skip: usize,
    pre: bool,
    code: bool,
    media_embedded: bool,
    /// `None`: bulleted list, `Some(n)`: numbered list (last number used).
    lists: Vec<Option<u32>>,
    /// Open links: (position of the `[`, address).
    links: Vec<(usize, Option<String>)>,
}

impl Markdown {
    fn line_start(&self) -> bool {
        self.out.is_empty() || self.out.ends_with('\n')
    }

    fn newline(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    /// Puts a blank line between the previous content and what follows.
    fn block(&mut self) {
        if self.out.is_empty() {
            return;
        }
        self.out.truncate(self.out.trim_end_matches(' ').len());
        while !self.out.ends_with("\n\n") {
            self.out.push('\n');
        }
    }

    fn text(&mut self, raw: &str) {
        if self.skip > 0 || raw.is_empty() {
            return;
        }
        let decoded = unescape_html(raw).replace('<', "‹");
        if self.pre {
            self.out.push_str(&decoded.replace("```", "`\u{200b}``"));
            return;
        }
        let joined = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
        let leading = decoded.starts_with(char::is_whitespace);
        if joined.is_empty() {
            if leading && !self.line_start() && !self.out.ends_with(' ') {
                self.out.push(' ');
            }
            return;
        }
        if self.line_start() {
            // A line-start `#`, `-` or `1.` must not create a heading/list on the card.
            let numbered = joined
                .split_once(". ")
                .is_some_and(|(n, _)| n.parse::<u8>().is_ok());
            if !self.code && (joined.starts_with(['#', '-']) || numbered) {
                self.out.push('\\');
            }
        } else if leading && !self.out.ends_with(' ') {
            self.out.push(' ');
        }
        if self.code {
            self.out.push_str(&joined.replace('`', "ʼ"));
        } else {
            self.out.push_str(&escape_markdown(&joined));
        }
        if decoded.ends_with(char::is_whitespace) {
            self.out.push(' ');
        }
    }

    fn embed(&mut self, src: &str) {
        let Some(link) = safe_link(src) else { return };
        let host = Url::parse(&link)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_else(|| "link".into());
        if self.quotes.is_empty() {
            self.block();
            self.out.push_str(&format!("> [{host}]({link})\n\n"));
        } else {
            self.newline();
            self.out.push_str(&format!("[{host}]({link})\n"));
        }
    }

    fn open_quote(&mut self) {
        self.block();
        self.quotes.push(std::mem::take(&mut self.out));
    }

    fn close_quote(&mut self) {
        let Some(parent) = self.quotes.pop() else {
            return;
        };
        let inner = std::mem::replace(&mut self.out, parent);
        let inner = inner.trim();
        if inner.is_empty() {
            return;
        }
        self.block();
        if self.quotes.is_empty() {
            for line in inner.lines() {
                // A blank quote line must not split the quote in Discord (a lone `>` is not a
                // quote).
                let line = if line.is_empty() { "\u{200b}" } else { line };
                self.out.push_str(&format!("> {line}\n"));
            }
        } else {
            // Discord shows no nested quotes; they are flattened into the outer one.
            self.out.push_str(inner);
        }
        self.out.push_str("\n\n");
    }

    fn tag(&mut self, name: &str, opening: bool, attrs: &str) {
        if matches!(
            name,
            "script" | "style" | "svg" | "noscript" | "head" | "template"
        ) {
            self.skip = if opening {
                self.skip + 1
            } else {
                self.skip.saturating_sub(1)
            };
            return;
        }
        if self.skip > 0 {
            return;
        }
        match (name, opening) {
            ("br", _) => self.out.push('\n'),
            ("hr", _) => {
                self.block();
                self.out.push_str("──────\n\n");
            }
            ("blockquote", true) => self.open_quote(),
            ("blockquote", false) => self.close_quote(),
            ("iframe" | "embed", true) => {
                if let Some(src) = attr(attrs, "src") {
                    self.embed(&src);
                }
            }
            ("video" | "audio", true) => {
                self.media_embedded = attr(attrs, "src").inspect(|src| self.embed(src)).is_some();
            }
            ("source", true) if !self.media_embedded => {
                if let Some(src) = attr(attrs, "src") {
                    self.embed(&src);
                    self.media_embedded = true;
                }
            }
            ("pre", true) => {
                self.block();
                self.out.push_str("```\n");
                self.pre = true;
            }
            ("pre", false) => {
                self.pre = false;
                self.out.truncate(self.out.trim_end().len());
                self.out.push_str("\n```\n\n");
            }
            ("code", _) if !self.pre => {
                self.code = opening;
                self.out.push('`');
            }
            ("strong" | "b", _) => self.out.push_str("**"),
            ("em" | "i", _) => self.out.push('*'),
            ("s" | "del" | "strike", _) => self.out.push_str("~~"),
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => {
                self.block();
                self.out.push_str("**");
            }
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => self.out.push_str("**\n\n"),
            ("figcaption", true) => {
                self.block();
                self.out.push('*');
            }
            ("figcaption", false) => self.out.push_str("*\n\n"),
            ("ul" | "ol", true) => {
                if self.lists.is_empty() {
                    self.block();
                } else {
                    self.newline();
                }
                self.lists.push((name == "ol").then_some(0));
            }
            ("ul" | "ol", false) => {
                self.lists.pop();
                if self.lists.is_empty() {
                    self.block();
                } else {
                    self.newline();
                }
            }
            ("li", true) => {
                self.newline();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{n}. ")
                    }
                    _ => "• ".to_string(),
                };
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                self.out.push_str(&format!("{indent}{marker}"));
            }
            ("li", false) => self.newline(),
            ("a", true) => {
                let href = attr(attrs, "href").and_then(|href| safe_link(&href));
                if href.is_some() {
                    self.out.push('[');
                }
                self.links.push((self.out.len().saturating_sub(1), href));
            }
            ("a", false) => {
                if let Some((start, Some(href))) = self.links.pop() {
                    let label = self.out[start + 1..].trim();
                    if label.is_empty() {
                        self.out.truncate(start);
                    } else if label.starts_with("http") {
                        // Discord shows a masked link whose label is an address as escaped raw
                        // text.
                        self.out.truncate(start);
                        self.out.push_str(&href);
                    } else {
                        self.out.push_str(&format!("]({href})"));
                    }
                }
            }
            ("td" | "th", false) => self.out.push_str(" · "),
            ("tr", false) => {
                let trimmed = self.out.trim_end_matches([' ', '·']).len();
                self.out.truncate(trimmed);
                self.block();
            }
            (
                "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "aside"
                | "figure" | "table" | "details" | "summary" | "dl" | "dt" | "dd" | "address"
                | "form" | "fieldset" | "thead" | "tbody" | "tr",
                _,
            ) => self.block(),
            _ => {}
        }
    }

    fn finish(mut self) -> String {
        while !self.quotes.is_empty() {
            self.close_quote();
        }
        let lines: Vec<&str> = self.out.lines().map(str::trim_end).collect();
        BLANK_LINES_REGEX
            .replace_all(&lines.join("\n"), "\n\n")
            .trim()
            .to_string()
    }
}

/// `id`: a component updated in place.
fn with_id(mut component: Value, id: u64) -> Value {
    component["id"] = json!(id);
    component
}

/// Display state of the card.
#[derive(Clone, Copy)]
enum View {
    Collapsed,
    /// 0-based page.
    Page(usize),
}

fn nav_button(label: &str, action: &str, code: &str, host: &str, disabled: bool) -> Value {
    action_button(
        label,
        format!("{CUSTOM_ID_PREFIX}{action}:{code}:{host}"),
        disabled,
    )
}

/// Body component and button row. An article up to `PREVIEW_CHARS` is shown in full with only the
/// link button; a longer one is shortened first and "Read more" opens pages of 3500 characters.
fn body_components(
    article: &Article,
    host: &str,
    code: &str,
    view: View,
    lang: Lang,
) -> (Value, Value) {
    body_page(article, host, code, view, lang, PAGE_CHARS)
}

fn body_page(
    article: &Article,
    host: &str,
    code: &str,
    view: View,
    lang: Lang,
    limit: usize,
) -> (Value, Value) {
    let pages = paginate(&article.text, limit);
    // With a very long host name the `custom_id` exceeds 100 characters; the first page is shown
    // without a button.
    let fits = format!("{CUSTOM_ID_PREFIX}p999:{code}:{host}").len() <= CUSTOM_ID_LIMIT;
    let expandable = article.text.chars().count() > PREVIEW_CHARS && fits;
    let mut buttons = Vec::new();
    let body = match view {
        _ if !expandable => pages[0].clone(),
        View::Collapsed => {
            buttons.push(nav_button(
                lang.pick("Devamını oku", "Read more"),
                "p0",
                code,
                host,
                false,
            ));
            truncate_chars(&article.text, PREVIEW_CHARS.min(limit))
        }
        View::Page(page) => {
            let page = page.min(pages.len() - 1);
            if pages.len() > 1 {
                let go = |to: usize| format!("p{to}");
                buttons.push(nav_button(
                    "◀",
                    &go(page.saturating_sub(1)),
                    code,
                    host,
                    page == 0,
                ));
                let mut indicator = nav_button(
                    &format!("{}/{}", page + 1, pages.len()),
                    "noop",
                    code,
                    host,
                    true,
                );
                indicator["custom_id"] = json!(format!("{CUSTOM_ID_PREFIX}noop"));
                buttons.push(indicator);
                buttons.push(nav_button(
                    "▶",
                    &go(page + 1),
                    code,
                    host,
                    page + 1 >= pages.len(),
                ));
            }
            buttons.push(nav_button(
                lang.pick("Daralt", "Collapse"),
                "less",
                code,
                host,
                false,
            ));
            pages[page].clone()
        }
    };
    buttons.push(link_button(
        lang.pick("Makaleyi aç", "Open article"),
        &share_url(host, code),
        None,
    ));
    (
        with_id(text(body), BODY_COMPONENT_ID),
        with_id(row(buttons), ROW_COMPONENT_ID),
    )
}

fn build_card(article: &Article, host: &str, code: &str, lang: Lang) -> CustomCard {
    let mut header = format!(
        "### [{}]({})\n-# {}",
        escape_markdown(&article.title),
        article.url,
        escape_markdown(&article.feed)
    );
    if let Some(author) = &article.author {
        header.push_str(&format!(" · {}", escape_markdown(author)));
    }
    if let Some(ts) = article.created_at {
        header.push_str(&format!(" · <t:{ts}:R>"));
    }
    let words = article.text.split_whitespace().count();
    if words >= 200 {
        let minutes = words.div_ceil(200);
        header.push_str(&lang.pick(
            format!(" · ~{minutes} dk okuma"),
            format!(" · ~{minutes} min read"),
        ));
    }
    let head = match &article.image {
        Some(image) => section(vec![text(header)], thumbnail(image, &article.title)),
        None => text(header),
    };

    let mut components = vec![head, separator(true, 1)];
    // The rest of an article that fits on one page sits in a collapsed section; no page buttons
    // needed.
    if article.text.chars().count() <= PAGE_CHARS {
        let open = row(vec![link_button(
            lang.pick("Makaleyi aç", "Open article"),
            &share_url(host, code),
            None,
        )]);
        match split_preview(&article.text, PREVIEW_CHARS) {
            Some((first, rest)) => {
                components.extend([text(first), collapsible(show_more(lang), vec![text(rest)])]);
            }
            None => components.push(text(article.text.as_str())),
        }
        components.push(open);
    } else {
        let (body, row) = body_components(article, host, code, View::Collapsed, lang);
        components.extend([body, row]);
    }
    CustomCard {
        embed: None,
        buttons: Vec::new(),
        components,
        accent_color: None,
        video_components: None,
    }
}

/// Click on "Read more" / a page / "Collapse": `components` are the message's current components;
/// only the body text and button row change. On a spoiler card the text stays a spoiler.
pub async fn toggle(custom_id: &str, components: &mut Value, lang: Lang) -> Result<(), String> {
    let mut parts = custom_id
        .strip_prefix(CUSTOM_ID_PREFIX)
        .ok_or("invalid id")?
        .splitn(3, ':');
    let (action, code, host) = (parts.next(), parts.next(), parts.next());
    let (Some(action), Some(code), Some(host)) = (action, code, host) else {
        return Err("invalid Miniflux id".into());
    };
    let view = match action {
        "less" => View::Collapsed,
        "more" => View::Page(0), // button in old messages
        _ => View::Page(
            action
                .strip_prefix('p')
                .and_then(|n| n.parse().ok())
                .filter(|n| *n < 1000)
                .ok_or("invalid page")?,
        ),
    };
    let url = share_url(host, code);
    // Validation of the id: base and code must survive a round trip through the address parser.
    if split_share_url(&url) != Some((host.to_string(), code.to_string())) {
        return Err("invalid Miniflux address".into());
    }
    let mut article = fetch_article(&url).await?;
    let (budget, hidden) = super::v2::page_budget(components, BODY_COMPONENT_ID)?;
    if hidden {
        article.text = article.text.replace("||", "|\u{200b}|");
    }
    let (body, row) = body_page(&article, host, code, view, lang, PAGE_CHARS.min(budget));
    if replace_by_id(components, &body, Some(&row)) {
        Ok(())
    } else {
        Err("article body not found in the message".into())
    }
}

fn replace_by_id(tree: &mut Value, body: &Value, row: Option<&Value>) -> bool {
    match tree {
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |found, item| replace_by_id(item, body, row) | found),
        Value::Object(object) => match object.get("id").and_then(Value::as_u64) {
            Some(BODY_COMPONENT_ID) => {
                let spoiler = object
                    .get("content")
                    .and_then(Value::as_str)
                    .is_some_and(|content| content.starts_with("||"));
                let mut body = body.clone();
                if spoiler && let Some(content) = body["content"].as_str() {
                    body["content"] = json!(format!("||{}||", content.replace("||", "|\u{200b}|")));
                }
                *tree = body;
                true
            }
            Some(ROW_COMPONENT_ID) => {
                if let Some(row) = row {
                    *tree = row.clone();
                }
                false
            }
            _ => object.values_mut().fold(false, |found, child| {
                replace_by_id(child, body, row) | found
            }),
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "5bf90f5776eaa9139d02f9a9a5d964d20a472f59";

    fn page(content: &str) -> String {
        format!(
            r#"<section class="entry"><header class="entry-header">
<h1 id="page-header-title" dir="auto" ><a href="https://t24.com.tr/x,1" rel="noopener">Komşuda &#39;alarm&#39; * var</a></h1>
<div class="entry-meta"><span class="entry-website"><img src="/feed-icon/a" alt="x"><a href="https://t24.com.tr/son-dakika">Son Dakika</a></span>
<span class="entry-author">
                – <em>RSS-Bridge</em>
            </span></div></header></section>
<main id="main"><article class="entry-content gesture-nav-" dir="auto" >{content}</article></main>"#
        )
    }

    #[test]
    fn page_time_is_read_in_the_account_time_zone() {
        // Default UTC+3: 11:37 local time is 08:37 UTC.
        let html = r#"<time datetime="2026-10-30 11:37:32" title="x">"#;
        assert_eq!(page_timestamp(html), Some(1_793_349_452));
    }

    #[test]
    fn utc_offsets_are_parsed() {
        assert_eq!(parse_utc_offset("+03:00"), Some(3 * 3600));
        assert_eq!(parse_utc_offset(" 3 "), Some(3 * 3600));
        assert_eq!(parse_utc_offset("-05:30"), Some(-(5 * 3600 + 30 * 60)));
        assert_eq!(parse_utc_offset("0"), Some(0));
        for bad in ["", "abc", "+15", "3:60", "3:-5", "--3", "+-3"] {
            assert_eq!(parse_utc_offset(bad), None, "{bad}");
        }
    }

    #[test]
    fn article_is_parsed_from_share_page() {
        let article = parse_article(&page(
            r#"<img src="https://cdn.example/a.webp" alt="x"><p><strong>T24</strong></p><p>Bir &amp; iki</p><p># başlık &lt;@1&gt;</p><ul><li>bir</li><li>iki</li></ul>"#,
        ))
        .unwrap();
        assert_eq!(article.title, "Komşuda 'alarm' * var");
        assert_eq!(article.feed, "Son Dakika");
        assert_eq!(article.author.as_deref(), Some("RSS-Bridge"));
        assert_eq!(article.image.as_deref(), Some("https://cdn.example/a.webp"));
        assert_eq!(article.url, "https://t24.com.tr/x,1");
        assert_eq!(
            article.text,
            "**T24**\n\nBir & iki\n\n\\# başlık ‹@1\\>\n\n• bir\n• iki"
        );
        assert!(parse_article("<html>boş</html>").is_none());
    }

    #[test]
    fn long_text_collapses_then_pages_in_place() {
        let long = "words ".repeat(1300); // 9100 characters
        let article = parse_article(&page(&format!("<p>{long}</p>"))).unwrap();
        let host = "miniflux.turta.us";
        let card = build_card(&article, host, CODE, Lang::Tr);
        assert!(
            card.components[0]["content"]
                .as_str()
                .unwrap()
                .contains("~7 dk okuma")
        );
        let mut tree = json!(card.components);

        let button = &card.components[3]["components"][0];
        assert_eq!(button["label"], "Devamını oku");
        let id = button["custom_id"].as_str().unwrap();
        assert_eq!(id, format!("miniflux:p0:{CODE}:{host}"));
        assert!(id.len() <= CUSTOM_ID_LIMIT);
        let collapsed = card.components[2]["content"].as_str().unwrap();
        assert!(collapsed.chars().count() <= PREVIEW_CHARS);

        let (body, row) = body_components(&article, host, CODE, View::Page(1), Lang::Tr);
        assert!(replace_by_id(&mut tree, &body, Some(&row)));
        let pager = &tree[3]["components"];
        assert_eq!(pager[1]["label"], "2/3");
        assert_eq!(pager[0]["disabled"], false);
        assert_eq!(pager[2]["disabled"], false);
        assert_eq!(pager[3]["label"], "Daralt");
        let page = tree[2]["content"].as_str().unwrap().chars().count();
        assert!(page > PREVIEW_CHARS && page <= PAGE_CHARS);
        // Anything past the last page is clamped to the last page.
        let (_, last) = body_components(&article, host, CODE, View::Page(99), Lang::Tr);
        assert_eq!(last["components"][1]["label"], "3/3");
        assert_eq!(last["components"][2]["disabled"], true);
    }

    #[test]
    fn english_buttons_replace_the_turkish_ones_of_an_old_card() {
        let long = "words ".repeat(1300);
        let article = parse_article(&page(&format!("<p>{long}</p>"))).unwrap();
        let host = "miniflux.example.com";
        let mut tree = json!(build_card(&article, host, CODE, Lang::Tr).components);
        for (view, label) in [(View::Page(0), "Collapse"), (View::Collapsed, "Read more")] {
            let (body, row) = body_components(&article, host, CODE, view, Lang::En);
            assert!(replace_by_id(&mut tree, &body, Some(&row)));
            let buttons = tree[3].to_string();
            assert!(buttons.contains(label), "{buttons}");
            assert!(buttons.contains("Open article"), "{buttons}");
            for turkish in ["Devamını", "Daralt", "Makale"] {
                assert!(!buttons.contains(turkish), "{turkish}: {buttons}");
            }
        }
    }

    #[test]
    fn one_page_article_hides_its_rest_in_a_collapsible() {
        let text = "words ".repeat(400); // 2800 characters: fits on one page
        let article = parse_article(&page(&format!("<p>{text}</p>"))).unwrap();
        let card = build_card(&article, "miniflux.example.com", CODE, Lang::Tr);
        let first = card.components[2]["content"].as_str().unwrap();
        assert!(first.chars().count() <= PREVIEW_CHARS);
        let more = &card.components[3];
        assert_eq!(more["type"], super::super::components::COLLAPSIBLE);
        let rest = more["items"][0]["components"][0]["content"]
            .as_str()
            .unwrap();
        assert_eq!(
            first.chars().count() + rest.chars().count() + 1,
            article.text.chars().count()
        );
        // No page button, only the article link.
        let buttons = card.components[4]["components"].as_array().unwrap();
        assert_eq!(buttons.len(), 1);
        assert_eq!(buttons[0]["label"], "Makaleyi aç");
    }

    #[test]
    fn expanded_text_within_one_page_has_no_arrows() {
        let text = "words ".repeat(200); // 1400 characters: more than 1000, fits on one page
        let article = parse_article(&page(&format!("<p>{text}</p>"))).unwrap();
        let (body, row) = body_components(
            &article,
            "miniflux.example.com",
            CODE,
            View::Page(0),
            Lang::Tr,
        );
        assert_eq!(body["content"], article.text);
        let labels: Vec<_> = row["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["label"].clone())
            .collect();
        assert_eq!(labels, ["Daralt", "Makaleyi aç"]);
    }

    #[test]
    fn note_and_header_reduce_page_size_without_losing_text() {
        let article = parse_article(&page(&format!("<p>{}</p>", "a".repeat(5000)))).unwrap();
        let mut tree = json!([
            text("n".repeat(800)),
            super::super::components::container(
                None,
                vec![
                    text("h".repeat(150)),
                    with_id(text("old"), BODY_COMPONENT_ID)
                ]
            )
        ]);
        let (budget, hidden) = super::super::v2::page_budget(&mut tree, BODY_COMPONENT_ID).unwrap();
        assert_eq!(budget, 3050);
        assert!(!hidden);
        let part = |n| {
            body_page(
                &article,
                "example.org",
                CODE,
                View::Page(n),
                Lang::Tr,
                budget,
            )
            .0["content"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(part(0).len(), 3050);
        assert_eq!(part(0) + &part(1), article.text);
    }

    #[test]
    fn pages_split_on_paragraph_boundaries() {
        let text = format!("{}\n\n{}", "a ".repeat(600).trim(), "b ".repeat(600).trim());
        let pages = paginate(&text, 1500);
        assert_eq!(pages.len(), 2);
        assert!(pages[0].starts_with('a') && !pages[0].contains('b'));
        assert!(pages[1].starts_with('b'));
    }

    #[test]
    fn short_text_is_shown_in_full_and_spoiler_is_kept() {
        let text = "bir ".repeat(240); // 960 characters: below the page limit
        let article = parse_article(&page(&format!("<p>{text}</p>"))).unwrap();
        let (body, row) = body_components(
            &article,
            "miniflux.example.com",
            CODE,
            View::Collapsed,
            Lang::Tr,
        );
        assert_eq!(body["content"], article.text);
        assert_eq!(row["components"].as_array().unwrap().len(), 1);

        let mut tree = json!([{ "type": 10, "id": BODY_COMPONENT_ID, "content": "||eski||" }]);
        assert!(replace_by_id(&mut tree, &body, None));
        assert_eq!(tree[0]["content"], format!("||{}||", article.text));
    }

    #[test]
    fn html_becomes_discord_markdown() {
        let text = html_to_text(
            r#"<h3>Başlık</h3><p>Bir <a href="https://e.com/a(1)">bağlantı</a>, <em>italik</em> ve <code>kod</code>.</p>
<blockquote><p>Alıntı satırı</p><p>İkinci <b>satır</b></p></blockquote>
<iframe src="https://www.youtube.com/embed/x"></iframe>
<ol><li>bir</li><li>iki</li></ol><pre>a  b
c</pre><script>x()</script><p><a href="javascript:x()">tehlikeli</a></p>"#,
        );
        assert_eq!(
            text,
            "**Başlık**\n\nBir [bağlantı](https://e.com/a%281%29), *italik* ve `kod`.\n\n\
> Alıntı satırı\n> \u{200b}\n> İkinci **satır**\n\n> [www.youtube.com](https://www.youtube.com/embed/x)\n\n\
1. bir\n2. iki\n\n```\na  b\nc\n```\n\ntehlikeli"
        );
    }

    #[test]
    fn url_label_link_becomes_bare_url() {
        assert_eq!(
            html_to_text(r#"<p>Kaynak: <a href="https://a.com/x_y">https://a.com/x_y</a></p>"#),
            "Kaynak: https://a.com/x_y"
        );
    }

    #[test]
    fn share_url_validation() {
        let ok = format!("https://miniflux.example.com:8443/share/{CODE}");
        assert_eq!(
            split_share_url(&ok),
            Some(("miniflux.example.com:8443".into(), CODE.into()))
        );
        for (url, base) in [
            (
                format!("http://miniflux.example.com/share/{CODE}"),
                "http://miniflux.example.com",
            ),
            (
                format!("https://site.com/apps/miniflux/share/{CODE}"),
                "site.com/apps/miniflux",
            ),
            (
                format!("http://site.com/miniflux/share/{CODE}"),
                "http://site.com/miniflux",
            ),
        ] {
            let split = split_share_url(&url);
            assert_eq!(split, Some((base.to_string(), CODE.to_string())), "{url}");
            assert_eq!(share_url(base, CODE), url);
        }
        // An old button's id with a bare host name resolves to the same address.
        assert_eq!(
            share_url("miniflux.example.com", CODE),
            format!("https://miniflux.example.com/share/{CODE}")
        );
        for bad in [
            format!("https://site.com/feeds/share/{CODE}"),
            format!("https://miniflux.example.com/share/{CODE}?x=1"),
            format!("ftp://miniflux.example.com/share/{CODE}"),
        ] {
            assert_eq!(split_share_url(&bad), None, "{bad}");
        }
        assert_eq!(
            split_share_url("https://miniflux.example.com/share/zz"),
            None
        );
        assert_eq!(
            split_share_url(&format!("https://miniflux.site/share/{CODE}")),
            None
        );
    }
}
