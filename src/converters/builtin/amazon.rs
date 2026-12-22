//! Amazon product link (`amazon.com.tr/.../dp/{ASIN}` and the short link `amzn.eu/d/{token}`).
//!
//! Amazon blocks the bot's requests (503 / captcha); the product page comes as Markdown from the
//! datacat proxy (`read_markdown`). Price, rating, stock, delivery and technical details are read
//! from that text (there is no API). Discord's own preview cuts the title, shows no price and uses
//! Amazon's ad strip as the thumbnail; the shared shop card (`shop::build_card`, v1 embed) replaces
//! it.
//!
//! The line patterns depend on datacat's Markdown output and Amazon's page layout: if the price or
//! image is unreadable `shop::product_post` logs a warning, and the regexes here need an update.

use crate::locale::Lang;
use std::sync::LazyLock;

use super::shop::{MAX_TITLE_CHARS, Product, discount, low_stock, product_post};
use super::{BuiltinPost, unescape_html};
use crate::converters::parser::{ParsedPost, Platform};
use crate::utils::truncate_chars;
use regex::Regex;

const STORE_HOST: &str = "amazon.com.tr";
const AMAZON_ORANGE: u32 = 0xFF9900;
/// At most 6 details (two or three lines on a phone); more crowded the card.
const MAX_SPECS: usize = 6;
/// A row mapped from the table without a label is dropped if it does not fit uncut.
const MAX_SPEC_KEY: usize = 18;
const MAX_SPEC_VALUE: usize = 30;

/// 10-character ASIN from `/dp/ASIN`, `/gp/product/ASIN`, `/gp/aw/d/ASIN`.
static ASIN_IN_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)/(?:dp|gp/product|gp/aw/d|gp/offer-listing)/([A-Z0-9]{10})")
        .expect("valid ASIN URL regex")
});
/// For a short link the ASIN comes from the page: the details table or `lp_asin` in the brand link.
static ASIN_IN_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\|\s*ASIN\s*\||lp(?:_|%5F)asin=)\s*([A-Z0-9]{10})")
        .expect("valid ASIN page regex")
});
/// The product title is the page's only `# ` heading (subsections use `## `/`### `).
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#\s+(\S.*)$").expect("valid title regex"));
/// Brand link below the title: "[MSI Store’u ziyaret edin](…)".
static BYLINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\[\s*([^\]]+?)\s*\]\(").expect("valid brand regex"));
/// Amount in the price text: "Yüzde 3 tasarruf ile 38.999,00 TL \-%3 38.999,00TL".
static AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([0-9][0-9.]*(?:,[0-9]+)?)\s*(?:TL|₺)").expect("valid amount regex")
});
static SAVINGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\\?-%\s*([0-9]+)").expect("valid discount regex"));
/// Deal badge: the text before the countdown template, "Gülümseten Kasım fırsatı NO\_OF\_HOURS…".
static DEAL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?)\s+NO\\_OF\\_").expect("valid deal regex"));
static RATING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"5 yıldız üzerinden ([0-9][.,][0-9])").expect("valid rating regex")
});
static REVIEWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\(\s*([0-9][0-9.]*)\s*\)\s*\]\(#averageCustomerReviewsAnchor")
        .expect("valid review count regex")
});
/// Main delivery line of the buy box: "ÜCRETSİZ teslimat 27 Kasım Cuma. 7 saat … verirseniz".
static DELIVERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(ÜCRETSİZ|FREE|[0-9][0-9.,]*\s*TL) (?:teslimat|delivery) ([^.]+)")
        .expect("valid delivery regex")
});
static RETURNS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([0-9]+) gün içinde iade").expect("valid return regex"));
/// Product image (the large one whose alt text is the product name); without the size suffix
/// (`._AC_SX679_`) the original file remains.
static IMAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"!\[([^\]]+)\]\((https://m\.media-amazon\.com/images/I/[^)\s]+)\)")
        .expect("valid image regex")
});
static IMAGE_SIZE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\._[^/]*_\.(jpg|png)$").expect("valid image size regex"));
/// Row of the two-column details table; instalment tables have four columns and do not match.
static DETAIL_ROW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|$").expect("valid detail row regex")
});
static LOW_STOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)stokta sadece ([0-9]+) adet").expect("valid low stock regex")
});

