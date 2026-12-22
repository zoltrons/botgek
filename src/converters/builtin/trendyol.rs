//! Trendyol product link (`trendyol.com/{brand}/{name}-p-{id}`).
//!
//! Trendyol answers the bot with 403; the page is read as Markdown from the datacat proxy
//! (`read_markdown`). Price, rating, stock, delivery, seller and details come from that text and
//! use the same product card as Amazon (`shop::build_card`, v1 embed); only the color and button
//! differ.
//!
//! The line layout depends on datacat's Markdown output and the shop's page: without a title there
//! is no card (an error), and an unreadable price or image makes `shop::product_post` log a
//! warning.

use crate::locale::Lang;
use std::sync::LazyLock;

use regex::Regex;

use super::BuiltinPost;
use super::shop::{
    MAX_TITLE_CHARS, Product, RATING, REVIEWS, low_stock, product_post, savings, value,
};
use crate::converters::parser::{ParsedPost, Platform};
use crate::utils::truncate_chars;

const TRENDYOL_ORANGE: u32 = 0xF27A1A;
const MAX_SPECS: usize = 6;
const MAX_SPEC_KEY: usize = 22;
const MAX_SPEC_VALUE: usize = 30;

/// `# [**Brand**](brand-link) Product name`
static TITLE: LazyLock<Regex> = LazyLock::new(|| {
    // If the brand has no page of its own the name comes without a link: "# **TP Tekinoğlu
    // Plastik** …".
    Regex::new(r"^# (?:\[\*\*(.+?)\*\*\]\([^)]*\)|\*\*(.+?)\*\*)\s*(.+)$")
        .expect("valid title regex")
});
/// Resized address of the product image; without `mnresize/W/H/` the original size remains.
static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"https://cdn\.dsmcdn\.com/mnresize/[0-9]+/[0-9]+/(ty[0-9]+/(?:[a-z]+/)*prod/[^)\s]+)",
    )
    .expect("valid image regex")
});
static LOW_STOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Son ([0-9]+) Ürün!?$").expect("valid stock regex"));
/// Price line made only of amounts: "82.172,02 TL", "Sepette 116,42 TL", "122,55 TL129 TL".
/// Instalment ("9x 9.130,22 TL") and credit lines do not match.
static PRICE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:Sepette\s+)?(?:[0-9][0-9.]*(?:,[0-9]+)? TL\s*)+$")
        .expect("valid price line regex")
});
static AMOUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9][0-9.]*(?:,[0-9]+)?) TL").expect("valid amount regex"));
static SELLER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^\]\[]+)\]\(https://www\.trendyol\.com/magaza/").expect("valid seller regex")
});
/// Actual product path in the review link (an old id may redirect to a new product).
static CANONICAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"https://www\.trendyol\.com/([a-z0-9-]+/[a-z0-9-]+-p-[0-9]+)/yorumlar")
        .expect("valid canonical regex")
});

pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let url = &parsed.original_url;
    let product = super::read_markdown(client, url, |markdown| {
        parse_product(markdown, url, lang)
            .ok_or_else(|| format!("Trendyol product unreadable: {url}"))
    })
    .await?;
    Ok(product_post(Platform::Trendyol, "Trendyol", &product))
}

fn parse_product(markdown: &str, source_url: &str, lang: Lang) -> Option<Product> {
    let lines: Vec<&str> = markdown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let title_at = lines.iter().position(|l| TITLE.is_match(l))?;
    let caps = TITLE.captures(lines[title_at])?;
    let (before, after) = (&lines[..title_at], &lines[title_at + 1..]);

    // Purchase block: from the title to the extra services / cart button.
    let buy_end = after
        .iter()
        .position(|l| l.starts_with("Ek Hizmetler") || l.starts_with("Şimdi Al"))
        .unwrap_or(after.len());
    let (price_now, price_was) = prices(&after[..buy_end]);
    // Delivery information is after the cart button and before the first "##" section.
    let info_end = after
        .iter()
        .position(|l| l.starts_with("## "))
        .unwrap_or(after.len());
    let info = &after[..info_end];
    let date = info
        .iter()
        .find(|l| l.contains("kapında"))
        .map(|l| l.replace("**", ""));
    let free = info.contains(&"Ücretsiz Kargo");

    Some(Product {
        lang,
        // "… Kedi Damla 50 ml | Anti Hairball | Biotin Damla": anything after "|" is a search tag.
        title: truncate_chars(
            caps[3].split(" | ").next().unwrap_or("").trim(),
            MAX_TITLE_CHARS,
        ),
        clean_url: CANONICAL.captures(markdown).map_or_else(
            || source_url.to_string(),
            |c| format!("https://www.trendyol.com/{}", &c[1]),
        ),
        store: "Trendyol".to_string(),
        brand: Some(truncate_chars(
            caps.get(1).or(caps.get(2))?.as_str().trim(),
            30,
        )),
        deal: after[..buy_end]
            .contains(&"Kampanyalı Fiyat")
            .then(|| lang.pick("Kampanyalı fiyat", "Sale price").to_string()),
        savings: savings(price_now.as_deref(), price_was.as_deref(), lang),
        price_now,
        price_was,
        rating: after
            .first()
            .filter(|l| RATING.is_match(l))
            .map(|l| l.replace('.', ",")),
        reviews: after[..buy_end]
            .iter()
            .find_map(|l| REVIEWS.captures(l))
            .map(|c| c[1].to_string()),
        delivery: date.map(|d| {
            let fee = if free { "ÜCRETSİZ" } else { "" };
            (fee.to_string(), d)
        }),
        availability: before
            .iter()
            .find_map(|l| LOW_STOCK.captures(l))
            .map(|c| low_stock(&c[1], lang)),
        seller: SELLER.captures(markdown).map(|c| c[1].trim().to_string()),
        return_days: None,
        image: before
            .iter()
            .find_map(|l| IMAGE.captures(l))
            .map(|c| format!("https://cdn.dsmcdn.com/{}", &c[1])),
        specs: specs(after),
        accent: TRENDYOL_ORANGE,
        button_label: lang.pick("Trendyol'da aç", "Open on Trendyol"),
    })
}

