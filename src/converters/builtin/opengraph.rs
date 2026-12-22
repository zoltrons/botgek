//! OpenGraph / twitter meta tag parser.
//!
//! Reads the `og:` / `twitter:` meta tags of an HTML page for platforms without a native API or
//! with missing data (display name, date, canonical link). The native Instagram engine
//! ([`super::instagram`]) uses it next to the SSR embed page.

use super::unescape_html;

/// Returns the `<head>...</head>` part of the HTML, or the whole text without `</head>`. Skips fake
/// `</head>` text inside `<!-- ... -->` comments and `<script>...</script>` blocks.
fn head_slice(html: &str) -> &str {
    let bytes = html.as_bytes();
    let mut pos = 0;
    while let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
        let start = pos + rel;
        let rest = &bytes[start + 1..];
        if rest.starts_with(b"!--") {
            // Skip the HTML comment up to `-->`.
            let mut c = start + 4;
            let mut closed = false;
            while let Some(crel) = memchr::memchr(b'-', &bytes[c..]) {
                let cstart = c + crel;
                if bytes[cstart..].starts_with(b"-->") {
                    pos = cstart + 3;
                    closed = true;
                    break;
                }
                c = cstart + 1;
            }
            if !closed {
                return html;
            }
            continue;
        }
        if rest.len() >= 7
            && rest[..6].eq_ignore_ascii_case(b"script")
            && (rest[6] == b'>' || rest[6].is_ascii_whitespace())
        {
            // Skip to the end of `</script>`.
            let mut s = start + 7;
            let mut closed = false;
            while let Some(srel) = memchr::memchr(b'<', &bytes[s..]) {
                let sstart = s + srel;
                let srest = &bytes[sstart + 1..];
                if srest.len() >= 8
                    && srest[0] == b'/'
                    && srest[1..7].eq_ignore_ascii_case(b"script")
                    && (srest[7] == b'>' || srest[7].is_ascii_whitespace())
                {
                    pos = sstart + 8;
                    closed = true;
                    break;
                }
                s = sstart + 1;
            }
            if !closed {
                return html;
            }
            continue;
        }
        if rest.len() >= 6
            && rest[0] == b'/'
            && rest[1..5].eq_ignore_ascii_case(b"head")
            && (rest[5] == b'>' || rest[5].is_ascii_whitespace())
        {
            return &html[..start];
        }
        pos = start + 1;
    }
    html
}

/// Yields `<meta ...>` tags in one pass with `memchr`, ignoring `>` and `<` inside quotes and
/// keeping a broken (unclosed) quote from swallowing the next tag.
pub(super) struct MetaTagIter<'a> {
    html: &'a str,
    pos: usize,
}

pub(super) fn iter_meta_tags(html: &str) -> MetaTagIter<'_> {
    MetaTagIter {
        html: head_slice(html),
        pos: 0,
    }
}

/// Position of the closing quote `q` in `slice` if it comes before the next `<meta` tag.
fn find_closing_quote(slice: &[u8], q: u8) -> Option<usize> {
    let close = memchr::memchr(q, slice)?;
    // If another `<meta` (or a `<` on a new line) starts before the closing quote, the quote is
    // broken.
    let mut p = 0;
    while let Some(rel) = memchr::memchr(b'<', &slice[p..close]) {
        let lt = p + rel;
        let after = &slice[lt + 1..close];
        if after.len() >= 5
            && after[..4].eq_ignore_ascii_case(b"meta")
            && after[4].is_ascii_whitespace()
        {
            return None;
        }
        p = lt + 1;
    }
    Some(close)
}

impl<'a> Iterator for MetaTagIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.html.as_bytes();
        while let Some(rel) = memchr::memchr(b'<', &bytes[self.pos..]) {
            let start = self.pos + rel;
            self.pos = start + 1;
            let after = &bytes[start + 1..];
            if after.len() < 5
                || !after[..4].eq_ignore_ascii_case(b"meta")
                || !after[4].is_ascii_whitespace()
            {
                continue;
            }
            let mut i = start + 6;
            let mut end = None;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'"' || b == b'\'' {
                    // `<` and `>` inside a closed quote belong to the value; an unclosed (broken)
                    // quote is a plain character and does not swallow the next tag.
                    if let Some(close) = find_closing_quote(&bytes[i + 1..], b) {
                        i += close + 2;
                        continue;
                    }
                } else if b == b'>' {
                    end = Some(i + 1);
                    break;
                }
                i += 1;
            }
            if let Some(tag_end) = end {
                self.pos = tag_end;
                return Some(&self.html[start..tag_end]);
            }
        }
        None
    }
}