/// Maps a comma-separated part of the title to a detail label. Order matters: "RTX… GDDR6" is a
/// graphics card, not memory; "512GB SSD" is storage.
static SPEC_CLASSES: LazyLock<[(Regex, &'static str); 5]> = LazyLock::new(|| {
    let re = |p: &str| Regex::new(p).expect("valid detail class regex");
    [
        (re(r"(?i)\b(rtx|gtx|radeon|geforce|arc a)"), "Ekran kartı"),
        (re(r"(?i)\b(ssd|hdd|nvme|emmc)\b"), "Depolama"),
        (
            re(r"(?i)\b(i[3579]-|core|ryzen|celeron|pentium|snapdragon|apple m[1-4]|ultra [3579])"),
            "İşlemci",
        ),
        (re(r"(?i)\b(ram|ddr[3-5])\b"), "Bellek"),
        (
            re(r#"(?i)(\bhz\b|[0-9]hz|\b(fhd|qhd|uhd|oled|ips)\b|inç|")"#),
            "Ekran",
        ),
    ]
});

/// Technical table key → detail label. The order is the display order.
const TABLE_LABELS: &[(&str, &str)] = &[
    ("CPU Modeli", "İşlemci"),
    ("Grafik Kartı Açıklaması", "Ekran kartı"),
    ("Yüklü RAM Belleği", "Bellek"),
    ("Kurulu RAM Belleği Boyutu", "Bellek"),
    ("Ekran Boyutu", "Ekran"),
    ("Sabit Disk Boyutu", "Depolama"),
    ("Hard Disk Boyutu", "Depolama"),
    ("Ürünün Ağırlığı", "Ağırlık"),
    ("Klavye Açıklaması", "Klavye"),
    ("Garanti Bilgileri", "Garanti"),
    ("Donanım Arabirimi", "Bağlantı"),
    ("Video Yakalama Çözünürlüğü", "Çözünürlük"),
    ("Video Çıkış Formatı", "Çıkış"),
    ("Renk", "Renk"),
    ("Hacim", "Hacim"),
    ("Malzeme", "Malzeme"),
];
/// Display order of the detail labels; unlisted ones come last.
const LABEL_ORDER: &[&str] = &[
    "İşlemci",
    "Ekran kartı",
    "Bellek",
    "Ekran",
    "Depolama",
    "Ağırlık",
    "Klavye",
    "Garanti",
];
/// English names of the detail labels; the code works with the Turkish ones up to the last step.
const ENGLISH_LABELS: &[(&str, &str)] = &[
    ("İşlemci", "Processor"),
    ("Ekran kartı", "Graphics"),
    ("Bellek", "Memory"),
    ("Ekran", "Display"),
    ("Depolama", "Storage"),
    ("Ağırlık", "Weight"),
    ("Klavye", "Keyboard"),
    ("Garanti", "Warranty"),
    ("Bağlantı", "Connectivity"),
    ("Çözünürlük", "Resolution"),
    ("Çıkış", "Output"),
    ("Renk", "Color"),
    ("Hacim", "Volume"),
    ("Malzeme", "Material"),
];
/// Keys skipped among unlabelled table rows (identity, ranking, noise).
const SPEC_SKIP: &[&str] = &[
    "asin",
    "en çok satanlar",
    "müşteri yorumları",
    "marka",
    "model",
    "üretici",
    "parça numarası",
    "orijin",
    "öğelerin",
    "boyut",
    "dahili bileşen",
    "işletim sistemi",
    "pil",
    "lityum",
    "ürün ağırlığı",
    "birim sayısı",
    // Marketing/room/pattern rows repeat the title or carry no information.
    "önemli özellik",
    "özellikleri",
    "desen",
    "oda tipi",
    "form faktörü",
];

pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    // No attempt to bypass the captcha: if the proxy gets a captcha page too, a clear error is
    // returned.
    let url = &parsed.original_url;
    let product = super::read_markdown(client, url, |markdown| {
        if is_captcha(markdown) {
            return Err(format!("Amazon asked for a robot check (captcha): {url}"));
        }
        parse_product(markdown, url, lang)
            .ok_or_else(|| format!("Amazon product unreadable: {url}"))
    })
    .await?;
    Ok(product_post(Platform::Amazon, "Amazon", &product))
}

