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

/// "⋯" menüsü; öğeler `(etiket, url, emoji)` bağlantılarıdır (en fazla 8, tıklaması bota gelmez).
pub fn overflow_links(items: Vec<(&str, &str, Option<Value>)>) -> Value {
    let items: Vec<Value> = items
        .into_iter()
        .map(|(label, url, emoji)| {
            let mut item = json!({ "type": MENU_ITEM, "style": 3, "label": label, "url": url });
            if let Some(emoji) = emoji {
                item["emoji"] = emoji;
            }
            item
        })
        .collect();
    json!({ "type": OVERFLOW_MENU, "groups": [{ "components": items }] })
}

/// Uzun metni görünen baş ve açılır bölümdeki kuyruk olarak ikiye böler; baş en fazla `chars`
/// karakterdir. Paragraf sonunda, olmazsa cümle ya da kelime sonunda bölünür. Kısa metin (en
/// az `chars`'ın yarısı kadar kuyruk kalmıyorsa) bölünmez.
pub fn split_preview(text: &str, chars: usize) -> Option<(&str, &str)> {
    if text.chars().count() <= chars + chars / 2 {
        return None;
    }
    let window = text.char_indices().nth(chars)?.0;
    let head = &text[..window];
    let at = [
        head.rfind("\n\n"),
        head.rfind(". ").map(|i| i + 1),
        head.rfind(' '),
    ]
    .into_iter()
    .flatten()
    .find(|&i| i > window / 3)?;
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
    fn short_text_stays_whole_and_long_one_splits_at_a_paragraph() {
        assert_eq!(split_preview("kısa gövde", 600), None);
        let first = "ilk ".repeat(100);
        let text = format!("{}\n\n{}", first.trim_end(), "ikinci ".repeat(200));
        let (head, tail) = split_preview(&text, 600).unwrap();
        assert_eq!(head, first.trim_end());
        assert!(tail.starts_with("ikinci"));
        let parts = expandable(text.clone(), 600);
        assert_eq!(parts[1]["type"], COLLAPSIBLE);
        assert_eq!(parts[1]["items"][0]["components"][0]["content"], tail);
    }
}
