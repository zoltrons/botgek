//! Discord Components V2 JSON parts: type codes and shared building blocks of the cards. Card
//! modules create their components here; type numbers are written nowhere else.

use serde_json::{Value, json};

use crate::locale::Lang;

pub const ACTION_ROW: u64 = 1;
pub const BUTTON: u64 = 2;
pub const STRING_SELECT: u64 = 3;
pub const SECTION: u64 = 9;
pub const TEXT_DISPLAY: u64 = 10;
pub const THUMBNAIL: u64 = 11;
pub const MEDIA_GALLERY: u64 = 12;
pub const SEPARATOR: u64 = 14;
pub const CONTAINER: u64 = 17;
pub const COLLAPSIBLE: u64 = 24;
pub const OVERFLOW_MENU: u64 = 25;
pub const MENU_ITEM: u64 = 26;

/// Discord counts accessories and menu actions, but not gallery items or layout groups.
pub(super) fn fits_message(payload: &Value) -> bool {
    fn walk(value: &Value, count: &mut usize, ids: &mut std::collections::HashSet<String>) -> bool {
        if value.get("type").is_some() {
            *count += 1;
            if *count > 40 {
                return false;
            }
        }
        if let Some(id) = value.get("custom_id").and_then(Value::as_str)
            && (!(1..=100).contains(&id.chars().count()) || !ids.insert(id.to_owned()))
        {
            return false;
        }
        if matches!(value["type"].as_u64(), Some(BUTTON | MENU_ITEM))
            && value["url"]
                .as_str()
                .is_some_and(|s| s.chars().count() > 512)
        {
            return false;
        }
        if let Some(accessory) = value.get("accessory")
            && !walk(accessory, count, ids)
        {
            return false;
        }
        ["components", "items", "groups"].iter().all(|key| {
            value[*key]
                .as_array()
                .into_iter()
                .flatten()
                .all(|child| walk(child, count, ids))
        })
    }
    if !walk(payload, &mut 0, &mut std::collections::HashSet::new()) {
        return false;
    }
    if let Some(parts) = payload["components"].as_array()
        && super::v2::total_text_chars(parts, &[]) > super::v2::CUMULATIVE_TEXT_LIMIT
    {
        return false;
    }
    let mut total = 0;
    for embed in payload["embeds"].as_array().into_iter().flatten() {
        let mut fits = |v: &Value, max| {
            let len = v.as_str().map_or(0, |s| s.chars().count());
            total += len;
            len <= max
        };
        if !fits(&embed["title"], 256)
            || !fits(&embed["description"], 4096)
            || !fits(&embed["author"]["name"], 256)
            || !fits(&embed["footer"]["text"], 2048)
        {
            return false;
        }
        if let Some(fields) = embed["fields"].as_array()
            && (fields.len() > 25
                || fields
                    .iter()
                    .any(|f| !fits(&f["name"], 256) || !fits(&f["value"], 1024)))
        {
            return false;
        }
    }
    total <= 6000
}

/// Link button style.
pub const STYLE_LINK: u64 = 5;

pub fn text(content: impl Into<String>) -> Value {
    with(
        json!({ "type": TEXT_DISPLAY }),
        "content",
        Value::String(content.into()),
    )
}

pub fn row(components: Vec<Value>) -> Value {
    with(
        json!({ "type": ACTION_ROW }),
        "components",
        Value::Array(components),
    )
}

/// `emoji`: `{"name": ..., "id": ...}` or `null`.
pub fn link_button(label: &str, url: &str, emoji: Option<Value>) -> Value {
    let mut button = json!({ "type": BUTTON, "style": STYLE_LINK, "label": label, "url": url });
    if let Some(emoji) = emoji {
        button["emoji"] = emoji;
    }
    button
}

/// Gray action button (page, "Read more"); a click reaches the bot with its `custom_id`.
pub fn action_button(label: &str, custom_id: impl Into<String>, disabled: bool) -> Value {
    json!({ "type": BUTTON, "style": 2, "label": label, "custom_id": custom_id.into(), "disabled": disabled })
}

pub fn section(components: Vec<Value>, accessory: Value) -> Value {
    let section = with(
        json!({ "type": SECTION }),
        "components",
        Value::Array(components),
    );
    with(section, "accessory", accessory)
}

pub fn thumbnail(url: &str, description: &str) -> Value {
    json!({ "type": THUMBNAIL, "media": { "url": url }, "description": crate::utils::truncate_chars(description, 1024) })
}

/// Smallest size (`size: 4`, same on desktop and phone), for secondary images such as avatars.
pub fn small_thumbnail(url: &str, description: &str) -> Value {
    with(thumbnail(url, description), "size", json!(4))
}

/// Collapsible section with one heading; it opens and closes in the client, without an interaction
/// for the bot. `label` is plain text (no markdown), at most 100 characters.
pub fn collapsible(label: &str, components: Vec<Value>) -> Value {
    let item = with(
        json!({ "label": label }),
        "components",
        Value::Array(components),
    );
    with(json!({ "type": COLLAPSIBLE }), "items", json!([item]))
}

/// "⋯" menu; its items are `(label, url)` links (at most 8, clicks do not reach the bot).
pub fn overflow_links(items: Vec<(&str, &str)>) -> Value {
    let items: Vec<Value> = items
        .into_iter()
        .map(|(label, url)| json!({ "type": MENU_ITEM, "style": 3, "label": label, "url": url }))
        .collect();
    json!({ "type": OVERFLOW_MENU, "groups": [{ "components": items }] })
}