fn parse_product(markdown: &str, source_url: &str, lang: Lang) -> Option<Product> {
    let lines: Vec<&str> = markdown
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let title_at = title_line(markdown, &lines)?;
    let full_title = clean_text(&TITLE.captures(lines[title_at])?[1]);
    // The buy box (delivery, stock, seller) comes before the title, the price block after it.
    let (buy_box, after) = (&lines[..title_at], &lines[title_at + 1..]);
    let price_block = &after[..after
        .iter()
        .position(|l| l.contains("Taksitler") || l.contains("Bu ürün hakkında"))
        .unwrap_or(after.len())
        .min(40)];

    let asin = ASIN_IN_URL
        .captures(source_url)
        .or_else(|| ASIN_IN_PAGE.captures(markdown))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())?;
    // A short link (`amzn.to`) can lead to another country's shop, whose price cannot be read. The
    // page title writes the name with a capital letter ("Amazon.com.tr").
    if !source_url.contains(STORE_HOST) && !markdown.to_ascii_lowercase().contains(STORE_HOST) {
        return None;
    }
    let clean_url = format!("https://www.{STORE_HOST}/dp/{asin}");

    // Sellers list technical specs in the title, separated by commas: the product name is the part
    // up to the first comma, the rest are details. A title with a very short first part ("Krem, 80
    // ml") is not split.
    let (head, tail) = match full_title.split_once(", ") {
        Some((head, tail)) if head.chars().count() >= 20 => (head.to_string(), Some(tail)),
        _ => (full_title.clone(), None),
    };

    // The price to pay is the first amount line after the title; the instalment table and "similar
    // product" prices are outside the block.
    let price_line = price_block
        .iter()
        .find(|l| !l.starts_with("Önceki") && AMOUNT.is_match(l));
    let price_now = price_line.and_then(|l| amount(l));
    let price_was = price_block
        .iter()
        .find(|l| l.starts_with("Önceki Fiyat"))
        .and_then(|l| amount(l))
        .filter(|p| Some(p) != price_now.as_ref());

    let rows: Vec<(String, String)> = lines
        .iter()
        .filter_map(|l| DETAIL_ROW.captures(l))
        .map(|c| (clean_text(&c[1]), clean_text(&c[2])))
        .filter(|(k, v)| !k.is_empty() && !v.is_empty() && !v.starts_with("---"))
        .collect();

    Some(Product {
        lang,
        title: truncate_chars(&head, MAX_TITLE_CHARS),
        clean_url,
        store: "Amazon.com.tr".to_string(),
        brand: after
            .first()
            .and_then(|l| BYLINE.captures(l))
            .and_then(|c| brand(&c[1])),
        deal: price_block
            .iter()
            .find_map(|l| DEAL.captures(l))
            .map(|c| clean_text(&c[1]))
            // Without a deal name only the label remains before the template ("Kalan süre:").
            .filter(|deal| !deal.ends_with(':')),
        savings: price_line
            .and_then(|l| SAVINGS.captures(l))
            .map(|c| discount(&c[1], lang)),
        price_now,
        price_was,
        rating: after
            .iter()
            .take(3)
            .find_map(|l| RATING.captures(l))
            .map(|c| c[1].replace('.', ",")),
        reviews: after
            .iter()
            .take(3)
            .find_map(|l| REVIEWS.captures(l))
            .map(|c| c[1].to_string()),
        delivery: buy_box
            .iter()
            .find_map(|l| DELIVERY.captures(l))
            .map(|c| (c[1].to_string(), c[2].trim().to_string())),
        availability: buy_box
            .iter()
            .find(|l| {
                l.starts_with("Stokta")
                    || l.starts_with("Şu anda mevcut değil")
                    || l.starts_with("Geçici olarak")
            })
            .and_then(|l| availability(l, lang)),
        seller: buy_box
            .iter()
            .position(|l| *l == "Gönderici / Satıcı" || *l == "Satıcı")
            .and_then(|i| buy_box.get(i + 1))
            .map(|l| clean_text(l.trim_start_matches('[').split("](").next().unwrap_or(l)))
            .filter(|s| !s.is_empty()),
        return_days: RETURNS.captures(markdown).map(|c| c[1].to_string()),
        image: image(buy_box, &full_title),
        specs: specs(tail, &rows, lang),
        accent: AMAZON_ORANGE,
        button_label: lang.pick("Amazon'da aç", "Open on Amazon"),
    })
}

