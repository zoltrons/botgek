//! Shop product card (shared by Amazon, Trendyol, Hepsiburada). The shop modules turn a page into a
//! [`Product`]; new cards use Components V2. The classic fallback keeps real columns
//! (aligned details) and whose timestamp is shown in the viewer's local time.
//!
//! ```text
//! ▌Amazon.com.tr · MSI                                   [image]
//! ▌MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar     (title; not a link, the button has the
//! link)
//! ▌# 49.911,94 TL                                       (largest text on the card)
//! ▌-# ~~56.999,00 TL~~ −%12 · Fırsat rozeti
//! ▌★ 4,3 · 19 değerlendirme
//! ▌Ücretsiz teslimat · 24 Kasım Salı · **Son 1 adet**
//! ▌İşlemci        Ekran kartı      Bellek             (inline fields, at most 6)
//! ▌Intel Core i5  RTX4050 6GB      16GB DDR5
//! ▌satıcı Amazon.com.tr · 14 gün iade • Bugün 09:34   (footer + when the price was read)
//! [Amazon'da aç]                                      (a single clean link below the card)
//! ```

use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use super::components::{collapsible, link_button, row, section, text, thumbnail};
use super::render::escape_markdown as escape;
use super::{Author, BuiltinPost, CustomCard};
use crate::converters::parser::Platform;
use crate::locale::Lang;

/// Maximum characters of the product name (embed titles are limited to 256).
pub(super) const MAX_TITLE_CHARS: usize = 150;
/// Rating line after the title ("4,6"); Trendyol and Hepsiburada write it the same way.
pub(super) static RATING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-5][.,][0-9]$").expect("valid rating regex"));
/// "[**34** Değerlendirme](…)"; Trendyol and Hepsiburada write it the same way.
pub(super) static REVIEWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\*\*([0-9][0-9.]*)\*\* Değerlendirme").expect("valid review regex")
});

/// Product card data independent of the shop.
#[derive(Debug, Default)]
pub(super) struct Product {
    /// Language of the bot's own texts, here and in the fields below; scraped text stays as it is.
    pub(super) lang: Lang,
    pub(super) title: String,
    pub(super) clean_url: String,
    /// Shop name in the card's top line ("Amazon.com.tr", "Trendyol").
    pub(super) store: String,
    pub(super) brand: Option<String>,
    pub(super) deal: Option<String>,
    pub(super) price_now: Option<String>,
    pub(super) price_was: Option<String>,
    pub(super) savings: Option<String>,
    pub(super) rating: Option<String>,
    pub(super) reviews: Option<String>,
    /// Main delivery: (fee, date); the fee is "ÜCRETSİZ", an amount, or empty (date only).
    pub(super) delivery: Option<(String, String)>,
    pub(super) availability: Option<String>,
    pub(super) seller: Option<String>,
    pub(super) return_days: Option<String>,
    pub(super) image: Option<String>,
    /// Labelled details: (label, value).
    pub(super) specs: Vec<(String, String)>,
    pub(super) accent: u32,
    /// The single button below the card ("Amazon'da aç").
    pub(super) button_label: &'static str,
}

/// "83.899" / "82.172,02" → number.
pub(super) fn value(amount: &str) -> f64 {
    amount
        .trim_end_matches(" TL")
        .replace('.', "")
        .replace(',', ".")
        .parse()
        .unwrap_or(0.0)
}

/// "−%12" in Turkish, "−12%" in English.
pub(super) fn discount(pct: &str, lang: Lang) -> String {
    format!("−{}", lang.percent(pct))
}

/// Badge for low stock.
pub(super) fn low_stock(count: &str, lang: Lang) -> String {
    lang.pick(format!("Son {count} adet"), format!("Only {count} left"))
}

/// Discount ("−%2") when both prices are on the page; the shop may not state it.
pub(super) fn savings(now: Option<&str>, was: Option<&str>, lang: Lang) -> Option<String> {
    let (now, was) = (value(now?), value(was?));
    if !now.is_finite() || !was.is_finite() || now <= 0.0 || now >= was {
        return None;
    }
    let pct = ((was - now) / was * 100.0).round() as u32;
    (1..=99)
        .contains(&pct)
        .then(|| discount(&pct.to_string(), lang))
}

