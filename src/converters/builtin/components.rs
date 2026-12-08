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

/// Bağlantı butonu stili.
pub const STYLE_LINK: u64 = 5;

pub fn text(content: impl Into<String>) -> Value {
    json!({ "type": TEXT_DISPLAY, "content": content.into() })
}

pub fn row(components: Vec<Value>) -> Value {
    json!({ "type": ACTION_ROW, "components": components })
}

/// `emoji`: `{"name": ..., "id": ...}` ya da `null`.
pub fn link_button(label: &str, url: &str, emoji: Option<Value>) -> Value {
    let mut button = json!({ "type": BUTTON, "style": STYLE_LINK, "label": label, "url": url });
    if let Some(emoji) = emoji {
        button["emoji"] = emoji;
    }
    button
}

pub fn section(components: Vec<Value>, accessory: Value) -> Value {
    json!({ "type": SECTION, "components": components, "accessory": accessory })
}

pub fn thumbnail(url: &str, description: &str) -> Value {
    json!({ "type": THUMBNAIL, "media": { "url": url }, "description": description })
}

/// `spacing`: 1 küçük, 2 büyük boşluk.
pub fn separator(divider: bool, spacing: u8) -> Value {
    json!({ "type": SEPARATOR, "divider": divider, "spacing": spacing })
}

pub fn container(components: Vec<Value>) -> Value {
    json!({ "type": CONTAINER, "components": components })
}