/// Product title line: the first `# ` line that starts like the page's meta title ("Ürün adı :
/// Amazon.com.tr:
/// Moda"). Another `# ` line may precede it ("# Ürün özeti, temel ürün bilgilerini sunar").
fn title_line(markdown: &str, lines: &[&str]) -> Option<usize> {
    let meta = markdown
        .lines()
        .take(20)
        .find_map(|l| l.strip_prefix("title:"))
        .map(|t| clean_text(t.trim().trim_matches('"')));
    let heading = |l: &&str| TITLE.captures(l).map(|c| clean_text(&c[1]));
    let matches_meta = |l: &&str| {
        heading(l).is_some_and(|h| {
            let prefix: String = h.chars().take(20).collect();
            // The meta title may start with the brand ("Fashcolle Dynamic…") while the page title
            // has none.
            meta.as_deref().is_some_and(|m| m.contains(&prefix))
        })
    };
    lines
        .iter()
        .position(matches_meta)
        .or_else(|| lines.iter().position(|l| heading(l).is_some()))
}

/// Amazon's robot check page (a captcha form instead of the product).
fn is_captcha(markdown: &str) -> bool {
    markdown.contains("/errors/validateCaptcha")
}

/// First image whose alt text starts with the product name (gallery thumbnails have no alt text,
/// banners have other names).
fn image(buy_box: &[&str], title: &str) -> Option<String> {
    let prefix: String = title.chars().take(20).collect();
    buy_box
        .iter()
        .flat_map(|l| IMAGE.captures_iter(l))
        // The alt text may start with the brand ("Fashcolle Dynamic…") while the page title has
        // none.
        .find(|c| clean_text(&c[1]).contains(&prefix))
        .map(|c| IMAGE_SIZE.replace(&c[2], ".$1").into_owned())
}

/// Labelled details: first the classifiable parts of the title, then short rows mapped from the
/// table; each label once, in display order, at most [`MAX_SPECS`].
fn specs(title_tail: Option<&str>, rows: &[(String, String)], lang: Lang) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |label: &str, value: String| {
        // The same value can come with two labels ("Önemli Özellik" / "Özellikleri"): keep one.
        if !value.is_empty() && !out.iter().any(|(l, v)| l == label || *v == value) {
            out.push((label.to_string(), value));
        }
    };
    for piece in title_tail.into_iter().flat_map(|t| t.split(", ")) {
        if let Some((_, label)) = SPEC_CLASSES.iter().find(|(re, _)| re.is_match(piece)) {
            push(label, truncate_chars(piece.trim(), 30));
        }
    }
    for (key, label) in TABLE_LABELS {
        if let Some((_, value)) = rows.iter().find(|(k, _)| k == key)
            && value.chars().count() <= MAX_SPEC_VALUE
            && !value.eq_ignore_ascii_case("Özel")
        {
            push(label, pretty_value(label, value, lang));
        }
    }
    for (key, value) in rows {
        // "İ".to_lowercase() becomes "i̇" (with a combining dot); the skip list uses a plain "i".
        let lower = key.replace('İ', "i").to_lowercase();
        let mapped = TABLE_LABELS.iter().any(|(k, _)| k == key);
        if !mapped
            && key.chars().count() <= MAX_SPEC_KEY
            && value.chars().count() <= MAX_SPEC_VALUE
            && !value.eq_ignore_ascii_case("Özel")
            && !SPEC_SKIP.iter().any(|s| lower.contains(s))
        {
            push(key, value.clone());
        }
    }
    let rank = |label: &str| {
        LABEL_ORDER
            .iter()
            .position(|l| *l == label)
            .unwrap_or(LABEL_ORDER.len())
    };
    out.sort_by_key(|(label, _)| rank(label));
    out.truncate(MAX_SPECS);
    if lang == Lang::En {
        for (label, _) in &mut out {
            if let Some((_, english)) = ENGLISH_LABELS.iter().find(|(tr, _)| tr == label) {
                *label = (*english).to_string();
            }
        }
    }
    out
}

/// "1.98 Kilogram" → "1,98 kg"; a lone number for the warranty, "2" → "2 yıl".
fn pretty_value(label: &str, value: &str, lang: Lang) -> String {
    match label {
        "Ağırlık" => value
            .replace(" Kilogram", " kg")
            .replace(" Gram", " g")
            .replace(['.', ','], lang.pick(",", ".")),
        "Garanti" if value.bytes().all(|b| b.is_ascii_digit()) => {
            let years = if value == "1" { "year" } else { "years" };
            lang.pick(format!("{value} yıl"), format!("{value} {years}"))
        }
        // The table gives storage without a unit ("512"); a small number is TB.
        "Depolama" => match value.parse::<u32>() {
            Ok(n) if n <= 8 => format!("{n} TB"),
            Ok(n) => format!("{n} GB"),
            Err(_) => value.to_string(),
        },
        _ => value.to_string(),
    }
}