/// The price to pay is the first amount, the old price (if higher) the last one. The "Trendyol
/// Plus'a Özel" price is skipped because it is valid only for members.
fn prices(block: &[&str]) -> (Option<String>, Option<String>) {
    let mut amounts = Vec::new();
    let mut skip_next = false;
    for line in block {
        if line.contains("Plus") {
            skip_next = true;
        } else if PRICE_LINE.is_match(line) {
            if std::mem::take(&mut skip_next) {
                continue;
            }
            amounts.extend(AMOUNT.captures_iter(line).map(|c| c[1].to_string()));
        }
    }
    let now = amounts.first().cloned();
    let was = amounts
        .last()
        .filter(|w| value(w) > now.as_deref().map_or(f64::MAX, value))
        .cloned();
    (
        now.map(|n| format!("{n} TL")),
        was.map(|w| format!("{w} TL")),
    )
}

/// Short `key` / `value` line pairs of the first "… Özellikleri" section.
fn specs(lines: &[&str]) -> Vec<(String, String)> {
    let Some(start) = lines
        .iter()
        .position(|l| l.starts_with('#') && l.ends_with(" Özellikleri"))
    else {
        return Vec::new();
    };
    let rows: Vec<&str> = lines[start + 1..]
        .iter()
        .take_while(|l| !l.starts_with('#'))
        .filter(|l| !l.starts_with("!["))
        .copied()
        .collect();
    rows.as_chunks::<2>()
        .0
        .iter()
        .filter(|kv| {
            kv[0].chars().count() <= MAX_SPEC_KEY
                && kv[1].chars().count() <= MAX_SPEC_VALUE
                && kv[0] != "Menşei"
        })
        .map(|kv| (kv[0].to_string(), kv[1].to_string()))
        .take(MAX_SPECS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::shop::{build_card, description};

    /// Sample shortened from datacat's output for a real Trendyol product page.
    const SAMPLE: &str = r"URL Source: https://www.trendyol.com/apple/iphone-16-pro-max-256gb-siyah-titanyum-p-857296077
Markdown Content:
[![marketing info](https://cdn.dsmcdn.com/ty1000506/1795422012547-eg_4.gun.gif)](https://www.trendyol.com/sr)

![Yenilenmiş iPhone 16 Pro Max](https://cdn.dsmcdn.com/mnresize/620/920/ty1804/prod/QC_PREP/20251225/16/8a98/1_org_zoom.jpg)

500 TL Kupon Fırsatı!

Son 1 Ürün!

# [**Apple**](https://www.trendyol.com/apple-x-b101470) Yenilenmiş iPhone 16 Pro Max 256 GB Siyah Titanyum Cep Telefonu (12 Ay Garantili) - B Kalite

4.6

[**158** Değerlendirme![fotoğraflı yorum iconu](https://cdn.dsmcdn.com/x.png)](https://www.trendyol.com/apple/yenilenmis-iphone-16-pro-max-p-1075819285/yorumlar?boutiqueId=61&merchantId=451060)

Kampanyalı Fiyat

Sepette

82.172,02 TL

83.899 TL

Peşin Fiyatına **9 Taksit**9x **9.130,22 TL**

Ek Hizmetler

3.918 TL

Şimdi Al Sepete Ekle Son 1 ÜrünSepete Eklendi

Ücretsiz Kargo

Tahmini **2 gün içerisinde** kapında

Alışveriş Kredisi3 ay 29.518 TL'den başlayan ödeme fırsatları

## Öne Çıkan Özellikler:

## Apple Yenilenmiş iPhone 16 Pro Max Özellikleri

Dahili Hafıza

256 GB

Ana Kamera Çözünürlük Aralığı

10 - 15 MP

Garanti Süresi

1 Yıl

Ekran Boyutu

6,7 inç

## Ürünün Kampanyaları

[Elpafix](https://www.trendyol.com/magaza/elpafix-m-451060)
";

    fn sample() -> Product {
        parse_product(
            SAMPLE,
            "https://www.trendyol.com/apple/x-p-857296077",
            Lang::Tr,
        )
        .unwrap()
    }

    #[test]
    fn parses_every_card_field() {
        let p = sample();
        assert_eq!(
            p.title,
            "Yenilenmiş iPhone 16 Pro Max 256 GB Siyah Titanyum Cep Telefonu (12 Ay Garantili) - B Kalite"
        );
        assert_eq!(p.brand.as_deref(), Some("Apple"));
        assert_eq!(
            p.clean_url,
            "https://www.trendyol.com/apple/yenilenmis-iphone-16-pro-max-p-1075819285"
        );
        assert_eq!(p.price_now.as_deref(), Some("82.172,02 TL"));
        assert_eq!(p.price_was.as_deref(), Some("83.899 TL"));
        assert_eq!(p.savings.as_deref(), Some("−%2"));
        assert_eq!(p.deal.as_deref(), Some("Kampanyalı fiyat"));
        assert_eq!(p.rating.as_deref(), Some("4,6"));
        assert_eq!(p.reviews.as_deref(), Some("158"));
        assert_eq!(p.availability.as_deref(), Some("Son 1 adet"));
        assert_eq!(
            p.delivery,
            Some(("ÜCRETSİZ".into(), "Tahmini 2 gün içerisinde kapında".into()))
        );
        assert_eq!(p.seller.as_deref(), Some("Elpafix"));
        assert_eq!(
            p.image.as_deref(),
            Some("https://cdn.dsmcdn.com/ty1804/prod/QC_PREP/20251225/16/8a98/1_org_zoom.jpg")
        );
        // A long key ("Ana Kamera Çözünürlük Aralığı") is skipped.
        assert_eq!(
            p.specs,
            vec![
                ("Dahili Hafıza".into(), "256 GB".into()),
                ("Garanti Süresi".into(), "1 Yıl".into()),
                ("Ekran Boyutu".into(), "6,7 inç".into()),
            ]
        );
    }

    #[test]
    fn plus_only_price_is_skipped_and_merged_prices_split() {
        let md = SAMPLE.replace(
            "Kampanyalı Fiyat\n\nSepette\n\n82.172,02 TL\n\n83.899 TL",
            "Trendyol Plus'a Özel\n\nSepette 116,42 TL\n\n122,55 TL129 TL",
        );
        let p = parse_product(&md, "u", Lang::Tr).unwrap();
        assert_eq!(p.price_now.as_deref(), Some("122,55 TL"));
        assert_eq!(p.price_was.as_deref(), Some("129 TL"));
        assert_eq!(p.savings.as_deref(), Some("−%5"));
        assert!(p.deal.is_none());
    }

    #[test]
    fn conditional_shipping_shows_only_the_date_and_card_uses_trendyol_button() {
        let md = SAMPLE.replace("Ücretsiz Kargo", "350 TL ve Üzeri Kargo Bedava");
        let p = parse_product(&md, "u", Lang::Tr).unwrap();
        assert_eq!(p.delivery.as_ref().unwrap().0, "");
        let card = build_card(&p, 0);
        let all = description(&card);
        assert!(all.contains("Tahmini 2 gün içerisinde kapında · **Son\u{a0}1\u{a0}adet**"));
        assert!(!all.contains("Ücretsiz teslimat"));
        assert_eq!(card.accent_color, Some(TRENDYOL_ORANGE));
        assert_eq!(card.buttons[0]["components"][0]["label"], "Trendyol'da aç");
    }

    #[test]
    fn english_reader_gets_english_labels() {
        let p = parse_product(SAMPLE, "u", Lang::En).unwrap();
        assert_eq!(p.deal.as_deref(), Some("Sale price"));
        assert_eq!(p.savings.as_deref(), Some("−2%"));
        assert_eq!(p.availability.as_deref(), Some("Only 1 left"));
        assert_eq!(p.button_label, "Open on Trendyol");
        assert!(description(&build_card(&p, 0)).contains("★ 4.6 · 158 reviews\nFree delivery · "));
    }

    #[test]
    fn brand_without_its_own_page_is_read_too() {
        let md = SAMPLE.replace(
            "# [**Apple**](https://www.trendyol.com/apple-x-b101470)",
            "# **TP Tekinoğlu Plastik**",
        );
        let p = parse_product(&md, "u", Lang::Tr).unwrap();
        assert_eq!(p.brand.as_deref(), Some("TP Tekinoğlu Plastik"));
        assert!(p.title.starts_with("Yenilenmiş iPhone 16 Pro Max"));
    }

    #[test]
    fn missing_product_page_is_rejected() {
        assert!(parse_product("Aradığınız Sayfa Bulunamadı", "u", Lang::Tr).is_none());
    }
}