/// Main fields that are always on the page but could not be read. The line patterns depend on the
/// proxy's Markdown output and the shop's page layout; logged so that a layout change does not go
/// unnoticed (the card is still made).
fn unread_fields(product: &Product) -> Vec<&'static str> {
    [
        ("price", product.price_now.is_none()),
        ("image", product.image.is_none()),
    ]
    .into_iter()
    .filter_map(|(name, missing)| missing.then_some(name))
    .collect()
}

/// "★ 4,3 · 1.234 değerlendirme" in Turkish, "★ 4.3 · 1,234 reviews" in English. A plain star (not a
/// colored emoji), so the rating line does not compete with the price.
fn rating_line(rating: &str, reviews: Option<&str>, lang: Lang) -> String {
    let mut line = format!(
        "★ {}",
        lang.pick(rating.to_string(), rating.replace(',', "."))
    );
    if let Some(reviews) = reviews {
        let noun = if reviews == "1" { "review" } else { "reviews" };
        line.push_str(&lang.pick(
            format!(" · {reviews} değerlendirme"),
            format!(" · {} {noun}", reviews.replace('.', ",")),
        ));
    }
    line
}

/// Post with a product card.
pub(super) fn product_post(platform: Platform, label: &str, product: &Product) -> BuiltinPost {
    let unread = unread_fields(product);
    if !unread.is_empty() {
        tracing::warn!(
            "{label} not readable from the product page: {} ({}); the page layout may have changed",
            unread.join(", "),
            product.clean_url
        );
    }
    let mut post = BuiltinPost::new(platform, product.clean_url.clone(), Author::new(label, ""));
    post.title = Some(product.title.clone());
    post.extra_label = Some(label.to_string());
    post.custom_card = Some(product_card(product, crate::utils::unix_secs()));
    post
}

/// Keep the classic embed available for sensitive posts, long comments and legacy edits.
fn product_card(p: &Product, at: u64) -> CustomCard {
    let mut card = build_card(p, at);
    let Some(embed) = &card.embed else {
        return card;
    };
    let store = embed["author"]["name"].as_str().unwrap_or(&p.store);
    let heading = text(format!("-# {}\n### {}", escape(store), escape(&p.title)));
    card.components.push(match &p.image {
        Some(image) => section(vec![heading], thumbnail(image, &p.title)),
        None => heading,
    });
    if let Some(desc) = embed["description"].as_str() {
        card.components.push(text(desc));
    }
    if !p.specs.is_empty() {
        let specs = p
            .specs
            .iter()
            .map(|(name, value)| format!("{} · {}", escape(name), escape(value)))
            .collect::<Vec<_>>()
            .join("\n");
        card.components.push(collapsible(
            p.lang.pick("Teknik özellikler", "Specifications"),
            vec![text(specs)],
        ));
    }
    if let Some(footer) = embed["footer"]["text"].as_str() {
        card.components.push(collapsible(
            p.lang.pick("Satıcı ve iade", "Seller and returns"),
            vec![text(escape(footer))],
        ));
    }
    if p.price_now.is_some() {
        card.components.push(text(p.lang.pick(
            format!("-# Fiyat <t:{at}:R> kontrol edildi"),
            format!("-# Price checked <t:{at}:R>"),
        )));
    }
    card.components.extend(card.buttons.iter().cloned());
    card
}