fn availability(line: &str, lang: Lang) -> Option<String> {
    let value = clean_text(line);
    if let Some(n) = LOW_STOCK.captures(&value) {
        return Some(low_stock(&n[1], lang));
    }
    if lang == Lang::En {
        // The two sold-out sentences of the page ("Geçici olarak stokta yok").
        if value.starts_with("Şu anda mevcut değil") {
            return Some("Currently unavailable".to_string());
        }
        if value.starts_with("Geçici olarak") {
            return Some("Temporarily out of stock".to_string());
        }
    }
    // A plain "Stokta var" tells nothing on the card; only low stock / sold out is shown.
    let ordinary = value
        .trim_end_matches('.')
        .eq_ignore_ascii_case("Stokta var")
        || value.eq_ignore_ascii_case("In Stock");
    (!value.is_empty() && !ordinary).then(|| truncate_chars(value.trim_end_matches('.'), 40))
}

/// Last amount in the text, as "685,00 TL" (a joined "699,00TL" is split too).
fn amount(text: &str) -> Option<String> {
    AMOUNT
        .captures_iter(text)
        .last()
        .map(|c| format!("{} TL", &c[1]))
}

fn brand(raw: &str) -> Option<String> {
    let raw = clean_text(raw);
    let mut brand = raw.as_str();
    for prefix in ["Marka:", "Ziyaret edin:", "Mağaza:", "Brand:"] {
        brand = brand.trim_start_matches(prefix).trim();
    }
    // "MSI Store’u ziyaret edin", "X mağazasını ziyaret edin" → "MSI", "X".
    for cut in [" Store", " mağaza", " Mağaza", " markas"] {
        if let Some(i) = brand.find(cut) {
            brand = brand[..i].trim();
        }
    }
    (!brand.is_empty() && brand.chars().any(char::is_alphabetic)).then(|| truncate_chars(brand, 30))
}

