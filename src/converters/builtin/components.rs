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