/// Splits long text into a visible head of at most `chars` characters and a tail for the
/// collapsible section. Splits at the end of a paragraph, otherwise a line, sentence or word, and
/// never inside an open `**bold**`, `||spoiler||` or `[link](…)`. Short text (a tail of less than
/// half of `chars`) is not split.
pub fn split_preview(text: &str, chars: usize) -> Option<(&str, &str)> {
    if text.chars().count() <= chars + chars / 2 {
        return None;
    }
    let window = text.char_indices().nth(chars)?.0;
    let head = &text[..window];
    let safe = |&i: &usize| {
        let before = &text[..i];
        i > window / 3
            && before.matches("**").count().is_multiple_of(2)
            && before.matches("||").count().is_multiple_of(2)
            && before.matches('[').count() <= before.matches(']').count()
    };
    let at = head
        .rmatch_indices("\n\n")
        .map(|(i, _)| i)
        .find(safe)
        .or_else(|| head.rmatch_indices('\n').map(|(i, _)| i).find(safe))
        .or_else(|| head.rmatch_indices(". ").map(|(i, _)| i + 1).find(safe))
        .or_else(|| head.rmatch_indices(' ').map(|(i, _)| i).find(safe))?;
    let (head, tail) = (text[..at].trim_end(), text[at..].trim_start());
    (!tail.is_empty()).then_some((head, tail))
}

/// Returns the text as a single text component if it fits, otherwise as head + "Devamını göster"
/// section.
pub fn expandable(body: String, chars: usize, lang: Lang) -> Vec<Value> {
    match split_preview(&body, chars) {
        Some((head, tail)) => vec![text(head), collapsible(show_more(lang), vec![text(tail)])],
        None => vec![text(body)],
    }
}

/// Heading of the collapsible rest of a long text.
pub fn show_more(lang: Lang) -> &'static str {
    lang.pick("Devamını göster", "Show more")
}

/// `spacing`: 1 small, 2 large gap.
pub fn separator(divider: bool, spacing: u8) -> Value {
    json!({ "type": SEPARATOR, "divider": divider, "spacing": spacing })
}

/// `accent`: color of the card's left edge.
pub fn container(accent: Option<u32>, components: Vec<Value>) -> Value {
    let mut container = with(
        json!({ "type": CONTAINER }),
        "components",
        Value::Array(components),
    );
    if let Some(accent) = accent {
        container["accent_color"] = json!(accent);
    }
    container
}

/// Moves a value into the field without copying (`json!` copies every embedded value).
fn with(mut object: Value, key: &str, value: Value) -> Value {
    object[key] = value;
    object
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_limits_include_accessories_actions_and_all_embeds() {
        let section = section(
            vec![text("x")],
            overflow_links(vec![("site", "https://example.org")]),
        );
        let mut payload = json!({"components":vec![section;10]});
        assert!(fits_message(&payload));
        payload["components"]
            .as_array_mut()
            .unwrap()
            .push(text("extra"));
        assert!(!fits_message(&payload));
        assert!(!fits_message(
            &json!({"components":[row(vec![action_button("a","same",false),action_button("b","same",true)])]})
        ));
        assert!(!fits_message(
            &json!({"components":[text("x".repeat(4000)),collapsible("more",vec![text("x")])]})
        ));
        assert!(!fits_message(
            &json!({"embeds":[{"description":"x".repeat(4000)},{"fields":[{"name":"a","value":"b".repeat(1000)}],"description":"x".repeat(1000)}]})
        ));
    }

    #[test]
    fn preview_never_splits_inside_a_spoiler() {
        let text = format!(
            "Intro sentence is here. ||{}|| End.",
            "hidden words. ".repeat(20)
        );
        let (head, tail) = split_preview(&text, 60).unwrap();
        assert_eq!(head, "Intro sentence is here.");
        assert!(tail.starts_with("||"));
    }

    #[test]
    fn short_text_stays_whole_and_long_one_splits_at_a_paragraph() {
        assert_eq!(split_preview("short body", 600), None);
        let first = "head ".repeat(100);
        let text = format!("{}\n\n{}", first.trim_end(), "ikinci ".repeat(200));
        let (head, tail) = split_preview(&text, 600).unwrap();
        assert_eq!(head, first.trim_end());
        assert!(tail.starts_with("ikinci"));
        // Bold text or a link is not split in the middle: the split point moves before it.
        let bold = format!(
            "{}**{}**{}",
            "a ".repeat(280),
            "bold ".repeat(20),
            " b".repeat(300)
        );
        let (bold_head, bold_tail) = split_preview(&bold, 600).unwrap();
        assert_eq!(bold_head.matches("**").count(), 0, "{bold_head}");
        assert!(bold_tail.starts_with("**bold"), "{bold_tail}");
        let link = format!(
            "{}[long link name {}](https://x.y){}",
            "a ".repeat(280),
            "z ".repeat(30),
            " b".repeat(300)
        );
        let (link_head, _) = split_preview(&link, 600).unwrap();
        assert!(!link_head.contains('['), "{link_head}");
        let parts = expandable(text.clone(), 600, Lang::Tr);
        assert_eq!(parts[1]["type"], COLLAPSIBLE);
        assert_eq!(parts[1]["items"][0]["components"][0]["content"], tail);
    }
}