pub(super) fn build_card(p: &Product, fetched_at: u64) -> CustomCard {
    let lang = p.lang;
    // Description: price (largest text); below it one small line with old price · discount · badge;
    // rating; delivery + stock (bold only for urgency: "Son N adet").
    let mut lines = Vec::new();
    if let Some(now) = &p.price_now {
        lines.push(format!("# {}", escape(now)));
    }
    let was = [
        p.price_was.as_ref().map(|w| format!("~~{}~~", escape(w))),
        p.savings.clone(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let note = [
        Some(was).filter(|w| !w.is_empty()),
        p.deal.as_deref().map(escape),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    if !note.is_empty() {
        lines.push(format!("-# {}", note.join(" · ")));
    }
    if let Some(rating) = &p.rating {
        lines.push(rating_line(rating, p.reviews.as_deref(), lang));
    }
    let mut ship = Vec::new();
    if let Some((fee, date)) = &p.delivery {
        if fee.is_empty() {
            ship.push(escape(date));
        } else if fee.eq_ignore_ascii_case("ÜCRETSİZ") || fee.eq_ignore_ascii_case("FREE") {
            let free = lang.pick("Ücretsiz teslimat", "Free delivery");
            ship.push(format!("{free} · {}", escape(date)));
        } else {
            let label = lang.pick("Teslimat", "Delivery");
            ship.push(format!("{label} {} · {}", escape(fee), escape(date)));
        }
    }
    if let Some(av) = &p.availability {
        // No-break spaces: "Son 18 / adet" must not wrap at a line end.
        ship.push(format!("**{}**", escape(av).replace(' ', "\u{a0}")));
    }
    if !ship.is_empty() {
        lines.push(ship.join(" · "));
    }

    let mut author = p.store.clone();
    if let Some(brand) = &p.brand {
        author.push_str(&format!(" · {brand}"));
    }
    let mut embed = json!({
        "color": p.accent,
        "author": { "name": author },
        "title": p.title,
        // Inline fields are real columns, so the details are aligned. No bold (Discord already
        // emphasizes field names); bold white is reserved for title, price and urgency.
        "fields": p.specs.iter().map(|(label, value)| {
            json!({ "name": label, "value": escape(value), "inline": true })
        }).collect::<Vec<_>>(),
    });
    if !lines.is_empty() {
        embed["description"] = json!(lines.join("\n"));
    }
    if let Some(url) = &p.image {
        embed["thumbnail"] = json!({ "url": url });
    }
    // When the price was read: Discord shows the timestamp in the viewer's local time (no drift
    // like "in 10 seconds" when the clocks of bot and device differ).
    if p.price_now.is_some()
        && let Ok(at) = serenity::model::Timestamp::from_unix_timestamp(fetched_at as i64)
    {
        embed["timestamp"] = json!(at.to_string());
    }
    let mut footer = Vec::new();
    if let Some(seller) = p.seller.as_ref().filter(|s| p.brand.as_ref() != Some(*s)) {
        footer.push(format!("{} {seller}", lang.pick("satıcı", "sold by")));
    }
    if let Some(days) = &p.return_days {
        footer.push(lang.pick(format!("{days} gün iade"), format!("{days}-day returns")));
    }
    if !footer.is_empty() {
        embed["footer"] = json!({ "text": footer.join(" · ") });
    }

    CustomCard {
        components: Vec::new(),
        accent_color: Some(p.accent),
        video_components: None,
        // A single link button below the card (a clean link without tracking parameters).
        buttons: vec![row(vec![link_button(p.button_label, &p.clean_url, None)])],
        embed: Some(embed),
    }
}

/// The embed's description (for tests here and in the shop modules).
#[cfg(test)]
pub(super) fn description(card: &CustomCard) -> String {
    card.embed
        .as_ref()
        .and_then(|e| e["description"].as_str())
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Product {
        let s = |v: &str| Some(v.to_string());
        Product {
            lang: Lang::Tr,
            title: "MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar".into(),
            clean_url: "https://www.amazon.com.tr/dp/B0GHR4L88D".into(),
            store: "Amazon.com.tr".into(),
            brand: s("MSI"),
            deal: s("Gülümseten Kasım fırsatı"),
            price_now: s("49.911,94 TL"),
            price_was: s("56.999,00 TL"),
            savings: s("−%12"),
            rating: s("4,3"),
            reviews: s("19"),
            delivery: Some(("ÜCRETSİZ".into(), "24 Kasım Salı".into())),
            availability: s("Son 1 adet"),
            seller: s("Amazon.com.tr"),
            return_days: s("14"),
            image: s("https://m.media-amazon.com/images/I/71l4M2y8zwL.jpg"),
            specs: vec![("İşlemci".into(), "Intel Core I5-13420H".into())],
            accent: 0xFF9900,
            button_label: "Amazon'da aç",
        }
    }

    #[test]
    fn product_details_open_separately_and_keep_the_clean_link() {
        let card = product_card(&sample(), 1_700_000_000);
        assert_eq!(card.components[2]["items"][0]["label"], "Teknik özellikler");
        assert_eq!(card.components[3]["items"][0]["label"], "Satıcı ve iade");
        assert_eq!(card.components[5], card.buttons[0]);
        assert!(
            card.components[4]["content"]
                .as_str()
                .unwrap()
                .contains("<t:1700000000:R>")
        );
    }

    #[test]
    fn card_is_an_embed_with_the_concept_layout() {
        let card = build_card(&sample(), 1_700_000_000);
        assert!(card.components.is_empty(), "no V2 components");
        let e = card.embed.as_ref().unwrap();
        assert_eq!(e["author"]["name"], "Amazon.com.tr · MSI");
        assert_eq!(
            e["title"],
            "MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar"
        );
        assert_eq!(e["color"], 0xFF9900);
        assert_eq!(
            description(&card),
            "# 49.911,94 TL\n\
             -# ~~56.999,00 TL~~ −%12 · Gülümseten Kasım fırsatı\n\
             ★ 4,3 · 19 değerlendirme\n\
             Ücretsiz teslimat · 24 Kasım Salı · **Son\u{a0}1\u{a0}adet**"
        );
        assert_eq!(
            e["fields"],
            json!([{ "name": "İşlemci", "value": "Intel Core I5-13420H", "inline": true }])
        );
        assert_eq!(
            e["thumbnail"]["url"],
            "https://m.media-amazon.com/images/I/71l4M2y8zwL.jpg"
        );
        assert_eq!(e["footer"]["text"], "satıcı Amazon.com.tr · 14 gün iade");
        assert_eq!(e["timestamp"], "2023-11-14T22:13:20Z");
        let row = card.buttons[0]["components"].as_array().unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0]["label"], "Amazon'da aç");
        assert_eq!(row[0]["url"], "https://www.amazon.com.tr/dp/B0GHR4L88D");
    }

    #[test]
    fn english_card_has_english_labels() {
        let p = Product {
            lang: Lang::En,
            title: "Laptop".into(),
            deal: None,
            savings: savings(Some("49.911,94 TL"), Some("56.999,00 TL"), Lang::En),
            reviews: Some("1.234".into()),
            delivery: Some(("ÜCRETSİZ".into(), "24 Nov".into())),
            availability: Some(low_stock("1", Lang::En)),
            specs: Vec::new(),
            button_label: "Open on Amazon",
            ..sample()
        };
        let card = build_card(&p, 1);
        assert_eq!(
            description(&card),
            "# 49.911,94 TL\n\
             -# ~~56.999,00 TL~~ −12%\n\
             ★ 4.3 · 1,234 reviews\n\
             Free delivery · 24 Nov · **Only\u{a0}1\u{a0}left**"
        );
        let embed = card.embed.unwrap();
        assert_eq!(
            embed["footer"]["text"],
            "sold by Amazon.com.tr · 14-day returns"
        );
        assert!(!embed.to_string().contains(|c| "çğıöşüÇĞİÖŞÜ".contains(c)));
    }

    #[test]
    fn bold_is_reserved_for_urgency() {
        let text = description(&build_card(&sample(), 1));
        assert_eq!(text.matches("**").count(), 2, "{text}");
    }

    #[test]
    fn missing_fields_drop_their_parts_only() {
        let p = Product {
            price_now: None,
            price_was: None,
            savings: None,
            deal: None,
            image: None,
            seller: None,
            return_days: None,
            availability: None,
            specs: Vec::new(),
            ..sample()
        };
        let card = build_card(&p, 1);
        let e = card.embed.as_ref().unwrap();
        assert_eq!(
            description(&card),
            "★ 4,3 · 19 değerlendirme\nÜcretsiz teslimat · 24 Kasım Salı"
        );
        for key in ["thumbnail", "footer", "timestamp"] {
            assert!(e.get(key).is_none(), "{key}");
        }
        assert_eq!(e["fields"], json!([]));
        assert_eq!(card.buttons.len(), 1);
        assert_eq!(unread_fields(&p), ["price", "image"]);
        assert!(unread_fields(&sample()).is_empty());
    }

    #[test]
    fn seller_same_as_brand_is_not_repeated() {
        let p = Product {
            seller: Some("MSI".into()),
            return_days: None,
            ..sample()
        };
        let card = build_card(&p, 1);
        assert!(card.embed.as_ref().unwrap().get("footer").is_none());
    }
}
