//! Discord Components V2 JSON parçaları: tip kodları ve kartların ortak yapı taşları.
//! Kart modülleri bileşenleri burada üretir; tip numarası başka yerde yazılmaz.

use serde_json::{Value, json};

pub const ACTION_ROW: u64 = 1;
pub const BUTTON: u64 = 2;
pub const SECTION: u64 = 9;
pub const TEXT_DISPLAY: u64 = 10;
pub const THUMBNAIL: u64 = 11;
pub const MEDIA_GALLERY: u64 = 12;
pub const SEPARATOR: u64 = 14;
pub const CONTAINER: u64 = 17;
pub const COLLAPSIBLE: u64 = 24;
pub const OVERFLOW_MENU: u64 = 25;
pub const MENU_ITEM: u64 = 26;

/// Bağlantı butonu stili.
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

/// `emoji`: `{"name": ..., "id": ...}` ya da `null`.
pub fn link_button(label: &str, url: &str, emoji: Option<Value>) -> Value {
    let mut button = json!({ "type": BUTTON, "style": STYLE_LINK, "label": label, "url": url });
    if let Some(emoji) = emoji {
        button["emoji"] = emoji;
    }
    button
}

/// Gri eylem butonu (sayfa, "Devamını oku"); tıklaması `custom_id` ile bota döner.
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
    json!({ "type": THUMBNAIL, "media": { "url": url }, "description": description })
}

/// En küçük boy (`size: 4`, masaüstünde ve telefonda aynı): avatar gibi ikincil görseller için.
pub fn small_thumbnail(url: &str, description: &str) -> Value {
    with(thumbnail(url, description), "size", json!(4))
}

/// Tek başlıklı açılır bölüm; açıp kapama istemcide olur, bota etkileşim gelmez.
/// `label` düz metindir (markdown işlemez), en fazla 100 karakter.
pub fn collapsible(label: &str, components: Vec<Value>) -> Value {
    let item = with(
        json!({ "label": label }),
        "components",
        Value::Array(components),
    );
    with(json!({ "type": COLLAPSIBLE }), "items", json!([item]))
}

/// "⋯" menüsü; öğeler `(etiket, url)` bağlantılarıdır (en fazla 8, tıklaması bota gelmez).
pub fn overflow_links(items: Vec<(&str, &str)>) -> Value {
    let items: Vec<Value> = items
        .into_iter()
        .map(|(label, url)| json!({ "type": MENU_ITEM, "style": 3, "label": label, "url": url }))
        .collect();
    json!({ "type": OVERFLOW_MENU, "groups": [{ "components": items }] })
}

/// Uzun metni görünen baş ve açılır bölümdeki kuyruk olarak ikiye böler; baş en fazla `chars`
/// karakterdir. Paragraf sonunda, olmazsa satır, cümle ya da kelime sonunda bölünür; açık kalan bir
/// `**kalın**`, `||spoiler||` ya da `[link](…)` ortadan bölünmez. Kısa metin (en az `chars`'ın yarısı kadar
/// kuyruk kalmıyorsa) bölünmez.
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

/// Metni sığıyorsa tek metin bileşeni, uzunsa baş + "Devamını göster" açılır bölümü olarak verir.
pub fn expandable(body: String, chars: usize) -> Vec<Value> {
    match split_preview(&body, chars) {
        Some((head, tail)) => vec![text(head), collapsible("Devamını göster", vec![text(tail)])],
        None => vec![text(body)],
    }
}

/// `spacing`: 1 küçük, 2 büyük boşluk.
pub fn separator(divider: bool, spacing: u8) -> Value {
    json!({ "type": SEPARATOR, "divider": divider, "spacing": spacing })
}

/// `accent`: kartın sol kenar rengi.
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

/// Değeri kopyalamadan alana taşır (`json!` gömülen her değeri kopyalar).
fn with(mut object: Value, key: &str, value: Value) -> Value {
    object[key] = value;
    object
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_never_splits_inside_a_spoiler() {
        let text = format!(
            "Giriş cümlesi burada. ||{}|| Son.",
            "gizli söz. ".repeat(20)
        );
        let (head, tail) = split_preview(&text, 60).unwrap();
        assert_eq!(head, "Giriş cümlesi burada.");
        assert!(tail.starts_with("||"));
    }

    #[test]
    fn short_text_stays_whole_and_long_one_splits_at_a_paragraph() {
        assert_eq!(split_preview("kısa gövde", 600), None);
        let first = "ilk ".repeat(100);
        let text = format!("{}\n\n{}", first.trim_end(), "ikinci ".repeat(200));
        let (head, tail) = split_preview(&text, 600).unwrap();
        assert_eq!(head, first.trim_end());
        assert!(tail.starts_with("ikinci"));
        // Kalın yazı ya da link ortadan bölünmez: bölme noktası öncesine kayar.
        let bold = format!(
            "{}**{}**{}",
            "a ".repeat(280),
            "kalın ".repeat(20),
            " b".repeat(300)
        );
        let (bold_head, bold_tail) = split_preview(&bold, 600).unwrap();
        assert_eq!(bold_head.matches("**").count(), 0, "{bold_head}");
        assert!(bold_tail.starts_with("**kalın"), "{bold_tail}");
        let link = format!(
            "{}[uzun link adı {}](https://x.y){}",
            "a ".repeat(280),
            "z ".repeat(30),
            " b".repeat(300)
        );
        let (link_head, _) = split_preview(&link, 600).unwrap();
        assert!(!link_head.contains('['), "{link_head}");
        let parts = expandable(text.clone(), 600);
        assert_eq!(parts[1]["type"], COLLAPSIBLE);
        assert_eq!(parts[1]["items"][0]["components"][0]["content"], tail);
    }
}