#[inline]
fn is_attr_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'.' | b'-')
}

/// Returns a tag's `property`/`name` key and raw `content` value without allocating.
fn meta_key_and_content(tag: &str) -> (Option<&str>, Option<&str>) {
    let bytes = tag.as_bytes();
    // Start after `<meta`, exclude the final `>`.
    let end = bytes.len().saturating_sub(1);
    let mut i = 5.min(end);
    let mut key: Option<&str> = None;
    let mut content: Option<&str> = None;

    while i < end {
        while i < end && !is_attr_name_byte(bytes[i]) {
            i += 1;
        }
        let name_start = i;
        while i < end && is_attr_name_byte(bytes[i]) {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < end && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= end {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            let vstart = i;
            if let Some(rel) = memchr::memchr(q, &bytes[i..end]) {
                i += rel + 1;
                &tag[vstart..vstart + rel]
            } else {
                // Unmatched quote: read to the next space/end of the tag.
                while i < end && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                &tag[vstart..i]
            }
        } else {
            let vstart = i;
            while i < end
                && !bytes[i].is_ascii_whitespace()
                && !matches!(bytes[i], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
            {
                i += 1;
            }
            &tag[vstart..i]
        };

        if (name.eq_ignore_ascii_case("property") || name.eq_ignore_ascii_case("name"))
            && key.is_none()
            && !value.is_empty()
        {
            key = Some(value);
        } else if name.eq_ignore_ascii_case("content") && content.is_none() {
            content = Some(value);
        }
        if key.is_some() && content.is_some() {
            break;
        }
    }
    (key, content)
}

fn find_title(html: &str) -> Option<&str> {
    let head = head_slice(html);
    let bytes = head.as_bytes();
    let mut pos = 0;
    while let Some(rel) = memchr::memchr(b'<', &bytes[pos..]) {
        let start = pos + rel;
        let rest = &bytes[start + 1..];
        if rest.len() >= 6
            && rest[..5].eq_ignore_ascii_case(b"title")
            && (rest[5] == b'>' || rest[5].is_ascii_whitespace())
        {
            let open_end = start + 1 + memchr::memchr(b'>', rest)?;
            let body_start = open_end + 1;
            let mut close_pos = body_start;
            while let Some(crel) = memchr::memchr(b'<', &bytes[close_pos..]) {
                let cstart = close_pos + crel;
                let crest = &bytes[cstart + 1..];
                if crest.len() >= 7
                    && crest[0] == b'/'
                    && crest[1..6].eq_ignore_ascii_case(b"title")
                    && (crest[6] == b'>' || crest[6].is_ascii_whitespace())
                {
                    return Some(&head[body_start..cstart]);
                }
                close_pos = cstart + 1;
            }
            return None;
        }
        pos = start + 1;
    }
    None
}

/// OpenGraph data extracted from a page.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct OpenGraph {
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub video: Option<String>,
    pub site_name: Option<String>,
    /// `og:url`: canonical link of the post (contains the username on Instagram).
    pub url: Option<String>,
}

/// Parses the `og:*` and `twitter:*` meta tags in the HTML.
pub fn parse_open_graph(html: &str) -> OpenGraph {
    let mut graph = OpenGraph::default();

    for tag in iter_meta_tags(html) {
        let (Some(key), Some(raw_content)) = meta_key_and_content(tag) else {
            continue;
        };
        let slot: &mut Option<String> = if key.eq_ignore_ascii_case("og:title") {
            &mut graph.title
        } else if key.eq_ignore_ascii_case("twitter:title") {
            if graph.title.is_some() {
                continue;
            }
            &mut graph.title
        } else if key.eq_ignore_ascii_case("og:description") {
            &mut graph.description
        } else if key.eq_ignore_ascii_case("twitter:description") {
            if graph.description.is_some() {
                continue;
            }
            &mut graph.description
        } else if key.eq_ignore_ascii_case("og:image")
            || key.eq_ignore_ascii_case("og:image:secure_url")
            || key.eq_ignore_ascii_case("og:image:url")
        {
            &mut graph.image
        } else if key.eq_ignore_ascii_case("twitter:image") {
            if graph.image.is_some() {
                continue;
            }
            &mut graph.image
        } else if key.eq_ignore_ascii_case("og:video")
            || key.eq_ignore_ascii_case("og:video:secure_url")
            || key.eq_ignore_ascii_case("og:video:url")
            || key.eq_ignore_ascii_case("twitter:player:stream")
        {
            &mut graph.video
        } else if key.eq_ignore_ascii_case("og:site_name") {
            &mut graph.site_name
        } else if key.eq_ignore_ascii_case("og:url") {
            &mut graph.url
        } else {
            continue;
        };

        let content = unescape_html(raw_content);
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            *slot = Some(trimmed.to_string());
        }
    }

    // Without og:title the <title> tag is used.
    if graph.title.is_none()
        && let Some(raw_title) = find_title(html)
    {
        let title = unescape_html(raw_title);
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            graph.title = Some(trimmed.to_string());
        }
    }

    graph
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_graph_tags_are_parsed() {
        let html = r#"<!DOCTYPE html><html><head>
            <title>Fallback title</title>
            <meta property="og:site_name" content="Instagram">
            <meta property="og:title" content="User on Instagram: &quot;Hello world&quot;">
            <meta property="og:description" content="1,234 likes, 56 comments - user on January 1">
            <meta property="og:image" content="https://scontent.cdninstagram.com/photo.jpg">
            <meta property="og:url" content="https://www.instagram.com/user/p/abc/">
            <meta name="twitter:card" content="summary_large_image">
        </head><body></body></html>"#;

        let graph = parse_open_graph(html);
        assert_eq!(graph.site_name.as_deref(), Some("Instagram"));
        assert_eq!(
            graph.title.as_deref(),
            Some("User on Instagram: \"Hello world\"")
        );
        assert_eq!(
            graph.description.as_deref(),
            Some("1,234 likes, 56 comments - user on January 1")
        );
        assert_eq!(
            graph.image.as_deref(),
            Some("https://scontent.cdninstagram.com/photo.jpg")
        );
        assert_eq!(
            graph.url.as_deref(),
            Some("https://www.instagram.com/user/p/abc/")
        );
        assert!(graph.video.is_none());
    }

    #[test]
    fn title_is_used_when_open_graph_title_is_missing() {
        let html = "<html><head><title>  Title only  </title></head></html>";
        let graph = parse_open_graph(html);
        assert_eq!(graph.title.as_deref(), Some("Title only"));
        assert!(graph.image.is_none());
    }

    #[test]
    fn quote_characters_inside_values_do_not_end_the_value() {
        let html = r#"<meta property="og:title" content="Don't stop">
            <meta property='og:description' content='Say "hi" > bye'>
            <meta name=og:site_name content=Sample>"#;
        let graph = parse_open_graph(html);
        assert_eq!(graph.title.as_deref(), Some("Don't stop"));
        assert_eq!(graph.description.as_deref(), Some("Say \"hi\" > bye"));
        assert_eq!(graph.site_name.as_deref(), Some("Sample"));
    }

    #[test]
    fn prefixed_or_embedded_attribute_names_are_not_matched() {
        let html = r#"<meta data-content="fake" property="og:title" content="Real">
            <meta data-property="og:image" content="https://evil.example/a.jpg">
            <meta content="x name='og:description'" property="og:site_name">"#;
        let graph = parse_open_graph(html);
        assert_eq!(graph.title.as_deref(), Some("Real"));
        assert!(graph.image.is_none());
        assert!(graph.description.is_none());
        assert_eq!(graph.site_name.as_deref(), Some("x name='og:description'"));
    }

    #[test]
    fn a_stray_quote_does_not_swallow_following_tags() {
        let html = r#"<meta name=x content=Don't>
            <meta property="og:title" content="Next">"#;
        assert_eq!(parse_open_graph(html).title.as_deref(), Some("Next"));
    }

    #[test]
    fn script_mentioning_head_close_does_not_truncate_head_meta_tags() {
        let html = r#"<html><head>
            <script>const x = "</head>";</script>
            <!-- </head> -->
            <meta property="og:title" content="Price < 10">
        </head><body></body></html>"#;
        assert_eq!(parse_open_graph(html).title.as_deref(), Some("Price < 10"));
    }
}