/// Plain text from a Markdown cell: decodes HTML entities and escapes, collapses whitespace.
fn clean_text(raw: &str) -> String {
    unescape_html(&raw.replace('\\', ""))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample shortened from datacat's output for a real amazon.com.tr product page.
    const SAMPLE: &str = r#"URL Source: https://www.amazon.com.tr/dp/B0GHR4L88D
Markdown Content:
---
title: "MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar, Intel Core I5-13420H : Amazon.com.tr: Bilgisayar"
---
#### Çerez ve tanıtım seçenekleri
# Ürün özeti, temel ürün bilgilerini sunar ---Klavye kısayolu  Shift + alt + opt + D
[![Yaşam ve Hobi](https://m.media-amazon.com/images/I/41YoKYnoxdL.jpg)](https://www.amazon.com.tr/b/?node=29761388031)

Prime ile ÜCRETSİZ teslimat, özel fırsatlar, ödüllü film ve dizilerin keyfini çıkar.

1.234,00TL

ÜCRETSİZ teslimat 24 Kasım Salı. 7 saat 54 dakika içinde sipariş verirseniz

veya en hızlı teslimat Yarın, 22 Kasım

 Stokta sadece 1 adet kaldı.  

Gönderici / Satıcı

Amazon.com.tr

[Amazon.com.tr](<javascript:void(0)>)

[Teslimat tarihinden sonraki 14 gün içinde iade edilebilir](<javascript:void(0)>)

- ![](https://m.media-amazon.com/images/I/41Ra744t9ML._AC_US40_.jpg)
- ![MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar, Intel Core I5-13420H, 15.6 FHD 144Hz, 16GB RAM DDR5, RTX4050 GDDR6 6GB, 512GB SSD, DOS](https://m.media-amazon.com/images/I/71l4M2y8zwL._AC_SX679_.jpg)

# MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar, Intel Core I5-13420H, 15.6 FHD 144Hz, 16GB RAM DDR5, RTX4050 GDDR6 6GB, 512GB SSD, DOS

[MSI Store’u ziyaret edin](https://www.amazon.com.tr/stores/MSI/page/D40D?lp_asin=B0GHR4L88D&ref_=ast_bln)

[4,3 *5 yıldız üzerinden 4,3*](<javascript:void(0)>) [(19)](#averageCustomerReviewsAnchor)

Geçen ay 200 adetten fazla satın alındı

Gülümseten Kasım fırsatı NO\_OF\_HOURS saat NO\_OF\_MINUTES dakika Gülümseten Kasım fırsatı

 Yüzde 12 tasarruf ile 49.911,94 TL \-%12 49.911,94TL 

Önceki Fiyat: 56.999,00 TLÖnceki Fiyat: 56.999,00TL56.999,00TL [ ![](https://m.media-amazon.com/images/S/sash//GN8m.svg) ](#) 

12 aya varan taksit seçenekleri [Taksitler](<javascript:void(0)>)

| Dönem | Aylık Tutar | Vade Farkı | Toplam Tutar |
| --- | --- | --- | --- |
| 2x ay | 24.955,97 TL | ücretsiz | 49.911,94 TL |

[Lenovo LOQ](https://www.amazon.com.tr/dp/B0X) 28.929,00TL Stokta sadece 13 adet kaldı.

| Sabit Disk Boyutu | 512 GB |
| --- | --- |
| İşletim Sistemi | DOS |
| Grafik Açıklaması | Özel |
| Ürünün Ağırlığı | 1.98 Kilogram |
| Klavye Açıklaması | Arkadan Aydınlatmalı |
| Garanti Bilgileri | 2 |
| Model Numarası | A13VE-2269XTRNN |
| En Çok Satanlar Sıralaması | Bilgisayar Şu kategoride 264. sırada: ([Bilgisayar Şu kategorideki En Popüler 100 Ürünü göster](/x)) |
| ASIN | B0GHR4L88D |
"#;

    fn sample() -> Product {
        parse_product(
            SAMPLE,
            "https://www.amazon.com.tr/dp/B0GHR4L88D?ref=spam",
            Lang::Tr,
        )
        .unwrap()
    }

    #[test]
    fn parses_every_concept_field() {
        let p = sample();
        assert_eq!(p.title, "MSI CYBORG 15 A13VE-2269XTRNN Dizüstü Bilgisayar");
        assert_eq!(p.clean_url, "https://www.amazon.com.tr/dp/B0GHR4L88D");
        assert_eq!(p.store, "Amazon.com.tr");
        assert_eq!(p.brand.as_deref(), Some("MSI"));
        assert_eq!(p.deal.as_deref(), Some("Gülümseten Kasım fırsatı"));
        // The price to pay is read, not the unrelated "1.234,00TL" at the top of the page.
        assert_eq!(p.price_now.as_deref(), Some("49.911,94 TL"));
        assert_eq!(p.price_was.as_deref(), Some("56.999,00 TL"));
        assert_eq!(p.savings.as_deref(), Some("−%12"));
        assert_eq!(p.rating.as_deref(), Some("4,3"));
        assert_eq!(p.reviews.as_deref(), Some("19"));
        assert_eq!(
            p.delivery,
            Some(("ÜCRETSİZ".into(), "24 Kasım Salı".into()))
        );
        assert_eq!(p.availability.as_deref(), Some("Son 1 adet"));
        assert_eq!(p.seller.as_deref(), Some("Amazon.com.tr"));
        assert_eq!(p.return_days.as_deref(), Some("14"));
        assert_eq!(
            p.image.as_deref(),
            Some("https://m.media-amazon.com/images/I/71l4M2y8zwL.jpg")
        );
    }

    #[test]
    fn specs_are_labeled_in_concept_order() {
        assert_eq!(
            sample().specs,
            [
                ("İşlemci", "Intel Core I5-13420H"),
                ("Ekran kartı", "RTX4050 GDDR6 6GB"),
                ("Bellek", "16GB RAM DDR5"),
                ("Ekran", "15.6 FHD 144Hz"),
                ("Depolama", "512GB SSD"),
                ("Ağırlık", "1,98 kg"),
            ]
            .map(|(l, v)| (l.to_string(), v.to_string()))
        );
    }

    #[test]
    fn english_reader_gets_english_labels() {
        let url = "https://www.amazon.com.tr/dp/B0GHR4L88D";
        let p = parse_product(SAMPLE, url, Lang::En).unwrap();
        assert_eq!(p.savings.as_deref(), Some("−12%"));
        assert_eq!(p.availability.as_deref(), Some("Only 1 left"));
        assert_eq!(p.button_label, "Open on Amazon");
        assert_eq!(
            p.specs,
            [
                ("Processor", "Intel Core I5-13420H"),
                ("Graphics", "RTX4050 GDDR6 6GB"),
                ("Memory", "16GB RAM DDR5"),
                ("Display", "15.6 FHD 144Hz"),
                ("Storage", "512GB SSD"),
                ("Weight", "1.98 kg"),
            ]
            .map(|(l, v)| (l.to_string(), v.to_string()))
        );
        assert_eq!(pretty_value("Garanti", "2", Lang::En), "2 years");
        assert_eq!(
            availability("Şu anda mevcut değil.", Lang::En).as_deref(),
            Some("Currently unavailable")
        );
        // Every label the code can write has an English name.
        let written = TABLE_LABELS.iter().map(|(_, label)| label);
        for label in written.chain(SPEC_CLASSES.iter().map(|(_, label)| label)) {
            assert!(ENGLISH_LABELS.iter().any(|(tr, _)| tr == label), "{label}");
        }
    }

    #[test]
    fn short_link_resolves_clean_url_from_page() {
        let p = parse_product(SAMPLE, "https://amzn.eu/d/04JNI9Sx", Lang::Tr).unwrap();
        assert_eq!(p.clean_url, "https://www.amazon.com.tr/dp/B0GHR4L88D");
        assert_eq!(p.button_label, "Amazon'da aç");
    }

    #[test]
    fn missing_fields_stay_empty() {
        let html = SAMPLE
            .replace("Önceki Fiyat: ", "")
            .replace("\\-%12", "")
            .replace("Yüzde 12 tasarruf ile ", "")
            .replace("NO\\_OF\\_", "")
            .replace(" Stokta sadece 1 adet kaldı.", "Stokta var");
        let p = parse_product(&html, "https://www.amazon.com.tr/dp/B0GHR4L88D", Lang::Tr).unwrap();
        assert_eq!(p.price_now.as_deref(), Some("49.911,94 TL"));
        assert_eq!(
            (p.price_was, p.savings, p.deal, p.availability),
            (None, None, None, None)
        );
        assert_eq!(
            p.delivery,
            Some(("ÜCRETSİZ".into(), "24 Kasım Salı".into()))
        );
    }

    #[test]
    fn missing_price_is_left_empty() {
        let html = SAMPLE
            .replace(" Yüzde 12 tasarruf ile 49.911,94 TL \\-%12 49.911,94TL", "")
            .replace(
                "Önceki Fiyat: 56.999,00 TLÖnceki Fiyat: 56.999,00TL56.999,00TL",
                "",
            );
        let p = parse_product(&html, "https://www.amazon.com.tr/dp/B0GHR4L88D", Lang::Tr).unwrap();
        assert_eq!((p.price_now, p.price_was), (None, None));
    }

    #[test]
    fn other_images_are_not_taken_as_product_image() {
        let html = SAMPLE.replace("- ![MSI CYBORG", "- ![Başka ürün");
        let p = parse_product(&html, "https://www.amazon.com.tr/dp/B0GHR4L88D", Lang::Tr).unwrap();
        assert_eq!(p.image, None);
    }

    #[test]
    fn non_laptop_uses_short_table_rows() {
        let rows: Vec<(String, String)> = [
            ("Donanım Arabirimi", "USB"),
            ("Video Yakalama Çözünürlüğü", "1080p"),
            ("İşletim Sistemi", "Windows / MacOS / Linux / Android"),
            ("Ürün İçin Önerilen Kullanım Alanları", "Video Kayıt"),
            ("Platform", "Android, Linux, Windows"),
            ("Video Çıkış Formatı", "HDMI"),
            ("Ürünün Ağırlığı", "0.5 Kilogram"),
            ("Marka Adı", "VegGieg"),
            ("Garanti Bilgileri", "2 yıl"),
            ("İşletim Sistemi", "Freedos"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec();
        let labels: Vec<String> = specs(None, &rows, Lang::Tr)
            .into_iter()
            .map(|(l, v)| format!("{l}: {v}"))
            .collect();
        assert_eq!(
            labels,
            [
                "Ağırlık: 0,5 kg",
                "Garanti: 2 yıl",
                "Bağlantı: USB",
                "Çözünürlük: 1080p",
                "Çıkış: HDMI",
                "Platform: Android, Linux, Windows",
            ]
        );
    }

    /// Real Fashcolle page: the meta title and image alt text start with the brand, the page title
    /// does not; the "Ürün özeti" heading that comes first is a link.
    #[test]
    fn brandless_page_title_matches_branded_meta_and_image() {
        let md = r"Markdown Content:
title: Fashcolle Dynamic Black Masajlı Oyuncu Koltuğu : Amazon.com.tr: Ev ve Yaşam
# [ Ürün özeti, temel ürün bilgilerini sunar ](#)
![](https://m.media-amazon.com/images/I/31ygo11zySL._AC_US40_.jpg)
![Fashcolle Dynamic Black Masajlı Oyuncu Koltuğu](https://m.media-amazon.com/images/I/71CNvM0zR3L._AC_SY879_.jpg)
# Dynamic Black Masajlı Oyuncu Koltuğu
";
        let p = parse_product(md, "https://www.amazon.com.tr/dp/B0HHDWB1JY", Lang::Tr).unwrap();
        assert_eq!(p.title, "Dynamic Black Masajlı Oyuncu Koltuğu");
        assert_eq!(
            p.image.as_deref(),
            Some("https://m.media-amazon.com/images/I/71CNvM0zR3L.jpg")
        );
    }

    /// Datacat's second form with HTML leftovers (from a real Lenovo page): leading space, `_`
    /// italics, spaces in parentheses, escaped `\-%`.
    #[test]
    fn second_datacat_format_is_read_too() {
        let md = r#"Markdown Content:
title: Lenovo IdeaPad Slim 3 Intel Core 5 320 16GB 512GB SSD 15.3&quot; WUXGA FreeDOS 83RR00HUTR : Amazon.com.tr: Bilgisayar
 ÜCRETSİZ teslimat 28 Kasım Cumartesi 
 Stokta sadece 3 adet kaldı.   
#  Lenovo IdeaPad Slim 3 Intel Core 5 320 16GB 512GB SSD 15.3" WUXGA FreeDOS 83RR00HUTR 
[Lenovo Store’u ziyaret edin](/stores/Lenovo/page/6B75?lp%5Fasin=B0HCYVGLS3&ref%5F=ast%5Fbln) 
[  5,0 _5 yıldız üzerinden 5,0_ ](javascript:void%280%29) [ (2) ](#averageCustomerReviewsAnchor) div> 
365 günün en düşük fiyatı NO\_OF\_HOURS saat NO\_OF\_MINUTES dakika
 Yüzde 3 tasarruf ile 38.999,00 TL \-%3 38.999,00TL 
Önceki Fiyat: 39.999,00 TLÖnceki Fiyat: 39.999,00TL39.999,00TL [ ![](https://m.media-amazon.com/images/S/sash//GN8m.svg) ](#) 
12 aya varan taksit seçenekleri [ Taksitler ](javascript:void%280%29) 
"#;
        let p = parse_product(md, "https://amzn.eu/d/x", Lang::Tr).unwrap();
        assert_eq!(p.clean_url, "https://www.amazon.com.tr/dp/B0HCYVGLS3");
        assert_eq!(p.brand.as_deref(), Some("Lenovo"));
        assert_eq!(p.rating.as_deref(), Some("5,0"));
        assert_eq!(p.reviews.as_deref(), Some("2"));
        assert_eq!(p.deal.as_deref(), Some("365 günün en düşük fiyatı"));
        let unnamed = md.replace("365 günün en düşük fiyatı NO", "Kalan süre: NO");
        let p2 = parse_product(&unnamed, "https://amzn.eu/d/x", Lang::Tr).unwrap();
        assert_eq!(
            p2.deal, None,
            "a countdown label without a name must not count as a badge"
        );
        assert_eq!(p.price_now.as_deref(), Some("38.999,00 TL"));
        assert_eq!(p.price_was.as_deref(), Some("39.999,00 TL"));
        assert_eq!(p.savings.as_deref(), Some("−%3"));
        assert_eq!(p.availability.as_deref(), Some("Son 3 adet"));
        assert_eq!(
            p.delivery,
            Some(("ÜCRETSİZ".into(), "28 Kasım Cumartesi".into()))
        );
    }

    #[test]
    fn captcha_page_is_recognized_and_product_page_is_not() {
        let captcha = "Markdown Content:\nKarakterleri girin\n[Devam](https://www.amazon.com.tr/errors/validateCaptcha?amzn=x)";
        assert!(is_captcha(captcha));
        assert!(
            parse_product(captcha, "https://www.amazon.com.tr/dp/B0GHR4L88D", Lang::Tr).is_none()
        );
        assert!(!is_captcha(SAMPLE));
    }

    #[test]
    fn short_link_to_another_store_is_refused() {
        let short = "https://amzn.to/abc";
        assert!(parse_product(SAMPLE, short, Lang::Tr).is_some());
        let american = SAMPLE.replace("mazon.com.tr", "mazon.com");
        assert!(parse_product(&american, short, Lang::Tr).is_none());
    }
}
