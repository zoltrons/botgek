//! Modern bileşen düzeni (Components V2) ile native kart üretimi.
//!
//! Klasik embed'lerde Discord `video` alanını bot/webhook mesajlarında göstermez; bu yüzden
//! indirilen video mesajın dışında ayrı bir oynatıcı olarak belirir. Components V2
//! (`1 << 15`) ile gelen **Media Gallery** bileşeni hem videoyu hem görselleri kartın
//! içinde gösterir. Kart, X'in kendi embed'ine benzeyecek şekilde kurulur:
//!
//! ```text
//! kullanıcının yazdığı metin                                     ← kartın DIŞINDA (üstünde)
//! ┌────────────────────────────────────────────────────────────┐
//! │ **Ad <:verified:...> ([@kullanici](https://x.com/kullanici))**   ← kalın yazar satırı
//! │    (alıntı varsa ` · <t:…:R>` burada; alt bilgide tekrarlanmaz)
//! │    (Reddit: `**[r/alt](subreddit)** • flair • Posted by [u/kullanici](profil)`)   ← profil resmi yok
//! │ gönderi metni
//! │ ────────────────────── (varsa) ince ayraç çizgisi ─────────
//! │ > **Ad** [@kullanici](alıntı linki) · <t:…:R>   ← yanında (varsa) küçük görsel
//! │ > alıntılanan metin            ← başlıkla aynı hizada (blok alıntı)
//! │ (alıntının topluluk notu) ve çizgisiz küçük boşluk
//! │ -# <:comment:...> 6  <:rt:...> 27  <:like:...> 386  <:metric:...> 12.3K
//! │ -# <:twitter:...> • <t:1714998896:R> • [Link](https://x.com/kullanici/status/1)
//! └────────────────────────────────────────────────────────────┘
//! ```
//!
//! Kullanıcının linkle birlikte yazdığı metin kartın **içine konmaz**: bileşenlerin en
//! üstünde düz metin (`Text Display`) olarak gönderilir, böylece taklit (webhook) açıkken
//! mesaj kullanıcının kendi adıyla gittiği için tam olarak "kullanıcı yazmış gibi" görünür.
//! Components V2 bayrağı `content` alanını yasakladığı için mesaj metninin yerini bu
//! bileşen alır.
//!
//! Sol kenarda renkli çubuk (container `accent_color`) kullanılmaz.

use serde_json::{Value, json};
use serenity::all::UserId;

use super::components::{self, MEDIA_GALLERY, SECTION, TEXT_DISPLAY, THUMBNAIL, section};
use super::pager;
use super::render::{RenderOptions, ResolvedMedia, escape_markdown, format_count};
use super::{BuiltinPost, Impersonation};
use crate::converters::parser::Platform;
use crate::settings::EmojiSettings;
use crate::utils::truncate_chars;

/// Discord'un Components V2 bayrağı (`1 << 15`). Mesajdaki `content`/`embeds` alanları
/// yerine bileşenler kullanılır.
pub const COMPONENTS_V2_FLAG: u64 = 1 << 15;
/// Tek bir `Text Display` bileşeninin Discord sınırı.
pub const TEXT_DISPLAY_LIMIT: usize = 4000;
/// Tüm bileşenler genelinde toplam kümülatif metin sınırı (Discord Developer Docs: max 4,000 chars across all components).
pub const CUMULATIVE_TEXT_LIMIT: usize = 4000;
/// Bu uzunluğa kadar kullanıcı notu kartta hiç kesilmez: önce kartın kendi metinleri kısalır ve
/// kalan pay onlara yeter. Daha uzun notta özgün mesaj silinmez (bkz. `should_delete_original`).
pub const NOTE_SAFE_LIMIT: usize = 3000;
/// Mesaj metni (`content`) sınırı.
const MESSAGE_CONTENT_LIMIT: usize = 2000;
/// Embed açıklaması sınırı.
const EMBED_DESCRIPTION_LIMIT: usize = 4096;
/// `Media Gallery` bileşeni en fazla 10 öğe alır.
pub const MEDIA_GALLERY_LIMIT: usize = 10;
/// Kart (Container) içindeki üst düzey bileşen sayısı. Discord kapsayıcı başına sınırı Nisan 2025'te
/// kaldırdı; mesaj başına **toplam 40 bileşen** (iç içe olanlar dahil) sınırı geçerlidir. Kalan pay
/// kapsayıcının kendisi, kullanıcı notu, bölüm içi metinler ve sayfalama butonları içindir.
const MAX_CONTAINER_CHILDREN: usize = 30;

// Bileşen türleri

/// Kartı oluşturmak için gereken tüm girdiler.
pub struct V2Card<'a> {
    pub post: &'a BuiltinPost,
    pub options: &'a RenderOptions,
    pub resolved: &'a ResolvedMedia,
    /// Modern kartta kullanılacak özel emoji seti.
    pub emojis: &'a EmojiSettings,
    /// Kullanıcı linki `||spoiler||` içine aldı mı? (kart içeriğini gizler)
    pub spoiler: bool,
    /// Kart bot adına gönderiliyor (yanıtta taklit kapalı) ve kartın üstüne paylaşanın
    /// etiketi konacaksa o kullanıcı. Etiket ping atmaz: `allowed_mentions` listesinde
    /// bulunmadığı için düz `@kullanıcı` metni olarak görünür.
    pub sender: Option<UserId>,
    /// Kullanıcının linkin altına yazdığı ek metin (varsa).
    pub user_comment: Option<&'a str>,
    /// Taklit (webhook) kimliği; `None` ise mesaj bot adına gider.
    pub impersonation: Option<&'a Impersonation>,
    /// Discord `allowed_mentions` gövdesi (serde ile üretilir).
    pub allowed_mentions: Option<Value>,
}

/// Discord `POST /channels/{id}/messages` (veya webhook) gövdesini üretir.
///
/// Yapı: `components[0]` = (varsa) kullanıcının yazdığı metin, `components[1]` = kart
/// (`Container`). Kullanıcı metni kartın **içinde** değil **üstünde**, düz mesaj metni
/// olarak durur; taklit (webhook) açıkken mesaj kullanıcının adıyla gittiği için tam
/// olarak kullanıcı yazmış gibi görünür.
fn sum_text_displays(top: &[Value], children: &[Value], measure: fn(&str) -> usize) -> usize {
    fn sum(comp: &Value, measure: fn(&str) -> usize) -> usize {
        match comp["type"].as_u64() {
            Some(TEXT_DISPLAY) => comp["content"].as_str().map_or(0, measure),
            Some(SECTION) => nested(comp, "components", |c| sum(c, measure)),
            Some(components::COLLAPSIBLE) => nested(comp, "items", |item| {
                nested(item, "components", |c| sum(c, measure))
            }),
            _ => 0,
        }
    }
    fn nested(comp: &Value, key: &str, f: impl Fn(&Value) -> usize) -> usize {
        comp[key]
            .as_array()
            .map_or(0, |arr| arr.iter().map(f).sum())
    }
    top.iter()
        .chain(children)
        .map(|comp| sum(comp, measure))
        .sum()
}

/// Kartın tüm metin bileşenleri: üst düzey, Section içi ve açılır bölüm (Collapsible) içi.
/// Discord'un 4000 karakterlik toplam sınırı hepsini sayar (bkz. [`sum_text_displays`]).
fn text_displays_mut<'a>(top: &'a mut [Value], children: &'a mut [Value]) -> Vec<&'a mut Value> {
    fn collect<'a>(comp: &'a mut Value, out: &mut Vec<&'a mut Value>) {
        match comp["type"].as_u64() {
            Some(TEXT_DISPLAY) => out.push(comp),
            Some(SECTION) => {
                for child in comp["components"].as_array_mut().into_iter().flatten() {
                    collect(child, out);
                }
            }
            Some(components::COLLAPSIBLE) => {
                for item in comp["items"].as_array_mut().into_iter().flatten() {
                    for child in item["components"].as_array_mut().into_iter().flatten() {
                        collect(child, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for comp in top.iter_mut().chain(children.iter_mut()) {
        collect(comp, &mut out);
    }
    out
}

fn total_text_chars(top: &[Value], children: &[Value]) -> usize {
    sum_text_displays(top, children, |s| s.chars().count())
}

/// Toplam metni sınıra indirir. Önce kartın metinleri (`children`) kısalır; kullanıcının notu
/// (`top`) ancak kart daha fazla kısalamıyorsa kesilir, çünkü özgün mesaj silinince geri gelmez.
fn enforce_cumulative_text_limit(top: &mut [Value], children: &mut [Value]) {
    // Hızlı yol: toplam bayt sayısı sınırı aşmıyorsa karakter sayısı da aşamaz (chars <= bytes).
    if sum_text_displays(top, children, str::len) <= CUMULATIVE_TEXT_LIMIT {
        return;
    }

    let note_count = text_displays_mut(top, &mut []).len();
    let mut displays: Vec<(usize, &mut Value)> = text_displays_mut(top, children)
        .into_iter()
        .map(|display| {
            let len = display["content"].as_str().map_or(0, |s| s.chars().count());
            (len, display)
        })
        .collect();
    let total = displays.iter().map(|(len, _)| len).sum();
    let (note, card) = displays.split_at_mut(note_count);
    let total = shrink_longest(card, total);
    shrink_longest(note, total);
}

/// En uzun metinden başlayarak `total` sınıra inene dek kısaltır; kalan toplamı döner.
fn shrink_longest(displays: &mut [(usize, &mut Value)], mut total: usize) -> usize {
    while total > CUMULATIVE_TEXT_LIMIT {
        let overflow = total - CUMULATIVE_TEXT_LIMIT;
        let Some((idx, &(current_len, _))) =
            displays.iter().enumerate().max_by_key(|(_, (len, _))| *len)
        else {
            break;
        };
        if current_len == 0 {
            break;
        }
        let current = displays[idx].1["content"].as_str().unwrap_or_default();
        // Discord boş metin bileşenini reddeder: en kısa hâli spoiler + `…` sığacak kadardır.
        let new_len = current_len.saturating_sub(overflow).max(5);
        let shortened = truncate_display(current, new_len);
        let shortened_len = shortened.chars().count();
        if shortened_len >= current_len {
            break;
        }
        total -= current_len - shortened_len;
        displays[idx].0 = shortened_len;
        displays[idx].1["content"] = json!(shortened);
    }
    total
}

pub fn build_payload(card: &V2Card<'_>) -> Value {
    let custom = card.post.custom_card.as_ref();
    let mut payload = match custom.and_then(|custom| custom.embed.as_ref().map(|e| (custom, e))) {
        Some((custom, embed)) => embed_payload(card, custom, embed),
        None => components_payload(card),
    };

    if let Some(allowed_mentions) = &card.allowed_mentions {
        payload["allowed_mentions"] = allowed_mentions.clone();
    }

    // Taklit: mesaj kullanıcının adı/avatarı ile gönderilir.
    if let Some(identity) = card.impersonation {
        payload["username"] = json!(identity.username);
        if let Some(avatar) = &identity.avatar_url {
            payload["avatar_url"] = json!(avatar);
        }
    }

    payload
}

/// Klasik embed'li kart: kullanıcı notu mesaj metni, kart embed, buton satırı embed'in altında.
fn embed_payload(card: &V2Card<'_>, custom: &super::CustomCard, embed: &Value) -> Value {
    let mut embed = embed.clone();
    if hidden(card) {
        spoil_embed(&mut embed);
    }
    let mut embeds = vec![embed];
    let mut content = None;
    if let Some(comment) = card.user_comment.map(str::trim).filter(|c| !c.is_empty()) {
        // Mesaj metni en çok 2000 karakter; asıl mesaj silindiği için uzun not kesilmez, kartın
        // üstünde yalnız açıklamalı bir embed'e (4096) taşınır.
        if comment.chars().count() <= MESSAGE_CONTENT_LIMIT {
            content = Some(comment.to_string());
        } else {
            let note = crate::utils::truncate_chars(comment, EMBED_DESCRIPTION_LIMIT);
            embeds.insert(0, json!({ "description": note }));
        }
    }
    let mut payload = json!({
        "embeds": embeds,
        "components": custom.buttons,
        "attachments": attachments_json(card.resolved),
    });
    if let Some(content) = content {
        payload["content"] = json!(content);
    }
    payload
}

/// Embed'de spoiler: görsel, yazar satırı (mağaza · marka) ve alt bilgi (satıcı) gizlenemediği
/// için atılır; başlık, açıklama ve künye tek `||…||` bloğuna düz satır olarak konur. Başlık
/// işaretleri (`#`, `-#`) atılır: satır başı başlığı spoiler'ın içinde açık görünebilir.
fn spoil_embed(embed: &mut Value) {
    const EMBED_DESC_LIMIT: usize = 4096;
    let Some(map) = embed.as_object_mut() else {
        return;
    };
    for key in ["thumbnail", "image", "author", "footer"] {
        map.remove(key);
    }
    let mut lines: Vec<String> = Vec::new();
    if let Some(title) = map
        .remove("title")
        .and_then(|t| t.as_str().map(str::to_string))
    {
        lines.push(format!("**{title}**"));
    }
    if let Some(description) = map.remove("description") {
        lines.extend(description.as_str().unwrap_or("").lines().map(|line| {
            let rest = line.strip_prefix("-# ").unwrap_or(line);
            let hashes = rest.bytes().take_while(|&b| b == b'#').count();
            if hashes > 0 && rest.as_bytes().get(hashes) == Some(&b' ') {
                rest[hashes + 1..].to_string()
            } else {
                rest.to_string()
            }
        }));
    }
    if let Some(fields) = map.remove("fields") {
        lines.extend(fields.as_array().into_iter().flatten().map(|f| {
            format!(
                "{}: {}",
                f["name"].as_str().unwrap_or(""),
                f["value"].as_str().unwrap_or("")
            )
        }));
    }
    lines.retain(|line| !line.trim().is_empty());
    if !lines.is_empty() {
        let wrapped = spoiler_wrap(&lines.join("\n"), true);
        if !wrapped.is_empty() {
            map.insert(
                "description".into(),
                json!(truncate_display(&wrapped, EMBED_DESC_LIMIT)),
            );
        }
    }
}

fn components_payload(card: &V2Card<'_>) -> Value {
    // Kullanıcı notu kartın dışına çıkar: alıntı bloğuna (`>`) çevrilmez, olduğu gibi yazılır.
    let mut top: Vec<Value> = card
        .user_comment
        .map(str::trim)
        .filter(|comment| !comment.is_empty())
        .map(text)
        .into_iter()
        .collect();

    // Gönderen etiketi üstte ayrı bir bileşen olarak **konmaz**: kart bot adına gönderildiğinde
    // paylaşanın adı en alt satırda `Gönderen: @kullanıcı` olarak görünür (bkz. [`meta_line`]
    // ve [`V2Card::sender`]).

    let accent = card
        .post
        .custom_card
        .as_ref()
        .and_then(|custom| custom.accent_color);

    let mut children: Vec<Value> = match &card.post.custom_card {
        // Platforma özel kart (ör. Spotify): çocuk bileşenler platform modülünde hazır üretilir.
        Some(custom) => custom_children(custom, card.resolved, card.post.platform),
        None => generic_children(card),
    };
    // Custom cards are cached as source data and must receive the same per-send decision as
    // generic cards. This covers Spotify title/body text and thumbnail/media components.
    if hidden(card) && card.post.custom_card.is_some() {
        apply_spoiler_to_components(&mut children);
    }

    enforce_cumulative_text_limit(&mut top, &mut children);

    // Kart her zaman son bileşendir: kullanıcı metni (varsa) onun üstünde durur.
    top.push(components::container(accent, children));
    // Platformun bağlantı butonları kartın dışında, hemen altında durur.
    if let Some(custom) = &card.post.custom_card {
        top.extend(custom.buttons.iter().cloned());
    }

    json!({
        "flags": COMPONENTS_V2_FLAG,
        "components": top,
        "attachments": attachments_json(card.resolved),
    })
}

/// Platforma özel kartın bileşenleri. Gönderimde ek olarak üretilen video (Spotify: kapak +
/// 30 sn önizleme) ilk bileşenin hemen altında galeri olarak oynar; kart bu durum için ayrı bir
/// düzen verdiyse (`video_components`) o kullanılır. Spotify'da yalnızca **ek** kullanılır
/// (uzak bağlantı MP3'tür, galeride oynamaz); Twitch ve Kick klibi dosya
/// eklenene dek uzak MP4 adresiyle oynar. Spoiler, ardından ağaç genelinde uygulanır.
fn custom_children(
    custom: &super::CustomCard,
    resolved: &ResolvedMedia,
    platform: Platform,
) -> Vec<Value> {
    let remote = match platform {
        Platform::Twitch | Platform::Kick => resolved.video_link.as_ref(),
        _ => None,
    };
    let Some(reference) = resolved.attached_video.as_ref().or(remote) else {
        return custom.components.clone();
    };
    // Video varken platformun kompakt düzeni (varsa) kullanılır.
    let mut children = custom
        .video_components
        .clone()
        .unwrap_or_else(|| custom.components.clone());
    let gallery = json!({
        "type": MEDIA_GALLERY,
        "items": [media_item(reference, false)],
    });
    children.insert(children.len().min(1), gallery);
    children
}

/// Gönderinin içindeki harici bağlantının önizlemesi (X'in "link kartı").
///
/// X'in arayüzünde linkin altında görünen başlık (bağlantılı), açıklama ve site adı kartın
/// içinde tek bir metin bloğu olarak durur; önizleme görseli medya galerisinde büyük olarak
/// gösterilir (bkz. [`super::render::plan_media`]). Hiçbir şey indirilmez.
fn link_preview_component(card: &V2Card<'_>) -> Option<Value> {
    let preview = card
        .post
        .link_preview
        .as_ref()
        .filter(|preview| !preview.is_empty())?;

    // Reddit: Discord'un yerleşik önizlemesi dış bağlantıyı kartın ortasında **tek satırda**
    // `Site | Başlık` olarak gösterir (açıklama/görsel/görsel yuvası yok).
    if card.post.platform == Platform::Reddit {
        let site = preview
            .site_name
            .as_deref()
            .map(str::trim)
            .filter(|site| !site.is_empty());
        let title = preview
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty());
        // Parçalar ayrı ayrı kaçırılır; ayırıcı ` | ` düz kalır (kaçış kartta ters bölü gösterir).
        let label = match (site, title) {
            (Some(site), Some(title)) if site != title => {
                format!("{} | {}", escape_markdown(site), escape_markdown(title))
            }
            (Some(site), _) => escape_markdown(site),
            (None, Some(title)) => escape_markdown(title),
            (None, None) => escape_markdown(&preview.url),
        };
        let line = format!("**[{label}]({})**", preview.url);
        return Some(text(line));
    }

    // Yalnızca OG verisi olan gönderide önizleme gönderinin kendisidir: başlık düz kalın yazılır,
    // bağlantı ve site adı alt bilgide zaten var.
    let own = preview.url == card.post.url;
    let mut lines: Vec<String> = Vec::new();
    match preview.title.as_deref() {
        // Başlık yalnızca yazar adını tekrarlıyorsa (ör. Tumblr blog adı) atlanır.
        Some(title) if own && title.trim() != card.post.author.name.trim() => {
            lines.push(format!("**{}**", escape_markdown(title)));
        }
        _ if own => {}
        title => lines.push(format!(
            "**[{}]({})**",
            escape_markdown(title.unwrap_or(preview.url.as_str())),
            preview.url
        )),
    }
    if let Some(description) = preview.description.as_deref() {
        // Önizleme kartın gövdesini bastırmasın: açıklama kısa tutulur.
        let description = truncate_chars(description.trim(), 200);
        for line in description
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .take(5)
        {
            lines.push(format!("> {line}"));
        }
    }
    if !own && let Some(site_name) = preview.site_name.as_deref() {
        lines.push(format!("-# {site_name}"));
    }
    if lines.is_empty() {
        return None;
    }

    Some(text(lines.join("\n")))
}

/// Genel kart düzeni: yazar satırı, (Reddit için) başlık, gövde metni,
/// (varsa) topluluk notu, alıntı(lar),
/// medya galerisi, metrikler ve alt bilgi. Platforma özel kartı olmayan tüm gönderiler
/// bu yolu kullanır.
fn generic_children(card: &V2Card<'_>) -> Vec<Value> {
    let mut children: Vec<Value> = Vec::new();
    let hidden = hidden(card);
    children.extend(reply_context(card.post, hidden));
    let mut header = header_line(card.post, card.emojis);
    if let Some(created_at) = time_beside_author(card) {
        header.push_str(&format!(" · <t:{created_at}:R>"));
    }
    if !header.is_empty() {
        children.push(text(header));
    }

    // Başlık, gövde ve (gizliyken) alıntı metni tek metin bileşeninde, tek spoiler içinde durur.
    let mut body: Vec<String> = Vec::new();
    let titled = card.post.platform == Platform::Reddit;
    if titled
        && let Some(title) = card
            .post
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    {
        // Başlık gövdeden büyük, üst satırdan (küçük gri) belirgin: Reddit'in kendi hiyerarşisi.
        // Spoiler içinde başlık işareti çalışmaz; gizliyken kalın yazılır.
        let title = escape_markdown(title);
        body.push(if hidden {
            format!("**{title}**")
        } else {
            format!("### {title}")
        });
    }
    let post_text = card.post.text.trim();
    // Reddit gövdesi kartın geri kalanı kurulduktan sonra, kalan yere göre kısaltılır (aşağıda).
    let reddit_body = card.post.platform == Platform::Reddit && !post_text.is_empty();
    let body_index = body.len();
    if !post_text.is_empty() && !reddit_body {
        body.push(escape_block_markers(post_text));
    }
    let body_pos = children.len();
    if card.options.show_community_note
        && let Some(note) = card
            .post
            .community_note
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
    {
        let content = community_note_content(card.post.platform, note);
        children.push(text(spoiler_wrap(&content, hidden)));
    }
    if let Some(mut preview) = link_preview_component(card) {
        if hidden {
            apply_spoiler_to_value(&mut preview);
        }
        children.push(preview);
    }
    // Gönderinin kendi medyası alıntının üstünde durur (X düzeni); alıntının medyası altında kalır.
    let mut quote_start = children.len();
    let QuoteLayout {
        nested_has_thumbnail,
        quote_shown,
        quote_note,
    } = append_quote(card, &mut children, hidden);
    let mut after_body = None;
    if reddit_body {
        // Kullanıcı notu, alıntı ve önizleme de aynı 4000 karakterlik sınıra sayılır. Sınır aşılırsa
        // en uzun metin düğmesiz kesilirdi (not geri gelmez); gövde kalan yere sığacak kadar kısalır.
        let used = card.user_comment.map_or(0, |c| c.trim().chars().count())
            + total_text_chars(&[], &children)
            + body.iter().map(|part| part.chars().count()).sum::<usize>();
        let (shown, after) = reddit_body_parts(card.post, used, hidden);
        body.insert(body_index, shown);
        after_body = after;
    }
    if !body.is_empty() {
        // Reddit başlığı bir başlık satırıdır; altındaki metinle arasına boş satır gerekmez.
        let joined = match body.split_first() {
            Some((title, rest)) if title.starts_with("### ") && !rest.is_empty() => {
                format!("{title}\n{}", rest.join("\n\n"))
            }
            _ => body.join("\n\n"),
        };
        let wrapped = spoiler_wrap(&joined, hidden);
        if !wrapped.is_empty() {
            children.insert(body_pos, text(wrapped));
            quote_start += 1;
            if let Some(row) = after_body {
                children.insert(body_pos + 1, row);
                quote_start += 1;
            }
        } else if let Some(row) = after_body {
            children.insert(body_pos, row);
            quote_start += 1;
        }
    }
    if let Some(gallery) = media_gallery(card, nested_has_thumbnail) {
        let mut at = if card.post.media.is_empty() {
            children.len()
        } else {
            quote_start
        };
        children.insert(at, gallery);
        // Yalnızca uzak URL'li görseller sayfalanır (indirilen `attachment://` dosyalar değil).
        if !nested_has_thumbnail
            && card
                .resolved
                .images
                .iter()
                .all(|url| url.starts_with("http"))
            && let Some(row) = pager::pager_row(card.post, 0)
        {
            at += 1;
            children.insert(at, row);
        }
    }
    children.extend(quote_note);
    // Alıntıdan sonra çizgisiz küçük boşluk: metrik satırı alıntının metriği gibi okunmasın.
    if quote_shown {
        children.push(components::separator(false, 1));
    }
    if let Some(metrics) = metrics_line(card.post, card.options, card.emojis) {
        children.push(text(metrics));
    }
    children.push(text(meta_line(card)));

    if children.len() > MAX_CONTAINER_CHILDREN {
        let last = children.pop();
        children.truncate(MAX_CONTAINER_CHILDREN - 1);
        if let Some(meta) = last {
            children.push(meta);
        }
    }

    children
}

struct QuoteLayout {
    nested_has_thumbnail: bool,
    quote_shown: bool,
    quote_note: Option<Value>,
}

fn append_quote(card: &V2Card<'_>, children: &mut Vec<Value>, hidden: bool) -> QuoteLayout {
    let mut nested_has_thumbnail = false;
    let mut quote_shown = false;
    let mut quote_note = None;
    if card.options.show_quote
        && let Some(quote) = card.post.quote.as_deref()
    {
        // Gönderiye **medya eklenmemişse** alıntının alıntısı da gösterilir: X'in kendi
        // kartı medyasız zincirlerde üç gönderiyi (ana + alıntı + alıntının alıntısı)
        // birlikte gösterir. Medya varsa kart medyaya odaklanır, zincir iki seviyede kalır.
        let nested = if card.post.media.is_empty() {
            quote.quote.as_deref()
        } else {
            None
        };

        // Alıntının tek görseli (gönderinin kendi medyası yokken) alıntı metninin yanında küçük
        // görsel olur: büyük galeride ana gönderiye aitmiş gibi görünüyordu.
        let quote_hidden = quote.sensitive;
        let quote_image = (!hidden
            && !quote_hidden
            && card.post.media.is_empty()
            && quote.media.len() == 1
            && quote.media[0].kind == super::MediaKind::Image
            && card.resolved.attached_video.is_none()
            && card.resolved.video_link.is_none()
            && card.resolved.images.len() == 1)
            .then(|| card.resolved.images.first())
            .flatten();
        // Gönderinin kendi medyası galeriyi doldurduğunda alıntının medyası galeriye girmez; X gibi
        // alıntının yanında küçük görsel (videoda kapak) ve altında soluk tür/süre etiketi olur.
        let quote_preview = (!hidden && !quote_hidden && !card.post.media.is_empty())
            .then(|| quote_media_preview(quote))
            .flatten();
        // Gizli kartta da alıntı ayrı blok kalır: gövdeye katılınca başlığı ikinci bir yazar
        // satırı gibi okunuyordu.
        if let Some(component) = quote_component(
            quote,
            card.emojis,
            card.options,
            hidden || quote_hidden,
            !hidden && !quote_hidden,
        ) {
            // Hiyerarşi: alıntı bloğundan önce ince bir ayraç çizgisi ve büyük bir dikey
            // boşluk bırakılır, böylece alıntı kartın gövdesinden ayrı okunur.
            children.push(separator());
            quote_shown = true;
            nested_has_thumbnail = quote_image.is_some();
            children.push(quote_with_media(
                component,
                quote_image.map(|url| (url, card.post)),
                quote_preview,
                quote,
            ));
        }
        // Alıntının topluluk notu alıntıya (ve galerideki medyasına) aittir: galeri yerleştikten sonra eklenir.
        if card.options.show_community_note
            && let Some(note) = quote
                .community_note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
        {
            let content = community_note_content(quote.platform, note);
            quote_note = Some(text(spoiler_wrap(&content, hidden || quote_hidden)));
        }
        let is_nested_image = card.post.media.is_empty()
            && quote.media.is_empty()
            && nested.is_some_and(|n| !n.media.is_empty())
            && card.resolved.attached_video.is_none()
            && card.resolved.video_link.is_none()
            && card.resolved.images.len() == 1;
        if let Some(nested) = nested
            && let Some(component) = quote_component(
                nested,
                card.emojis,
                card.options,
                hidden || quote_hidden || nested.sensitive,
                !hidden && !quote_hidden && !nested.sensitive,
            )
        {
            // İç içe alıntı kendi ayracıyla ayrılır: iki farklı gönderi olduğu
            // başlık satırından (`**Ad** [@kullanıcı](link)`) anlaşılır.
            children.push(separator());

            // 3'lü alıntıda medya en alttaki orijinal tweete ait tek bir görselse
            // ayrı bir büyük galeri yerine alıntı metninin yanında küçük görsel (Section
            // Thumbnail aksesuarı) olarak gösterilir (X'in arayüz düzeni).
            if is_nested_image && let Some(image_url) = card.resolved.images.first() {
                // Gizli kartta alt metin içeriği açığa verir.
                let alt_source = (!hidden).then_some(card.post);
                let accessory = with_alt(thumbnail(image_url, hidden), alt_source, image_url);
                children.push(section(vec![component], accessory));
                nested_has_thumbnail = true;
            } else {
                children.push(component);
            }
        }
    }
    QuoteLayout {
        nested_has_thumbnail,
        quote_shown,
        quote_note,
    }
}

/// Reddit metin gönderisinin kartta gösterilen en uzun gövdesi; devamı "Devamını oku" düğmesiyle okunur.
const REDDIT_BODY_LIMIT: usize = 2500;
/// Uzun kullanıcı notunda gövde en az bu kadar gösterilir (eski varsayılan).
const REDDIT_BODY_MIN: usize = 700;
/// Gövdeden sonra eklenen metrik ve alt bilgi satırları için ayrılan pay.
const REDDIT_FOOTER_RESERVE: usize = 400;
/// Yanıt bağlamında üst gönderiden gösterilen en fazla satır ve karakter.
const REPLY_CONTEXT_LINES: usize = 3;
const REPLY_CONTEXT_CHARS: usize = 220;
/// Alıntı bloğunda gösterilen en fazla dolu satır.
const QUOTE_LINES: usize = 6;

/// Yanıtlanan gönderinin bağlamı: kartın en üstünde küçük gri (`-#`) satırlar ve ince bir ayraç.
///
/// Başkasına yanıtsa `╭ Yanıtlanan: Ad @kullanıcı` yazılır (`╭` Discord'un yanıt çizgisi gibi aşağıdaki yanıtı gösterir); bağlantı üst gönderiyi açar.
/// Platform üst gönderinin metnini verdiyse (Bluesky) ilk birkaç satırı altında küçük yazıyla durur.
/// Gizli kartta metin gösterilmez. Yazarın kendi ipliğinin devamında `╭ Thread'in devamı` yazılır;
/// konum ayrıca alt bilgide `🧵 2/4` olarak görünür (bkz. [`meta_line`]).
fn reply_context(post: &BuiltinPost, hidden: bool) -> Vec<Value> {
    let Some(parent) = post.reply_to.as_deref() else {
        return Vec::new();
    };
    let url = parent.url.trim();
    let handle = parent.author.handle.trim();
    let same = !handle.is_empty() && handle.eq_ignore_ascii_case(post.author.handle.trim());
    let mut lines = vec![if same {
        format!("-# ╭ Thread'in devamı · [önceki gönderi]({url})")
    } else {
        let name = parent.author.name.trim();
        let who = match (
            name.is_empty() || name.eq_ignore_ascii_case(handle),
            handle.is_empty(),
        ) {
            (true, false) => format!("@{}", escape_markdown(handle)),
            (_, true) => format!("**{}**", escape_markdown(name)),
            (false, false) => format!("**{}** @{}", escape_markdown(name), escape_markdown(handle)),
        };
        format!("-# ╭ [Yanıtlanan]({url}): {who}")
    }];

    if !hidden {
        let source: Vec<&str> = parent
            .text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let mut budget = REPLY_CONTEXT_CHARS;
        let mut shown: Vec<String> = Vec::new();
        for line in source.iter().take(REPLY_CONTEXT_LINES) {
            if budget == 0 {
                break;
            }
            let cut = truncate_chars(line, budget);
            budget = budget.saturating_sub(cut.chars().count());
            shown.push(escape_block_markers(&cut));
        }
        let truncated =
            source.len() > shown.len() || shown.last().is_some_and(|line| line.ends_with('…'));
        if truncated
            && let Some(last) = shown.last_mut()
            && !last.ends_with('…')
        {
            last.push_str(" …");
        }
        if !parent.media.is_empty() {
            match shown.last_mut() {
                Some(last) => last.push_str(" 🖼️"),
                None => shown.push("🖼️".to_string()),
            }
        }
        lines.extend(shown.into_iter().map(|line| format!("-# {line}")));
    }

    vec![text(lines.join("\n")), components::separator(true, 1)]
}

/// Düz metin kaynaklarında (X, Bluesky, Instagram, TikTok) satır başındaki `>`, `#` ve `-#`
/// Discord'da alıntı/başlık/alt yazıya dönüşürdü; kaçırılarak yazıldığı gibi gösterilir. Reddit'in
/// kendi markdown'ı bilinçli kullanıldığı için çağıran onu atlar.
fn escape_block_markers(text: &str) -> String {
    text.lines()
        .map(|line| {
            let trimmed = line.trim_start();
            let indent = &line[..line.len() - trimmed.len()];
            let marker = trimmed.starts_with('>')
                || ["# ", "## ", "### ", "-# "]
                    .iter()
                    .any(|prefix| trimmed.starts_with(prefix));
            if marker {
                format!("{indent}\\{trimmed}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Reddit gövdesinin görünen kısmı ve altına gelen bileşen. `used`: kartın geri kalanının metni.
///
/// Açık kartta devamı kapalı bölümde durur, kart kısa kalır; tüm metin bütçesi kullanılır. Bütçeye
/// de sığmayan gövdenin "Devamını oku" düğmesi bölümün sonundadır. Gizli kartta bölüm yoktur.
fn reddit_body_parts(post: &BuiltinPost, used: usize, hidden: bool) -> (String, Option<Value>) {
    let text_body = post.text.trim();
    let budget = CUMULATIVE_TEXT_LIMIT.saturating_sub(used + REDDIT_FOOTER_RESERVE);
    let limit = if hidden {
        REDDIT_BODY_LIMIT.min(budget)
    } else {
        budget
    }
    .max(REDDIT_BODY_MIN);
    let mut read_more = None;
    if text_body.chars().count() > limit {
        read_more = pager::read_more_row(post, hidden);
    }
    let link = read_more.is_none().then_some(post.url.as_str());
    let shown = clamp_body(text_body, limit, link);
    match components::split_preview(&shown, REDDIT_PREVIEW_CHARS).filter(|_| !hidden) {
        Some((head, tail)) => {
            let mut inside = vec![text(tail)];
            inside.extend(read_more);
            let more = components::collapsible("Devamını göster", inside);
            (head.to_string(), Some(more))
        }
        None => (shown, read_more),
    }
}

/// Açık kartta gövdenin ilk bu kadar karakteri görünür; devamı açılır bölümdedir.
const REDDIT_PREVIEW_CHARS: usize = 600;

/// Uzun gövdeyi kısaltır; devamı kartın altındaki düğmeyle Discord'da okunur, düğme kurulamazsa
/// sona `Devamını oku` bağlantısı (`url`) eklenir. Mümkünse paragraf sonunda kesilir.
fn clamp_body(text: &str, max: usize, url: Option<&str>) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut = truncate_chars(text, max);
    let cut = match cut.rfind("\n\n") {
        Some(index) if index > cut.len() / 2 => cut[..index].trim_end().to_string(),
        _ => cut,
    };
    let ellipsis = if cut.ends_with('…') { "" } else { "…" };
    match url {
        // Satır içi kalır: `-#` satırı spoiler (`||…||`) içinde çalışmazdı.
        Some(url) => format!("{cut}{ellipsis} [Devamını oku]({url})"),
        None => format!("{cut}{ellipsis}"),
    }
}

/// X'in "Readers added context" bloğu (topluluk notu).
///
/// Notun tamamı **tek blok alıntı** içinde durur ve her satır `> ` ile üretilir. **Hiçbir
/// satır çıplak `>` ya da boş alıntı satırı olmaz**: Discord bunları kartta ayrı/boş bir şerit
/// — kullanıcının gördüğü fazladan `>` işareti — olarak çiziyor (aynı gerekçeyle
/// `quote_component` başlıktan sonra boş alıntı satırı eklemez). Notun kendi boş satırları
/// paragraf aralığı olarak değil, süzülerek atlanır (bkz. `link_preview_component`).
fn community_note_content(platform: Platform, note: &str) -> String {
    if platform != Platform::Twitter {
        return format!("-# 🔎 Topluluk Notu\n{note}");
    }

    let mut lines = vec!["> 👥 **Readers added context**".to_string()];
    lines.extend(
        note.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| format!("> {line}")),
    );
    lines.join("\n")
}

/// `{"type": 10, "content": ...}` — markdown destekli metin bileşeni.
///
/// Sınıra sığan içerik **kopyalanmaz** (kart başına onlarca bileşen üretildiği için ikinci
/// ayırmadan kaçınılır); yalnızca gerçekten uzun içerik kısaltılır.
fn text(content: impl Into<String>) -> Value {
    let content = content.into();
    let content = if content.len() <= TEXT_DISPLAY_LIMIT {
        content
    } else {
        truncate_display(&content, TEXT_DISPLAY_LIMIT)
    };
    components::text(content)
}

/// Kartın **üst satırı** (yazar/kimlik satırı).
///
/// Kullanıcı adı **kalın ve büyük** gösterilir (önceki tasarım): X'te
/// `**Ad <:verified:> ([@kullanıcı](profil))**`, Reddit'te
/// `**[r/alt](subreddit)** • flair • Posted by [u/kullanıcı](profil)`. Dolgu/alt bilgi satırları
/// (`-# `) yalnızca metrik, çeviri notu ve link için kullanılır.
///
/// Profil resmi Thumbnail olarak gösterilmez (sağ üstte büyük bir yuva açar). X'te avatar,
/// önbellekte varsa adın önünde emoji boyutunda durur (bkz. `avatar_emoji`).
fn header_line(post: &BuiltinPost, emojis: &EmojiSettings) -> String {
    // Kimliği bilinmeyen (yalnızca OG) gönderide yazar platform adıdır; alt bilgi bunu zaten söyler.
    if post.author.handle.trim().is_empty()
        && post.author.name.trim() == post.platform.display_name()
    {
        return String::new();
    }
    if post.platform == Platform::Reddit {
        // Topluluk ve yazar küçük gri satırdadır; başlık altta büyük durur.
        let body = reddit_header_body(post);
        return if body.trim().is_empty() {
            body
        } else {
            format!("-# {body}")
        };
    }
    author_line(post, emojis)
}

/// Reddit üst satırının gövdesi:
/// `[r/alt](subreddit) • <flair> • Posted by [u/kullanici](profil)` (yerleşik Reddit önizlemesi düzeni).
///
/// Topluluk etiketi (`extra_label`) ve flair **burada** gösterilir; bu yüzden alt bilgide
/// tekrarlanmaz. Profil bağlantısı biliniyorsa `u/kullanici` tıklanabilir olur.
fn reddit_header_body(post: &BuiltinPost) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(label) = post
        .extra_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        // İlk parça topluluktur (`r/alt`), kalın ve subreddit'e bağlantılı yazılır; flair gibi
        // kalanlar düz kalır. Yanıt kartında ilk parça `Yanıt`tır, bağlantı almaz.
        let mut segments = label.splitn(2, " • ");
        if let Some(community) = segments.next() {
            let subreddit = community
                .strip_prefix("r/")
                .filter(|name| !name.is_empty())
                .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            parts.push(match subreddit {
                Some(name) => format!("**[{community}](https://www.reddit.com/r/{name})**"),
                None => format!("**{community}**"),
            });
        }
        parts.extend(segments.map(str::to_string));
    }
    let name = post.author.name.trim();
    let author = if name.is_empty() {
        post.author.handle.trim()
    } else {
        name
    };
    // Adaptör adı `u/kullanici` olarak verir; önek burada bir kez yazılır.
    let author = author.strip_prefix("u/").unwrap_or(author);
    if !author.is_empty() {
        let author = escape_markdown(author);
        let profile = post
            .author
            .profile_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty());
        parts.push(match profile {
            Some(url) => format!("Posted by [u/{author}]({url})"),
            None => format!("Posted by u/{author}"),
        });
    }
    parts.join(" • ")
}

/// `Ad <:verified:...> ([@kullanici](profil))` biçimindeki yazar metni (kalınlık/ölçek çağıran
/// katmanda belirlenir).
fn author_line(post: &BuiltinPost, emojis: &EmojiSettings) -> String {
    let name = post.author.name.trim();
    let handle = post.author.handle.trim();
    let name = if name.is_empty() { handle } else { name };
    let profile = post
        .author
        .profile_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let verified = if post.author.verified {
        format!(" {}", emojis.verified())
    } else {
        String::new()
    };

    // Ad kalın, kullanıcı adı normal ağırlıkta: X/Bluesky arayüzündeki hiyerarşi. Ad kullanıcı
    // adıyla aynıysa (ya da ad yoksa) tekrar yazılmaz, adın kendisi bağlantı olur.
    if handle.is_empty() || name.eq_ignore_ascii_case(handle) {
        let name = escape_markdown(name);
        let avatar = avatar_prefix(post);
        return match profile.filter(|_| !handle.is_empty()) {
            Some(url) => format!("{avatar}**[{name}]({url})**{verified}"),
            None => format!("{avatar}**{name}**{verified}"),
        };
    }
    let handle = escape_markdown(handle);
    let handle = match profile {
        Some(url) => format!("[@{handle}]({url})"),
        None => format!("@{handle}"),
    };
    format!(
        "{}**{}**{verified} {handle}",
        avatar_prefix(post),
        escape_markdown(name)
    )
}

/// Gizlenmemiş kartta önbellekteki avatar emojisi ve bir boşluk; yoksa boş.
fn avatar_prefix(post: &BuiltinPost) -> String {
    post.author
        .avatar
        .as_deref()
        .filter(|_| !post.sensitive)
        .and_then(super::avatar_emoji::cached)
        .map(|emoji| format!("{emoji} "))
        .unwrap_or_default()
}

/// Alıntılanan gönderi: tek satırlık başlık `**Ad** ✓ [@kullanici](alıntı linki) · <t:…:R>`
/// ve alıntılanan metin, **aynı blok alıntının** içinde ve başlığın hemen ardından gelir (X düzeni:
/// ad, kullanıcı adı, zaman; alıntı olduğu sol şeritten ve ayraçtan anlaşılır).
fn quote_component(
    quote: &BuiltinPost,
    emojis: &EmojiSettings,
    options: &RenderOptions,
    spoiler: bool,
    avatar: bool,
) -> Option<Value> {
    let body = quote.text.trim();
    let has_media = !quote.media.is_empty();
    if body.is_empty() && !has_media {
        return None;
    }

    let author = quote.author.name.trim();
    let author = if author.is_empty() {
        quote.author.handle.trim().to_string()
    } else {
        escape_markdown(author)
    };
    // Yazar satırıyla aynı hiyerarşi: ad beyaz kalın, yanında tek mavi bağlantı. Bağlantı alıntının
    // kendisini açar (X'te alıntıya tıklamak onu açar); adres yoksa profile gider.
    let url = Some(quote.url.trim())
        .filter(|url| !url.is_empty())
        .or_else(|| {
            quote
                .author
                .profile_url
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
        });
    let verified = if quote.author.verified {
        format!(" {}", emojis.verified())
    } else {
        String::new()
    };
    let handle = quote.author.handle.trim();
    // Ad kullanıcı adıyla aynıysa (ya da kullanıcı adı yoksa) tekrar yazılmaz; bağlantı adın kendisidir.
    let same = handle.is_empty() || quote.author.name.trim().eq_ignore_ascii_case(handle);
    let mut header = match (same, url) {
        (true, Some(url)) => format!("**[{author}]({url})**{verified}"),
        (true, None) => format!("**{author}**{verified}"),
        (false, Some(url)) => format!(
            "**{author}**{verified} [@{}]({url})",
            escape_markdown(handle)
        ),
        (false, None) => format!("**{author}**{verified} @{}", escape_markdown(handle)),
    };
    // Gizli (spoiler) bir alıntıda avatar spoiler dışında kalırdı: çağıran yalnızca açık alıntıda ister.
    if avatar {
        header.insert_str(0, &avatar_prefix(quote));
    }
    if options.show_timestamp
        && let Some(created_at) = quote.created_at
    {
        header.push_str(&format!(" · <t:{created_at}:R>"));
    }

    // Başlık da alıntı bloğunun **içinde** durur: böylece başlık ile alıntılanan metin aynı
    // hizada başlar ve alıntının tamamı tek bir sol şeritle gruplanır (X/fxembed düzeni).
    // Başlıktan sonra **boş bir alıntı satırı eklenmez**: o satır Discord'da ayrı, boş bir
    // şerit parçası gibi görünüyordu; ardışık `> ` satırları tek alıntı sayılır. Ek
    // girinti/boşluk karakteri ve `-# ` alt metin işareti de kullanılmaz, çünkü Discord
    // blok alıntı içindeki satırları yalnızca satır içi kurallarla işler (`-# ` işareti
    // alıntı içinde düz metin olarak görünürdü).
    let mut lines = vec![format!("> {header}")];
    // Boş satırlar atlanır (alıntı kısa ve tek blok kalır); uzun alıntı `…` ile kısaltılır.
    let filled: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    for line in filled.iter().take(QUOTE_LINES) {
        lines.push(format!("> {}", escape_block_markers(line)));
    }
    if filled.len() > QUOTE_LINES {
        lines.push("> …".to_string());
    }

    // Discord `||...||` içinde blok alıntı çizmez: spoiler alıntının içine girer (`> ||...||`).
    let content = spoiler_wrap(&unquote(&lines.join("\n")), spoiler)
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(text(content))
}

/// Alıntının ilk medyasının küçük görseli (videoda kapak; Thumbnail video almaz) ve soluk etiketi:
/// `Video · 1:34`, `GIF`, birden çoksa `4 medya`.
fn quote_media_preview(quote: &BuiltinPost) -> Option<(String, Option<String>)> {
    let first = quote.media.first()?;
    let image = match first.kind {
        super::MediaKind::Image => Some(first.url.as_str()),
        _ => first.poster.as_deref(),
    }
    .map(str::trim)
    .filter(|url| url.starts_with("http"))?;
    let label = match (quote.media.len(), &first.kind, first.duration) {
        (n, _, _) if n > 1 => Some(format!("{n} medya")),
        (_, super::MediaKind::Video, Some(secs)) => {
            Some(format!("Video · {}:{:02}", secs / 60, secs % 60))
        }
        (_, super::MediaKind::Video, None) => Some("Video".to_string()),
        (_, super::MediaKind::Gif, _) => Some("GIF".to_string()),
        _ => None,
    };
    Some((image.to_string(), label))
}

/// İnce ayraç çizgisi + büyük dikey boşluk: alıntı bloğu kartın gövdesinden ayrı bir bölüm
/// olarak okunur (`divider: true` çizgiyi çizer, `spacing: 2` = büyük boşluk).
fn separator() -> Value {
    components::separator(true, 2)
}

/// `Media Gallery`: video + görseller; hepsi kartın içinde.
///
/// Video **tek başına** gösterilir: ayrıca kapak görseli eklenmez. Kapak + video birlikte
/// eklendiğinde galeri iki öğeyi **yan yana** (thumbnail + video) çiziyordu.
///
/// Gönderiye medya eklenmemişse alıntının medyası zaten [`super::render::plan_media`]
/// tarafından `card.resolved` içine alınır ve galeride gösterilir. Gönderinin kendi medyası
/// varsa yalnızca o gösterilir (alıntılanan gönderinin medyası galeriye eklenmez).
/// `skip_images` doğru olduğunda (ör. alıntı görseli Section Thumbnail olarak gösterildiğinde)
/// görseller galeriye eklenmez.
fn media_gallery(card: &V2Card<'_>, skip_images: bool) -> Option<Value> {
    let hidden = hidden(card);
    let mut items: Vec<Value> = Vec::new();

    match (&card.resolved.attached_video, &card.resolved.video_link) {
        // Video dosya olarak eklendiyse doğrudan kart içinde oynar.
        (Some(reference), _) => items.push(media_item(reference, hidden)),
        // İndirilemediyse uzak video bağlantısı kartın içinde oynar (Discord videoyu
        // dış bağlantıdan da oynatır); kapak görseli eklenmez, aksi halde galeri
        // kapak + video olarak iki öğe gösterirdi.
        (None, Some(link)) => items.push(media_item(link, hidden)),
        (None, None) => {}
    }

    if !skip_images {
        for url in &card.resolved.images {
            items.push(media_item(url, hidden));
        }
    }

    if items.is_empty() {
        return None;
    }

    items.truncate(MEDIA_GALLERY_LIMIT);
    // Gizli kartta alt metin içeriği açığa vereceği için eklenmez.
    if !hidden {
        for item in &mut items {
            if let Some(alt) = item["media"]["url"]
                .as_str()
                .and_then(|url| alt_text(card.post, url))
            {
                item["description"] = json!(alt);
            }
        }
    }
    Some(json!({"type": MEDIA_GALLERY, "id": pager::GALLERY_COMPONENT_ID, "items": items}))
}

/// Platformun verdiği alt metin (gönderi ya da alıntı zincirindeki aynı adresli medya). Discord
/// `description` alanını 1024 karakterle sınırlar.
fn alt_text(post: &BuiltinPost, url: &str) -> Option<String> {
    let mut current = Some(post);
    while let Some(post) = current {
        if let Some(alt) = post
            .media
            .iter()
            .find(|media| media.url == url)
            .and_then(|media| media.alt.as_deref())
            .map(str::trim)
            .filter(|alt| !alt.is_empty())
        {
            return Some(truncate_chars(alt, 1024));
        }
        current = post.quote.as_deref();
    }
    None
}

/// Alıntı bileşeni, varsa yanında küçük görselle: gönderinin medyası yokken alıntının tek görseli
/// (`image`, galeriden alınır) ya da gönderinin medyası varken alıntının ilk medyası (`preview`,
/// videoda kapak ve soluk tür/süre etiketi).
fn quote_with_media(
    component: Value,
    image: Option<(&String, &BuiltinPost)>,
    preview: Option<(String, Option<String>)>,
    quote: &BuiltinPost,
) -> Value {
    match (image, preview) {
        (Some((url, post)), _) => section(
            vec![component],
            with_alt(thumbnail(url, false), Some(post), url),
        ),
        (None, Some((url, label))) => {
            let mut parts = vec![component];
            parts.extend(label.map(|label| text(format!("-# {label}"))));
            section(parts, with_alt(thumbnail(&url, false), Some(quote), &url))
        }
        (None, None) => component,
    }
}

/// Küçük görsele platformun alt metnini (`description`) ekler; galeriyle aynı kural. Gizli kartta
/// (`post` yok) eklenmez.
fn with_alt(mut thumbnail: Value, post: Option<&BuiltinPost>, url: &str) -> Value {
    if let Some(alt) = post.and_then(|post| alt_text(post, url)) {
        thumbnail["description"] = json!(alt);
    }
    thumbnail
}

/// Küçük görsel aksesuarı (Thumbnail).
fn thumbnail(url: &str, spoiler: bool) -> Value {
    json!({
        "type": THUMBNAIL,
        "media": { "url": url },
        "spoiler": spoiler,
    })
}

fn media_item(url: &str, spoiler: bool) -> Value {
    json!({"media": {"url": url}, "spoiler": spoiler})
}

/// Metrik satırı: `-# <:comment:...> 6  <:rt:...> 27  <:like:...> 386  <:metric:...> 12.3K`
/// Reddit yanıtları özel emojiyle, mevcut skoru (`likes`) iki oy oku arasında gösterilir.
fn metrics_line(
    post: &BuiltinPost,
    options: &RenderOptions,
    emojis: &EmojiSettings,
) -> Option<String> {
    if !options.show_metrics || post.stats.is_empty() {
        return None;
    }

    let stats = &post.stats;

    // Reddit: Discord'un yerleşik önizlemesiyle aynı düzen — `⬆ N upvotes • 💬 M comments`
    // (oy önce, yorum sonra; aşağı oy sayısı gösterilmez). Emojiler bizim özel setimizdir.
    if post.platform == Platform::Reddit {
        const REDDIT_UPVOTE: &str = "<:upvote:1558392173311823973>";
        const REDDIT_COMMENTS: &str = "<:redditcomments:1558393193018564718>";
        let plural = |n: u64, word: &str| {
            format!(
                "{} {word}{}",
                format_count(n),
                if n == 1 { "" } else { "s" }
            )
        };
        let mut reddit_parts: Vec<String> = Vec::new();
        if stats.likes > 0 {
            reddit_parts.push(format!("{REDDIT_UPVOTE} {}", plural(stats.likes, "upvote")));
        }
        if stats.replies > 0 {
            reddit_parts.push(format!(
                "{REDDIT_COMMENTS} {}",
                plural(stats.replies, "comment")
            ));
        }
        if reddit_parts.is_empty() {
            return None;
        }
        return Some(format!("-# {}", reddit_parts.join(" • ")));
    }

    let mut parts: Vec<String> = Vec::new();
    if stats.replies > 0 {
        parts.push(format!(
            "{} {}",
            emojis.replies(),
            format_count(stats.replies)
        ));
    }
    if stats.reposts > 0 {
        parts.push(format!(
            "{} {}",
            emojis.reposts(),
            format_count(stats.reposts)
        ));
    }
    if stats.likes > 0 {
        parts.push(format!("{} {}", emojis.likes(), format_count(stats.likes)));
    }
    if let Some(views) = stats.views.filter(|views| *views > 0) {
        parts.push(format!("{} {}", emojis.views(), format_count(views)));
    }
    // X'in kendi şeridinde alıntı sayısı yok; varsa alıntı emojisiyle gösterilir.
    if stats.quotes > 0 {
        parts.push(format!("{} {}", emojis.quote(), format_count(stats.quotes)));
    }

    if parts.is_empty() {
        None
    } else {
        Some(format!("-# {}", parts.join("  ")))
    }
}

/// Alıntı gösterilen kartta ana gönderinin zamanı alt bilgiden yazar satırına taşınır
/// (`**Ad** ✓ @kullanici · <t:…:R>`): alıntının başlığı da zamanı adın yanında taşır, iki zaman
/// aynı yerde durur. Alıntısız kartta zaman alt bilgide kalır.
fn time_beside_author(card: &V2Card<'_>) -> Option<i64> {
    let post = card.post;
    let quote = post.quote.as_deref()?;
    let quote_rendered = !quote.text.trim().is_empty() || !quote.media.is_empty();
    (card.options.show_timestamp
        && card.options.show_quote
        && quote_rendered
        && post.platform != Platform::Reddit
        && !header_line(post, card.emojis).is_empty())
    .then_some(post.created_at)
    .flatten()
}

/// Kartın son satırı: `-# <:twitter:...> • <t:...:R> • [Link](gönderi)`
fn meta_line(card: &V2Card<'_>) -> String {
    let post = card.post;
    let mut parts: Vec<String> = Vec::new();

    // Platform göstergesi **her zaman en solda**: X, Instagram, Reddit ve Bluesky için özel
    // emoji, diğerlerinde platform adı yazılır.
    parts.push(match post.platform {
        Platform::Twitter => card
            .emojis
            .twitter()
            .map_or_else(|| post.platform.display_name().to_string(), str::to_string),
        Platform::Instagram => card
            .emojis
            .instagram()
            .map_or_else(|| post.platform.display_name().to_string(), str::to_string),
        Platform::Reddit => card
            .emojis
            .reddit()
            .map_or_else(|| post.platform.display_name().to_string(), str::to_string),
        Platform::Bluesky => "<:bluesky:1558392427729920100>".to_string(),
        Platform::Xbox => "<:xbox:1572717280398282752>".to_string(),
        Platform::YouTube => "<:youtube:1563861929447923843>".to_string(),
        Platform::Twitch | Platform::Pixiv | Platform::Tumblr | Platform::Facebook => {
            post.platform.display_name().to_string()
        }
        _ => post.platform.display_name().to_string(),
    });

    // İplik konumu platformun hemen yanında: `🧵 2/4`.
    if let Some((index, total)) = post.thread_position.filter(|(_, total)| *total > 1) {
        parts.push(format!("🧵 {index}/{total}"));
    }

    // Topluluk etiketi (`extra_label`) Reddit'te **üst satırda** gösterilir (bkz.
    // `reddit_header_line`); alt bilgide tekrarlanmaz.
    if post.platform != Platform::Reddit
        && let Some(extra) = post
            .extra_label
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
    {
        parts.push(extra.to_string());
    }
    if card.options.show_timestamp
        && time_beside_author(card).is_none()
        && let Some(created_at) = post.created_at
    {
        parts.push(format!("<t:{created_at}:R>"));
    }

    // Çeviri notu **satır içi kod** (ters tırnak) olarak **saatin hemen yanında** durur:
    //   `Portekizce'den çevrildi`
    if let Some(translation) = &post.translation {
        parts.push(format!(
            "`{}`",
            super::translate::translated_from_note(translation.source.as_deref())
        ));
    }

    // Gönderi linki kartın içinde durur.
    let link = format!("[Link]({})", post.url);
    parts.push(link);

    // Gönderen: kart bot adına gönderildiğinde (taklit kapalı) linki atan kişi **kartın
    // sağ altında** düz `@kullanıcı` olarak görünür. Etiket `allowed_mentions` ile
    // ping atmaz (bkz. `card_allowed_mentions`).
    if let Some(sender) = card.sender {
        parts.push(format!("Gönderen: <@{sender}>"));
    }

    // Not: indirilemeyen video için ayrıca "🎬 Videoyu aç" bağlantısı **eklenmez**; video
    // zaten kartın içindeki Media Gallery'de oynar (öğe başına tek gösterim yeterli).
    format!("-# {}", parts.join(" • "))
}

/// Metni kısaltır; `||...||` ile gizlenmiş metinde kapanış işaretini korur.
///
/// Kısaltma `||`'yi kesseydi gizli (hassas/spoiler) metin kartta açıkça görünürdü.
fn truncate_display(content: &str, max: usize) -> String {
    match content
        .strip_prefix("||")
        .and_then(|rest| rest.strip_suffix("||"))
    {
        // Tek bir dış spoiler bloğunda kapanışı koru.
        Some(inner) if !inner.contains("||") && max >= 5 && content.chars().count() > max => {
            format!("||{}||", truncate_chars(inner, max - 4))
        }
        _ => {
            let out = truncate_chars(content, max);
            // Çoklu spoiler içeren metinde kesim açık bir `||` bloğunun ortasına düştüyse
            // kapanışı yeniden ekle ki gizli metin açıkta kalmasın.
            if !out.matches("||").count().is_multiple_of(2) && max >= 3 {
                let mut closed = truncate_chars(content, max - 2);
                if closed.matches("||").count().is_multiple_of(2) {
                    return closed;
                }
                closed.push_str("||");
                closed
            } else {
                out
            }
        }
    }
}

/// Spoiler'a katlanan alıntının `> ` öneklerini kaldırır: Discord `||...||` içinde blok alıntı
/// çizmez, satırlar düz `>` işaretiyle görünürdü.
fn unquote(content: &str) -> String {
    content
        .lines()
        .map(|line| line.strip_prefix("> ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Metin bileşeninin `content` alanı.
fn content_of(component: &Value) -> String {
    component["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Hassas gönderilerde metni spoiler içine alır.
fn spoiler_wrap(text: &str, spoiler: bool) -> String {
    if !spoiler || text.is_empty() {
        return text.to_string();
    }
    // İç `||` gizlemeyi erken kapatırdı; kenardaki tek `|` ise `|||` üretirdi.
    let cleaned = text.replace("||", "");
    let trimmed = cleaned.trim_matches('|');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("||{trimmed}||")
    }
}

/// Kart içeriği gizlenmeli mi? Gönderi hassas olarak işaretliyse (`post.sensitive`) **veya**
/// kullanıcı linki `||spoiler||` içine aldıysa (`is_spoiler`) içerik spoiler olur: metin
/// `||...||` içine alınır, galeri öğeleri `spoiler` işaretlenir (klasik embed akışındaki
/// `||link||` davranışının modern kart karşılığı).
fn hidden(card: &V2Card<'_>) -> bool {
    card.post.sensitive || card.spoiler
}

/// Applies native Discord spoiler markers to an already-built custom component tree without
/// mutating the cached `CustomCard`. Components V2 uses `content` for text and `media` for
/// thumbnails/gallery items, so walking the JSON tree also covers future Spotify card details.
fn apply_spoiler_to_components(components: &mut Vec<Value>) {
    merge_text_displays(components);
    for component in components {
        apply_spoiler_to_value(component);
    }
}

/// `-# ` ile başlayan alt bilgi satırları spoiler dışında kalır.
fn is_footer(component: &Value) -> bool {
    component["content"]
        .as_str()
        .is_some_and(|c| c.starts_with("-#"))
}

/// Aynı listedeki metin bileşenlerini tek bileşende birleştirir: tek spoiler, tek tık.
fn merge_text_displays(components: &mut Vec<Value>) {
    let idx: Vec<usize> = components
        .iter()
        .enumerate()
        .filter(|(_, c)| c["type"] == TEXT_DISPLAY && c["content"].is_string() && !is_footer(c))
        .map(|(i, _)| i)
        .collect();
    if idx.len() < 2 {
        return;
    }
    let joined = idx
        .iter()
        .map(|&i| content_of(&components[i]))
        .collect::<Vec<_>>()
        .join("\n");
    components[idx[0]]["content"] = Value::String(joined);
    for &i in idx[1..].iter().rev() {
        components.remove(i);
    }
}

fn apply_spoiler_to_value(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        if let Some(Value::Array(children)) = object.get_mut("components") {
            merge_text_displays(children);
        }
        if let Some(content) = object.get("content").and_then(Value::as_str)
            && !content.starts_with("-#")
        {
            let content = content.to_string();
            object.insert(
                "content".to_string(),
                Value::String(spoiler_wrap(&content, true)),
            );
        }
        // "Devamını oku" sayfaları da gizli açılsın.
        if let Some(path) = object
            .get("custom_id")
            .and_then(Value::as_str)
            .and_then(|id| id.strip_prefix("rtext:0:a:"))
        {
            let id = format!("{}0:s:{path}", pager::TEXT_CUSTOM_ID_PREFIX);
            object.insert("custom_id".to_string(), Value::String(id));
        }
        if object.contains_key("media") {
            object.insert("spoiler".to_string(), Value::Bool(true));
        }
        for child in object.values_mut() {
            apply_spoiler_to_value(child);
        }
    } else if let Some(array) = value.as_array_mut() {
        for child in array {
            apply_spoiler_to_value(child);
        }
    }
}

/// Yüklenen dosyalar `attachment://<dosya adı>` ile referans verildiği için
/// payload'da dosya listesi (id + ad) bulunmak zorundadır.
fn attachments_json(resolved: &ResolvedMedia) -> Value {
    Value::Array(
        resolved
            .attachments
            .iter()
            .enumerate()
            .map(|(id, file)| json!({"id": id, "filename": file.filename}))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::components::{CONTAINER, SEPARATOR};
    use crate::converters::builtin::{Author, LinkPreview, Media, MediaKind, Stats, Translation};
    use crate::settings::EngineSettings;

    fn image(url: &str) -> Media {
        Media {
            alt: None,
            kind: MediaKind::Image,
            url: url.to_string(),
            poster: None,
            width: None,
            height: None,
            duration: None,
        }
    }

    fn video(url: &str, poster: &str) -> Media {
        Media {
            alt: None,
            kind: MediaKind::Video,
            url: url.to_string(),
            poster: Some(poster.to_string()),
            width: Some(1280),
            height: Some(720),
            duration: Some(12),
        }
    }

    fn sample_post() -> BuiltinPost {
        let mut post = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/kullanici/status/1",
            Author::new("Culture Base", "Culture3ase"),
        );
        post.text = "merhaba dünya".to_string();
        post.author.verified = true;
        post.author.profile_url = Some("https://x.com/Culture3ase".to_string());
        post.created_at = Some(1_714_998_896);
        post.stats = Stats {
            replies: 6,
            reposts: 27,
            likes: 386,
            quotes: 0,
            views: Some(12_300),
        };
        post
    }

    fn options() -> RenderOptions {
        RenderOptions::from_engine(&EngineSettings::default(), "twitter")
    }

    fn emojis() -> EmojiSettings {
        EmojiSettings::default()
    }

    fn card<'a>(
        post: &'a BuiltinPost,
        options: &'a RenderOptions,
        resolved: &'a ResolvedMedia,
        emojis: &'a EmojiSettings,
    ) -> V2Card<'a> {
        V2Card {
            post,
            options,
            resolved,
            emojis,
            spoiler: false,
            sender: None,
            user_comment: None,
            impersonation: None,
            allowed_mentions: None,
        }
    }

    /// Kart, bileşen listesindeki `Container` bileşenidir (kullanıcı notu varsa üstünde
    /// düz metin bileşeni bulunur, bu yüzden sabit indeks kullanılmaz).
    fn container(payload: &Value) -> &Value {
        payload["components"]
            .as_array()
            .expect("bileşen listesi")
            .iter()
            .find(|component| component["type"] == CONTAINER)
            .expect("kart (container) bileşeni")
    }

    /// Kartın **dışındaki** (container dışı) üst düzey bileşenler.
    fn top_level(payload: &Value) -> Vec<String> {
        payload["components"]
            .as_array()
            .expect("bileşen listesi")
            .iter()
            .filter(|component| component["type"] == TEXT_DISPLAY)
            .map(|component| component["content"].as_str().unwrap().to_string())
            .collect()
    }

    fn components(payload: &Value) -> &Vec<Value> {
        container(payload)["components"]
            .as_array()
            .expect("bileşen listesi")
    }

    #[test]
    fn hidden_custom_card_opens_its_text_pages_hidden() {
        let mut tree = vec![components::row(vec![components::action_button(
            "Devamını oku",
            "rtext:0:a:news/app/1/view/2",
            false,
        )])];
        apply_spoiler_to_components(&mut tree);
        assert_eq!(
            tree[0]["components"][0]["custom_id"],
            "rtext:0:s:news/app/1/view/2"
        );
    }

    #[test]
    fn custom_card_buttons_sit_below_the_container() {
        let mut post = sample_post();
        let row = json!({"type": 1, "components": [{"type": 2, "style": 5, "label": "Aç", "url": "https://x"}]});
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: None,
            components: vec![json!({"type": TEXT_DISPLAY, "content": "kart"})],
            accent_color: None,
            video_components: None,
            buttons: vec![row.clone()],
        });
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let top = payload["components"].as_array().unwrap();
        assert_eq!(top[top.len() - 2]["type"], CONTAINER);
        assert_eq!(top[top.len() - 1], row);
    }

    #[test]
    fn embed_card_is_a_classic_message_with_button_and_comment() {
        let mut post = sample_post();
        let row = json!({"type": 1, "components": [{"type": 2, "style": 5, "label": "Aç", "url": "https://x"}]});
        let embed = json!({
            "title": "Ürün", "description": "# 10 TL", "thumbnail": {"url": "https://x/a.jpg"},
            "author": {"name": "Mağaza · Marka"}, "footer": {"text": "satıcı X"},
            "fields": [{"name": "Renk", "value": "Siyah", "inline": true}],
        });
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: Some(embed.clone()),
            components: Vec::new(),
            accent_color: None,
            video_components: None,
            buttons: vec![row.clone()],
        });
        let (options, emojis) = (options(), emojis());
        let resolved = ResolvedMedia::default();
        let mut c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(" bak buna ");
        let payload = build_payload(&c);
        assert!(payload.get("flags").is_none(), "V2 bayrağı yok");
        assert_eq!(payload["embeds"], json!([embed]));
        assert_eq!(payload["components"], json!([row]));
        assert_eq!(payload["content"], "bak buna");

        // Spoiler: görsel atılır, başlık ve metin `||…||` içinde; önbellekteki kart değişmez.
        c.spoiler = true;
        let hidden = build_payload(&c);
        let e = &hidden["embeds"][0];
        for key in ["thumbnail", "title", "author", "footer", "fields"] {
            assert!(e.get(key).is_none(), "{key} gizli kartta kalmamalı");
        }
        assert_eq!(e["description"], "||**Ürün**\n10 TL\nRenk: Siyah||");
        assert_eq!(post.custom_card.as_ref().unwrap().embed, Some(embed));

        // 2000 karakteri aşan not kesilmez: kartın üstünde ayrı embed olur.
        c.spoiler = false;
        let long = "a".repeat(2500);
        c.user_comment = Some(&long);
        let payload = build_payload(&c);
        assert!(payload.get("content").is_none());
        assert_eq!(payload["embeds"][0]["description"], long);
        assert_eq!(payload["embeds"][1]["title"], "Ürün");
    }

    #[test]
    fn sensitive_custom_card_hides_text_and_media_without_mutating_source_card() {
        let mut post = sample_post();
        let source_components = vec![json!({
            "type": SECTION,
            "components": [{"type": TEXT_DISPLAY, "content": "Spotify başlık"}],
            "accessory": {"type": THUMBNAIL, "media": {"url": "https://cdn/cover.jpg"}}
        })];
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: None,
            buttons: Vec::new(),
            components: source_components.clone(),
            accent_color: None,
            video_components: None,
        });
        post.sensitive = true;
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let container = container(&payload);
        let section = &container["components"][0];
        assert_eq!(section["components"][0]["content"], "||Spotify başlık||");
        assert_eq!(section["accessory"]["spoiler"], true);
        assert_eq!(
            post.custom_card.as_ref().unwrap().components,
            source_components,
            "cached custom card is not mutated"
        );
    }

    #[test]
    fn custom_card_plays_attached_video_below_its_section_only() {
        let mut post = sample_post();
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: None,
            buttons: Vec::new(),
            components: vec![
                json!({"type": SECTION, "components": [], "accessory": {}}),
                json!({"type": SEPARATOR}),
            ],
            accent_color: None,
            video_components: None,
        });
        let options = options();
        let emojis = emojis();

        // Uzak bağlantı (Spotify'da MP3) galeriye girmez.
        let remote_only = ResolvedMedia {
            video_link: Some("https://p.scdn.co/mp3-preview/abc".to_string()),
            ..ResolvedMedia::default()
        };
        let payload = build_payload(&card(&post, &options, &remote_only, &emojis));
        assert!(gallery_urls(&payload).is_empty());

        // Twitch klibi dosya eklenene dek imzalı MP4 adresiyle oynar.
        let mut twitch = post.clone();
        twitch.platform = Platform::Twitch;
        let signed = ResolvedMedia {
            video_link: Some("https://cdn/720/index.mp4?sig=a&token=b".to_string()),
            ..ResolvedMedia::default()
        };
        let payload = build_payload(&card(&twitch, &options, &signed, &emojis));
        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn/720/index.mp4?sig=a&token=b"]
        );

        let attached = ResolvedMedia {
            attached_video: Some("attachment://spotify-preview.mp4".to_string()),
            ..remote_only.clone()
        };
        let payload = build_payload(&card(&post, &options, &attached, &emojis));
        let children = container(&payload)["components"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(children[0]["type"], SECTION);
        assert_eq!(children[1]["type"], MEDIA_GALLERY);
        assert_eq!(children[2]["type"], SEPARATOR);
        assert_eq!(
            gallery_urls(&payload),
            vec!["attachment://spotify-preview.mp4"]
        );

        // Kart video için ayrı düzen verdiyse o kullanılır; galeri ilk bileşenin altına girer.
        post.custom_card.as_mut().unwrap().video_components =
            Some(vec![json!({"type": TEXT_DISPLAY, "content": "kompakt"})]);
        let payload = build_payload(&card(&post, &options, &attached, &emojis));
        let children = container(&payload)["components"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0]["content"], "kompakt");
        assert_eq!(children[1]["type"], MEDIA_GALLERY);
        let payload = build_payload(&card(&post, &options, &remote_only, &emojis));
        assert_eq!(
            container(&payload)["components"][0]["type"],
            SECTION,
            "video yoksa kompakt düzen kullanılmaz"
        );

        // Hassas gönderide galeri öğesi de spoiler olur.
        post.sensitive = true;
        let payload = build_payload(&card(&post, &options, &attached, &emojis));
        assert_eq!(
            container(&payload)["components"][1]["items"][0]["spoiler"],
            true
        );
    }

    fn texts(payload: &Value) -> Vec<String> {
        let mut out = Vec::new();
        for component in components(payload) {
            if component["type"] == TEXT_DISPLAY {
                out.push(component["content"].as_str().unwrap().to_string());
            } else if component["type"] == SECTION
                && let Some(arr) = component["components"].as_array()
            {
                for c in arr {
                    if c["type"] == TEXT_DISPLAY {
                        out.push(c["content"].as_str().unwrap().to_string());
                    }
                }
            }
        }
        out
    }

    fn gallery_urls(payload: &Value) -> Vec<String> {
        components(payload)
            .iter()
            .find(|component| component["type"] == MEDIA_GALLERY)
            .map(|gallery| {
                gallery["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|item| item["media"]["url"].as_str().unwrap().to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn card_is_a_container_without_accent_colour() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert_eq!(payload["flags"], COMPONENTS_V2_FLAG);
        assert_eq!(container(&payload)["type"], CONTAINER);
        assert!(
            container(&payload).get("accent_color").is_none(),
            "sol renkli çubuk kaldırıldı: {}",
            container(&payload)
        );
        assert!(
            payload.get("content").is_none(),
            "v2 mesajlarında content kullanılmaz"
        );
        assert_eq!(payload["attachments"], json!([]));
    }

    #[test]
    fn author_line_matches_the_x_layout() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        // Ad kalın, kullanıcı adı normal ağırlıkta (X arayüzündeki hiyerarşi).
        assert_eq!(
            texts(&payload)[0],
            "**Culture Base** <:verified:1553709836859084841> [@Culture3ase](https://x.com/Culture3ase)"
        );
        // Avatar/görsel bileşeni (Section/Thumbnail) kullanılmaz
        assert!(
            !components(&payload)
                .iter()
                .any(|c| c["type"] == 9 || c["type"] == 11),
            "yazar satırında section/thumbnail olmamalı"
        );
    }

    #[test]
    fn cached_avatar_sits_before_the_name_only_on_visible_cards() {
        // Önbellek süreç geneli: başka testleri etkilememek için yalnızca bu testin adresi.
        let mut post = sample_post();
        post.author.avatar = Some("https://pbs.twimg.com/profile_images/9/avatar_test.jpg".into());
        super::super::avatar_emoji::remember(post.author.avatar.as_deref().unwrap(), 42);
        let (options, emojis) = (options(), emojis());
        let render = |post: &BuiltinPost| {
            let payload = build_payload(&card(post, &options, &ResolvedMedia::default(), &emojis));
            texts(&payload)[0].clone()
        };
        assert!(render(&post).starts_with("<:xav_"), "{}", render(&post));
        assert!(render(&post).contains(":42> **Culture Base**"));
        post.sensitive = true;
        assert!(
            !render(&post).contains("<:xav_"),
            "gizli kartta avatar olmamalı"
        );
    }

    #[test]
    fn underscored_usernames_stay_clean_in_the_author_line() {
        // Regresyon: `_` kaçırıldığında kart `world\_record\_egg` yazıyordu (kullanıcı adında
        // olmayan `\`). Discord kelime içi `_`yi vurgu saymadığı için kaçış gerekmez.
        let mut post = sample_post();
        post.author.name = "Just An Egg".to_string();
        post.author.handle = "world_record_egg".to_string();
        post.author.profile_url = Some("https://x.com/world_record_egg".to_string());

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let author = texts(&payload)[0].clone();

        assert!(
            author.contains("world_record_egg"),
            "kullanıcı adı: {author}"
        );
        assert!(
            !author.contains('\\'),
            "kullanıcı adında kaçış karakteri görünmemeli: {author}"
        );
    }

    #[test]
    fn author_line_omits_verified_marker_and_link_when_missing() {
        let mut post = sample_post();
        post.author.verified = false;
        post.author.profile_url = None;

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        assert_eq!(texts(&payload)[0], "**Culture Base** @Culture3ase");
    }

    #[test]
    fn long_note_shrinks_reddit_body_instead_of_being_cut() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("u/a", "a"),
        );
        post.title = Some("Başlık".into());
        post.text = "gövde ".repeat(320); // ~1900 karakter, varsayılan sınırın altında
        let note = "not ".repeat(500); // 2000 karakter
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let mut c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(&note);
        let payload = build_payload(&c);

        assert_eq!(
            top_level(&payload),
            vec![note.trim().to_string()],
            "not kesilmemeli"
        );
        let has_button = payload
            .to_string()
            .contains(&format!("\"custom_id\":\"{}", pager::TEXT_CUSTOM_ID_PREFIX));
        assert!(has_button, "kısalan gövdenin devamı okunabilmeli");
    }

    #[test]
    fn long_parent_quote_shrinks_reply_body_with_button() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/def/",
            Author::new("u/a", "a"),
        );
        post.text = "yanıt ".repeat(400); // ~2400 karakter, varsayılan sınırın altında
        let mut parent = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/ust/",
            Author::new("u/b", "b"),
        );
        parent.text = "üst ".repeat(600); // tek paragraf, ~2400 karakter
        post.quote = Some(Box::new(parent));
        let mut options = options();
        options.show_quote = true;
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let children = components(&payload);
        let at = children
            .iter()
            .position(|c| {
                c["content"]
                    .as_str()
                    .is_some_and(|t| t.starts_with("yanıt"))
            })
            .unwrap();
        assert_eq!(
            more_button(&children[at + 1])["custom_id"],
            "rtext:0:a:comments/abc/_/def",
            "kısalan yanıtın devamı okunabilmeli"
        );
    }

    #[test]
    fn user_comment_is_sent_above_the_card_like_a_user_message() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        let mut card = card(&post, &options, &resolved, &emojis);
        card.user_comment = Some("  şuna bak\nmükemmel  ");
        let payload = build_payload(&card);

        // Kullanıcı metni kartın **dışında**, en üstte ve alıntı bloğuna (`>`) çevrilmeden durur.
        assert_eq!(top_level(&payload), vec!["şuna bak\nmükemmel".to_string()]);
        assert_eq!(
            payload["components"][0]["type"], TEXT_DISPLAY,
            "kullanıcı metni kartın üstünde olmalı"
        );
        assert_eq!(
            payload["components"][1]["type"], CONTAINER,
            "kart kullanıcı metninin altında olmalı"
        );
        assert!(
            !texts(&payload).iter().any(|text| text.contains("şuna bak")),
            "kullanıcı metni kartın içine konmaz: {:?}",
            texts(&payload)
        );
    }

    #[test]
    fn card_stays_alone_when_the_user_wrote_nothing() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert!(
            top_level(&payload).is_empty(),
            "yorum yoksa üstte metin bileşeni olmaz"
        );
        assert_eq!(
            payload["components"].as_array().unwrap().len(),
            1,
            "yalnızca kart"
        );
    }

    #[test]
    fn text_metrics_and_meta_lines_are_inside_the_card() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        let texts = texts(&payload);
        assert!(
            texts.iter().any(|t| t == "merhaba dünya"),
            "gönderi metni: {texts:?}"
        );

        assert!(
            texts.iter().any(|t| t
                == "-# <:comment:1553712370302451782> 6  <:rt:1553712344939495424> 27  <:like:1553712395057365102> 386  <:metric:1553712416242798712> 12.3K"),
            "metrik satırı: {texts:?}"
        );

        let meta = texts.last().expect("son satır");
        assert_eq!(
            meta,
            "-# <:twitterx:1476614201207292035> • <t:1714998896:R> • [Link](https://x.com/kullanici/status/1)"
        );
        assert!(
            !meta.contains("Botgek"),
            "kart marka satırı içermemeli: {meta}"
        );
        assert!(!meta.contains("<https://"), "link hilesi olmamalı: {meta}");
    }

    #[test]
    fn twitter_community_note_matches_the_readers_context_layout() {
        let mut post = sample_post();
        // Notun kendi boş satırı ("aralarda > karakteri" hatasının kaynağı) dahil edilir.
        post.community_note = Some(
            "İlk satır.\n\nİkinci satır: https://example.com/note\n   \nÜçüncü satır.".to_string(),
        );
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let notes: Vec<String> = texts(&payload)
            .into_iter()
            .filter(|text| text.contains("Readers added context"))
            .collect();
        assert_eq!(
            notes.len(),
            1,
            "tek topluluk notu bileşeni olmalı: {notes:?}"
        );
        let note = &notes[0];
        assert_eq!(
            note,
            "> 👥 **Readers added context**\n> İlk satır.\n> İkinci satır: https://example.com/note\n> Üçüncü satır."
        );
        // Çıplak `>` ve boş alıntı satırı **üretilmez**: Discord bunları kartta fazladan `>`
        // işareti / ayrı boş şerit olarak çiziyordu (bkz. `quote_component` ile aynı kural).
        assert!(
            !note.lines().any(|line| line.trim() == ">"),
            "çıplak/boş alıntı satırı üretilmemeli: {note}"
        );
        // Notun tamamı tek blok alıntı kalır (satırların hepsi `> ` ile başlar).
        assert!(
            note.lines().all(|line| line.starts_with("> ")),
            "notun tamamı blok alıntı olmalı: {note}"
        );
    }

    #[test]
    fn non_twitter_community_note_keeps_the_existing_layout() {
        let mut post = sample_post();
        post.platform = Platform::Reddit;
        post.community_note = Some("Reddit notu\nİkinci satır".to_string());
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert!(
            texts(&payload)
                .iter()
                .any(|text| text == "-# 🔎 Topluluk Notu\nReddit notu\nİkinci satır")
        );
    }

    #[test]
    fn metrics_and_timestamp_follow_the_settings() {
        let post = sample_post();
        let quiet = RenderOptions {
            show_metrics: false,
            show_timestamp: false,
            ..options()
        };
        let emojis = emojis();
        let payload = build_payload(&card(&post, &quiet, &ResolvedMedia::default(), &emojis));
        let texts = texts(&payload);

        assert!(
            !texts.iter().any(|t| t.contains("<:comment:")),
            "metrik kapalı: {texts:?}"
        );
        assert_eq!(
            texts.last().unwrap(),
            "-# <:twitterx:1476614201207292035> • [Link](https://x.com/kullanici/status/1)"
        );
    }

    #[test]
    fn reddit_title_precedes_body_and_escapes_markdown() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/comments/abc/",
            Author::new("reddituser", ""),
        );
        post.title = Some("  Kulaklık **önerisi** [link]  ".to_string());
        post.text = "Gövde metni".to_string();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let lines = texts(&payload);
        assert_eq!(
            lines[1],
            "### Kulaklık \\*\\*önerisi\\*\\* \\[link\\]\nGövde metni"
        );
    }

    #[test]
    fn reddit_title_respects_sensitive_and_user_spoilers() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/comments/abc/",
            Author::new("reddituser", ""),
        );
        post.title = Some("Başlık || metin".to_string());
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        for (sensitive, spoiler) in [(true, false), (false, true)] {
            post.sensitive = sensitive;
            let mut card = card(&post, &options, &resolved, &emojis);
            card.spoiler = spoiler;
            let payload = build_payload(&card);
            assert_eq!(texts(&payload)[1], r"||**Başlık \|\| metin**||");
        }
    }

    #[test]
    fn absent_reddit_titles_and_other_platforms_keep_the_existing_layout() {
        let mut post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let original = build_payload(&card(&post, &options, &resolved, &emojis));
        post.title = Some("Başka platform başlığı".to_string());
        assert_eq!(
            build_payload(&card(&post, &options, &resolved, &emojis)),
            original
        );
        post.platform = Platform::Reddit;
        post.title = None;
        let without_title = build_payload(&card(&post, &options, &resolved, &emojis));
        for title in ["", " \n\t "] {
            post.title = Some(title.to_string());
            assert_eq!(
                build_payload(&card(&post, &options, &resolved, &emojis)),
                without_title
            );
        }
    }

    #[test]
    fn reddit_uses_its_own_emoji_and_extra_label() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("rustfan", "rustfan"),
        );
        post.text = "reddit gönderisi".to_string();
        post.extra_label = Some("r/rust • 128 yorum".to_string());
        post.stats = Stats {
            replies: 128,
            reposts: 0,
            likes: 42,
            quotes: 0,
            views: None,
        };

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let meta = texts(&payload).last().unwrap().clone();

        assert!(
            meta.contains("<:reddit:1558112156195495956>"),
            "Reddit kendi emojisini kullanmalı: {meta}"
        );
        // Topluluk etiketi (r/alt • flair) **üst satıra** taşındı: alt bilgide tekrarlanmaz.
        assert!(
            !meta.contains("r/rust • 128 yorum"),
            "ek bilgi üst satırda olmalı, alt bilgide tekrarlanmamalı: {meta}"
        );
        assert!(
            !meta.contains("twitter:"),
            "X emojisi kullanılmamalı: {meta}"
        );
        assert!(
            meta.contains("[Link]("),
            "gönderi bağlantısı korunur: {meta}"
        );
        // Üst satır: `r/alt • flair • Posted by u/kullanici` (yerleşik Reddit önizlemesi düzeni).
        assert_eq!(
            texts(&payload)[0],
            "-# **[r/rust](https://www.reddit.com/r/rust)** • 128 yorum • Posted by u/rustfan"
        );
        // Metrikler: oy önce, yorum sonra; aşağı oy gösterilmez (yerleşik düzen).
        assert!(texts(&payload).iter().any(|line| line
            == "-# <:upvote:1558392173311823973> 42 upvotes • <:redditcomments:1558393193018564718> 128 comments"));
    }

    #[test]
    fn reddit_header_links_only_real_subreddits() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/1",
            Author::new("u/rustfan", ""),
        );
        post.extra_label = Some("Yanıt • u/biri".to_string());
        assert_eq!(
            reddit_header_body(&post),
            "**Yanıt** • u/biri • Posted by u/rustfan"
        );
        post.extra_label = Some("r/a](https://kötü) • x".to_string());
        assert!(
            reddit_header_body(&post).starts_with("**r/a](https://kötü)**"),
            "geçersiz ad bağlantıya konmaz"
        );
    }

    #[test]
    fn reddit_external_link_line_is_compact_and_carries_no_image() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/GlobalOffensive/comments/abc/x/",
            Author::new("walk3", "walk3"),
        );
        post.title = Some("Release Note for 3/8/2024".to_string());
        post.extra_label = Some("r/GlobalOffensive".to_string());
        post.link_preview = Some(LinkPreview {
            url: "https://blog.counter-strike.net/index.php/2024/03/steam-event/".to_string(),
            title: Some("Steam event".to_string()),
            description: None,
            image: None,
            site_name: Some("Counter-Strike.net".to_string()),
        });

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let lines = texts(&payload);

        assert!(
            lines.iter().any(|line| line
                == "**[Counter-Strike.net | Steam event](https://blog.counter-strike.net/index.php/2024/03/steam-event/)**"),
            "harici bağlantı tek satırda gösterilmeli: {lines:?}"
        );
        // Site adı ayrı satırda tekrarlanmaz ve link satırı görsel galerisi üretmez.
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("-# Counter-Strike.net")),
            "site adı ayrı satırda olmamalı: {lines:?}"
        );
        assert!(
            !components(&payload)
                .iter()
                .any(|component| component["type"] == MEDIA_GALLERY),
            "link satırı görsel yuvası/galerisi üretmemeli"
        );
    }

    #[test]
    fn every_platform_uses_the_bold_header_line() {
        let options = options();
        let emojis = emojis();
        for platform in [
            Platform::Twitter,
            Platform::TikTok,
            Platform::Instagram,
            // Reddit'in üst satırı bilinçli olarak küçüktür (bkz. `reddit_header_links_the_profile`).
            Platform::Bluesky,
            Platform::Spotify,
            Platform::Twitch,
            Platform::Pixiv,
            Platform::Tumblr,
            Platform::Facebook,
            Platform::YouTube,
        ] {
            let post = BuiltinPost::new(
                platform,
                "https://example.com/gonderi",
                Author::new("Ad", "kullanici"),
            );
            let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
            let header = texts(&payload).first().cloned().unwrap_or_default();
            // Yazar adı **kalın** başlar (dolgu satırları `-# ` ile ayrı kalır).
            assert!(
                header.starts_with("**Ad**"),
                "{platform:?} üst satırı kalın adla başlamalı: {header}"
            );
            assert!(
                !header.starts_with("-# "),
                "{platform:?} üst satırı soluk olmamalı: {header}"
            );
        }
    }

    #[test]
    fn reddit_header_links_the_profile_and_stays_bold() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("u/rustfan", ""),
        );
        post.extra_label = Some("r/rust".to_string());
        post.author.profile_url = Some("https://www.reddit.com/user/rustfan".to_string());

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert_eq!(
            texts(&payload)[0],
            "-# **[r/rust](https://www.reddit.com/r/rust)** • Posted by [u/rustfan](https://www.reddit.com/user/rustfan)"
        );
    }

    #[test]
    fn reddit_metrics_respect_zero_counts_and_settings() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("rustfan", "rustfan"),
        );
        let mut options = options();
        let emojis = emojis();

        assert_eq!(metrics_line(&post, &options, &emojis), None);
        post.stats.likes = 42;
        assert_eq!(
            metrics_line(&post, &options, &emojis).as_deref(),
            Some("-# <:upvote:1558392173311823973> 42 upvotes")
        );
        post.stats.replies = 128;
        assert_eq!(
            metrics_line(&post, &options, &emojis).as_deref(),
            Some(
                "-# <:upvote:1558392173311823973> 42 upvotes • <:redditcomments:1558393193018564718> 128 comments"
            )
        );
        post.stats.likes = 0;
        assert_eq!(
            metrics_line(&post, &options, &emojis).as_deref(),
            Some("-# <:redditcomments:1558393193018564718> 128 comments")
        );
        post.stats.likes = 1;
        post.stats.replies = 1;
        assert_eq!(
            metrics_line(&post, &options, &emojis).as_deref(),
            Some(
                "-# <:upvote:1558392173311823973> 1 upvote • <:redditcomments:1558393193018564718> 1 comment"
            )
        );
        post.stats.likes = 42;
        options.show_metrics = false;
        assert_eq!(metrics_line(&post, &options, &emojis), None);
    }

    #[test]
    fn bluesky_uses_its_own_platform_emoji() {
        let post = BuiltinPost::new(
            Platform::Bluesky,
            "https://bsky.app/profile/alice.bsky.social/post/3k6abc",
            Author::new("alice", "alice"),
        );
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert_eq!(
            texts(&payload).last().unwrap(),
            "-# <:bluesky:1558392427729920100> • [Link](https://bsky.app/profile/alice.bsky.social/post/3k6abc)"
        );
    }

    /// Emojisi olmayan platformlarda (TikTok/Spotify) platform **adı** yazılır.
    #[test]
    fn platforms_without_an_emoji_use_their_name() {
        let mut post = BuiltinPost::new(
            Platform::TikTok,
            "https://www.tiktok.com/@alice/video/123",
            Author::new("alice", "alice"),
        );
        post.text = "tiktok gönderisi".to_string();
        post.extra_label = Some("3 yanıt".to_string());

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let meta = texts(&payload).last().unwrap().clone();

        assert!(meta.contains("TikTok"), "platform adı: {meta}");
        assert!(meta.contains("3 yanıt"), "ek bilgi: {meta}");
        assert!(
            !meta.contains("twitter:"),
            "X emojisi kullanılmamalı: {meta}"
        );
    }

    #[test]
    fn translation_note_is_inline_code_next_to_the_timestamp() {
        let mut post = sample_post();
        post.translation = Some(Translation {
            source: Some("pt".to_string()),
        });
        post.created_at = Some(1_714_998_896);

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let meta = texts(&payload).last().unwrap().clone();

        // Tek satır: platform emojisi en solda, saat ve hemen yanında **kod biçimli** çeviri
        // notu (`Portekizce'den çevrildi`). Blok alıntı kullanılmaz.
        assert!(
            meta.starts_with(
                "-# <:twitterx:1476614201207292035> • <t:1714998896:R> • `Portekizce'den çevrildi`"
            ),
            "çeviri notu satır içi kod olarak saatin yanında olmalı: {meta}"
        );
        assert!(
            !meta.contains("\n> "),
            "çeviri notu blok alıntı olmamalı: {meta}"
        );
        assert!(
            !meta.contains("<:translation:"),
            "çeviri emojisi artık kullanılmamalı: {meta}"
        );
    }

    #[test]
    fn unicode_fallbacks_are_used_when_custom_emojis_are_empty() {
        let mut post = sample_post();
        let options = options();
        let emojis = EmojiSettings {
            verified: String::new(),
            replies: String::new(),
            reposts: String::new(),
            likes: String::new(),
            views: String::new(),
            translation: String::new(),
            twitter: String::new(),
            instagram: String::new(),
            reddit: String::new(),
            quote: String::new(),
        };
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let lines = texts(&payload);

        assert_eq!(
            lines[0],
            "**Culture Base** ☑ [@Culture3ase](https://x.com/Culture3ase)"
        );
        assert!(
            lines.iter().any(|t| t.contains("💬 6")),
            "metrik: {lines:?}"
        );
        assert!(
            lines.last().unwrap().contains("Twitter • <t:"),
            "platform adı: {:?}",
            lines.last()
        );

        // Emoji kapalıysa yalnızca istatistik alanları ile çeviri notu Unicode'a düşer
        post.translation = Some(Translation { source: None });
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        assert!(texts(&payload).last().unwrap().contains("Çevrildi"));
    }

    #[test]
    fn attached_video_plays_inside_the_gallery() {
        let mut post = sample_post();
        post.media = vec![video("https://cdn/v1.mp4", "https://cdn/poster.jpg")];

        let resolved = ResolvedMedia {
            attachments: vec![serenity::all::CreateAttachment::bytes(
                vec![1, 2, 3],
                "video.mp4",
            )],
            attached_video: Some("attachment://video.mp4".to_string()),
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert_eq!(gallery_urls(&payload), vec!["attachment://video.mp4"]);
        assert_eq!(
            payload["attachments"],
            json!([{"id": 0, "filename": "video.mp4"}]),
            "yüklenen dosya payload'da listelenmeli"
        );

        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "video kart içindeyse link gerekmez: {meta}"
        );
    }

    #[test]
    fn remote_video_is_shown_once_inside_the_gallery() {
        let mut post = sample_post();
        post.media = vec![video("https://cdn/v1.mp4", "https://cdn/poster.jpg")];

        let resolved = ResolvedMedia {
            video_link: Some("https://cdn/v1.mp4".to_string()),
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn/v1.mp4"],
            "galeri kapak + video olarak iki öğe göstermemeli (yan yana çıkıyordu)"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "video kart içinde oynadığı için ayrı açma bağlantısı eklenmez: {meta}"
        );
        assert!(
            !meta.contains("🎬"),
            "video açma işareti kullanılmamalı: {meta}"
        );
    }

    #[test]
    fn reply_context_sits_above_the_author_line() {
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        // Kendi ipliğinin devamı: üstte bağlam satırı, konum alt bilgide `🧵 2/4`.
        let mut post = sample_post();
        post.reply_to = Some(Box::new(BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/Culture3ase/status/0",
            Author::new("Culture3ase", "Culture3ase"),
        )));
        post.thread_position = Some((2, 4));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let all = texts(&payload);
        assert_eq!(
            all[0],
            "-# ╭ Thread'in devamı · [önceki gönderi](https://x.com/Culture3ase/status/0)"
        );
        assert!(all[1].starts_with("**Culture Base**"), "{all:?}");
        let meta = all.last().unwrap();
        assert!(
            meta.starts_with("-# <:twitterx:1476614201207292035> • 🧵 2/4 • "),
            "{meta}"
        );
        post.thread_position = Some((1, 1));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        assert!(!texts(&payload).last().unwrap().contains('🧵'));

        // Başkasına yanıt: üst gönderinin metni küçük yazıyla, kısaltılmış.
        let mut parent = BuiltinPost::new(
            Platform::Bluesky,
            "https://bsky.app/profile/ust.bsky.social/post/1",
            Author::new("Üst", "ust.bsky.social"),
        );
        parent.text = "bir\n\n> iki\nüç\ndört".to_string();
        parent.media = vec![image("https://cdn/p.jpg")];
        post.reply_to = Some(Box::new(parent));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        assert_eq!(
            components(&payload)[0]["content"],
            "-# ╭ [Yanıtlanan](https://bsky.app/profile/ust.bsky.social/post/1): **Üst** @ust.bsky.social\n\
             -# bir\n\
             -# \\> iki\n\
             -# üç … 🖼️"
        );

        // Gizli kartta üst gönderinin metni gösterilmez.
        post.sensitive = true;
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let context = components(&payload)[0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(context.lines().count(), 1, "{context}");
    }

    #[test]
    fn plain_text_line_markers_are_escaped_but_reddit_markdown_is_kept() {
        assert_eq!(
            escape_block_markers("> alıntı\n# başlık\n#etiket\n-# küçük\nnormal"),
            "\\> alıntı\n\\# başlık\n#etiket\n\\-# küçük\nnormal"
        );

        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("u/a", "a"),
        );
        // Açık kartta tüm metin bütçesi kullanılır; bütçeyi aşan gövde kesilir ve düğme alır.
        post.text = format!("> alıntı\n\n{}", "uzun ".repeat(900));
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload)[1].clone();
        assert!(body.starts_with("> alıntı"), "{body}");
        assert!(body.chars().count() <= REDDIT_PREVIEW_CHARS, "{body}");
        // Devamı Reddit'e gitmeden okunur: gövdenin altındaki açılır bölümde, sonunda düğmeyle.
        let children = components(&payload);
        let at = children
            .iter()
            .position(|c| c["content"].as_str() == Some(body.as_str()))
            .unwrap();
        let more = &children[at + 1];
        assert_eq!(more["type"], components::COLLAPSIBLE);
        let tail = more["items"][0]["components"][0]["content"]
            .as_str()
            .unwrap();
        assert!(tail.ends_with('…') && !tail.contains("]("), "{tail}");
        let button = more_button(more);
        assert_eq!(button["label"], "Devamını oku");
        assert_eq!(button["custom_id"], "rtext:0:a:comments/abc");
    }

    /// Açılır bölümün sonundaki "Devamını oku" düğmesi.
    fn more_button(collapsible: &Value) -> &Value {
        let inside = collapsible["items"][0]["components"].as_array().unwrap();
        &inside.last().unwrap()["components"][0]
    }

    #[test]
    fn own_media_sits_above_the_quote() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/own.jpg")];
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "alıntı".to_string();
        post.quote = Some(Box::new(quote));
        let resolved = ResolvedMedia {
            images: vec!["https://cdn/own.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let all = components(&payload);
        let gallery = all.iter().position(|c| c["type"] == MEDIA_GALLERY).unwrap();
        let quote = all
            .iter()
            .position(|c| c["content"].as_str().is_some_and(|t| t.starts_with("> **")))
            .unwrap();
        assert!(gallery < quote, "gönderinin görseli alıntıdan önce gelmeli");
        assert_eq!(all[gallery - 1]["content"], post.text.as_str());
    }

    #[test]
    fn long_quotes_skip_blank_lines_and_end_with_an_ellipsis() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = (1..=9)
            .map(|n| format!("satır {n}\n\n"))
            .collect::<Vec<_>>()
            .concat();
        post.quote = Some(Box::new(quote));
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .unwrap();
        let lines: Vec<&str> = quote_text.lines().collect();
        assert_eq!(lines.len(), 1 + QUOTE_LINES + 1, "{quote_text}");
        assert_eq!(lines[1], "> satır 1");
        assert_eq!(*lines.last().unwrap(), "> …");
    }

    #[test]
    fn hidden_quote_stays_a_blockquote_with_the_spoiler_inside() {
        let mut post = sample_post();
        post.sensitive = true;
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "birinci\nikinci".to_string();
        post.quote = Some(Box::new(quote));
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));
        // Alıntı gövdeye katılmaz: başlığı ikinci bir yazar satırı gibi okunuyordu.
        assert_eq!(all[1], "||merhaba dünya||");
        let quote = &all[2];
        assert!(quote.starts_with("> ||**Diğer**"), "{quote}");
        assert!(quote.ends_with("\n> birinci\n> ikinci||"), "{quote}");

        // Küçük görselli iç içe alıntı da `> ||` biçimindedir; `||>` alıntı çizmez.
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/ucuncu/status/3",
            Author::new("Üçüncü", "ucuncu"),
        );
        inner.text = "orijinal".to_string();
        inner.media = vec![image("https://cdn/inner.jpg")];
        post.quote.as_mut().unwrap().quote = Some(Box::new(inner));
        let resolved = ResolvedMedia {
            images: vec!["https://cdn/inner.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));
        assert!(
            all.iter()
                .all(|text| !text.lines().any(|line| line.starts_with("||>"))),
            "{all:?}"
        );
    }

    #[test]
    fn metadata_only_post_does_not_repeat_platform_or_self_link() {
        let mut post = BuiltinPost::new(
            Platform::Tumblr,
            "https://www.tumblr.com/blog/1",
            Author::new("Tumblr", ""),
        );
        post.link_preview = Some(super::super::LinkPreview {
            url: post.url.clone(),
            title: Some("Başlık".into()),
            description: Some("Açıklama".into()),
            image: None,
            site_name: Some("Tumblr".into()),
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));

        assert_eq!(all[0], "**Başlık**\n> Açıklama");
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all[1].starts_with("-# Tumblr • "), "{all:?}");
    }

    #[test]
    fn handle_only_author_is_not_repeated() {
        let mut post = BuiltinPost::new(
            Platform::Tumblr,
            "https://www.tumblr.com/blog/1",
            Author::new("blog", "blog"),
        );
        post.author.profile_url = Some("https://www.tumblr.com/blog".into());
        post.link_preview = Some(super::super::LinkPreview {
            url: post.url.clone(),
            title: Some("blog".into()),
            ..Default::default()
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));

        assert_eq!(all[0], "**[blog](https://www.tumblr.com/blog)**");
        assert_eq!(all.len(), 2, "yazarla aynı başlık atlanmalı: {all:?}");
    }

    #[test]
    fn gallery_items_carry_platform_alt_text_unless_hidden() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.media = vec![image("https://cdn/quote.jpg")];
        quote.media[0].alt = Some("  Uyuyan kedi  ".to_string());
        post.quote = Some(Box::new(quote));
        post.media = vec![image("https://cdn/a.jpg")];
        post.media[0].alt = Some("a".repeat(1100));
        let resolved = ResolvedMedia {
            images: vec![
                "https://cdn/a.jpg".to_string(),
                "https://cdn/quote.jpg".to_string(),
                "https://cdn/none.jpg".to_string(),
            ],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let descriptions = |payload: &Value| -> Vec<Value> {
            components(payload)
                .iter()
                .find(|c| c["type"] == MEDIA_GALLERY)
                .unwrap()["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| item["description"].clone())
                .collect()
        };

        let shown = descriptions(&build_payload(&card(&post, &options, &resolved, &emojis)));
        assert_eq!(shown[0].as_str().unwrap().chars().count(), 1024);
        assert_eq!(shown[1], "Uyuyan kedi");
        assert_eq!(shown[2], Value::Null);

        post.sensitive = true;
        let hidden = descriptions(&build_payload(&card(&post, &options, &resolved, &emojis)));
        assert!(hidden.iter().all(Value::is_null), "{hidden:?}");
    }

    #[test]
    fn gallery_ignores_quote_media_when_post_has_media() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "alıntı".to_string();
        quote.media = vec![image("https://cdn/quote.jpg")];
        post.quote = Some(Box::new(quote));

        let resolved = ResolvedMedia {
            images: vec![
                "attachment://photo.jpg".to_string(),
                "https://cdn/second.jpg".to_string(),
            ],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        // Alıntılayan kişi medya eklediyse alıntının görseli galeriye dahil edilmez.
        assert_eq!(
            gallery_urls(&payload),
            vec!["attachment://photo.jpg", "https://cdn/second.jpg"]
        );

        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .expect("alıntı bileşeni");
        assert!(
            quote_text.contains("> alıntı"),
            "alıntı blok alıntı olmalı: {quote_text}"
        );
        assert_eq!(
            quote_text.lines().next().unwrap(),
            "> **Diğer** [@diger](https://x.com/diger/status/2)"
        );
    }

    #[test]
    fn quoted_image_is_shown_when_the_post_has_no_media() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "alıntı".to_string();
        quote.media = vec![image("https://cdn/quote.jpg")];
        post.quote = Some(Box::new(quote));

        let options = options();
        let plan = crate::converters::builtin::render::plan_media(&post, &options);
        let resolved = crate::converters::builtin::render::direct_media(&plan);
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        // Alıntılayan medya eklemediyse alıntının tek görseli alıntının yanında küçük görsel olur.
        assert!(gallery_urls(&payload).is_empty());
        let section = components(&payload)
            .iter()
            .find(|component| component["type"] == SECTION)
            .expect("alıntı bölümü");
        assert_eq!(
            section["accessory"]["media"]["url"],
            "https://cdn/quote.jpg"
        );
        assert!(
            section["components"][0]["content"]
                .as_str()
                .unwrap()
                .contains("> alıntı")
        );
    }

    /// Gönderinin kendi medyası varken alıntının videosu kaybolmaz: kapak küçük görsel, süre soluk
    /// etiket olur; alıntının topluluk notu alıntıdan sonra, metrikten önce çizgisiz boşluk gelir.
    #[test]
    fn quote_media_and_note_survive_when_the_post_has_media() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/own.jpg")];
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.created_at = Some(1_714_990_000);
        quote.media = vec![video("https://video/q.mp4", "https://cdn/q-poster.jpg")];
        quote.media[0].duration = Some(94);
        quote.community_note = Some("bağlam".to_string());
        post.quote = Some(Box::new(quote));
        let resolved = ResolvedMedia {
            images: vec!["https://cdn/own.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let all = components(&payload);

        let section = all
            .iter()
            .find(|c| c["type"] == SECTION)
            .expect("alıntı küçük görselli bölüm olmalı");
        assert_eq!(
            section["accessory"]["media"]["url"],
            "https://cdn/q-poster.jpg"
        );
        assert_eq!(
            section["components"][0]["content"],
            "> **Diğer** [@diger](https://x.com/diger/status/2) · <t:1714990000:R>"
        );
        assert_eq!(section["components"][1]["content"], "-# Video · 1:34");
        assert_eq!(gallery_urls(&payload), vec!["https://cdn/own.jpg"]);

        let note = all
            .iter()
            .position(|c| {
                c["content"]
                    .as_str()
                    .is_some_and(|t| t.contains("> bağlam"))
            })
            .expect("alıntının notu gösterilmeli");
        assert!(all.iter().position(|c| c["type"] == SECTION).unwrap() < note);
        assert_eq!(all[note + 1]["type"], SEPARATOR);
        assert_eq!(all[note + 1]["divider"], false);
    }

    #[test]
    fn main_time_moves_beside_the_author_only_when_quoting() {
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        let plain = sample_post();
        let payload = build_payload(&card(&plain, &options, &resolved, &emojis));
        let texts: Vec<String> = components(&payload)
            .iter()
            .filter_map(|c| c["content"].as_str().map(str::to_string))
            .collect();
        assert!(texts.last().unwrap().contains("<t:1714998896:R>"));
        assert_eq!(texts.iter().filter(|t| t.contains("<t:")).count(), 1);

        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "alıntı".to_string();
        post.quote = Some(Box::new(quote));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let texts: Vec<String> = components(&payload)
            .iter()
            .filter_map(|c| c["content"].as_str().map(str::to_string))
            .collect();
        let header = texts
            .iter()
            .find(|t| t.starts_with("**"))
            .expect("yazar satırı");
        assert!(header.ends_with(" · <t:1714998896:R>"), "{header}");
        assert!(
            !texts.last().unwrap().contains("<t:"),
            "{}",
            texts.last().unwrap()
        );
    }

    #[test]
    fn quote_header_links_the_handle_to_the_quote() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/Daykerpriest/status/2103751786901144035",
            Author::new("Daykerpriest🐉", "Daykerpriest"),
        );
        quote.text = "alıntılanan metin".to_string();
        quote.author.profile_url = Some("https://x.com/daykerpriest".to_string());
        post.quote = Some(Box::new(quote));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .expect("alıntı bileşeni");

        assert_eq!(
            quote_text.lines().next().unwrap(),
            "> **Daykerpriest🐉** \
             [@Daykerpriest](https://x.com/Daykerpriest/status/2103751786901144035)"
        );
        assert!(
            quote_text.contains("> alıntılanan metin"),
            "alıntılanan metin blok alıntı içinde olmalı: {quote_text}"
        );
    }

    #[test]
    fn quote_avatar_sits_before_the_quoted_name_only_when_visible() {
        // Süreç geneli önbellek: yalnızca bu teste ait adres kullanılır.
        let avatar = "https://pbs.twimg.com/profile_images/8/quote_avatar_test.jpg";
        super::super::avatar_emoji::remember(avatar, 88);
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/q/status/1",
            Author::new("Alıntı", "q"),
        );
        quote.text = "alıntılanan metin".to_string();
        quote.author.avatar = Some(avatar.to_string());
        post.quote = Some(Box::new(quote));
        let (options, emojis) = (options(), emojis());
        let quote_header = |post: &BuiltinPost| {
            let payload = build_payload(&card(post, &options, &ResolvedMedia::default(), &emojis));
            texts(&payload).concat()
        };
        assert!(
            quote_header(&post).contains("> <:xav_"),
            "{}",
            quote_header(&post)
        );
        assert!(quote_header(&post).contains(":88> **Alıntı**"));
        post.quote.as_mut().unwrap().sensitive = true;
        assert!(
            !quote_header(&post).contains(":88>"),
            "gizli alıntıda avatar olmamalı"
        );
        post.quote.as_mut().unwrap().sensitive = false;
        post.sensitive = true;
        assert!(
            !quote_header(&post).contains(":88>"),
            "gizli kartta alıntı avatarı olmamalı"
        );
    }

    /// Alıntı, kartın gövdesinden ince bir ayraç çizgisiyle ayrılır ve **tamamı** blok alıntı
    /// içinde durur: başlık ile alıntılanan metin aynı hizada başlar (X/fxembed düzeni),
    /// arada boş alıntı satırı olmadan, ek girinti/boşluk karakteri kullanılmadan.
    #[test]
    fn quote_block_is_quoted_and_separated_from_the_card_body() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "satır bir\nsatır iki".to_string();
        post.quote = Some(Box::new(quote));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let children = components(&payload);
        let quote_index = children
            .iter()
            .position(|component| {
                component["type"] == TEXT_DISPLAY
                    && component["content"]
                        .as_str()
                        .unwrap_or_default()
                        .starts_with("> **")
            })
            .expect("alıntı bileşeni");

        let before = &children[quote_index - 1];
        assert_eq!(before["type"], SEPARATOR, "alıntıdan önce ayraç olmalı");
        assert_eq!(before["divider"], true, "ayraç ince çizgi çizmeli");
        assert_eq!(before["spacing"], 2, "ayraç büyük boşluk bırakmalı");

        let quote_text = children[quote_index]["content"].as_str().unwrap();
        let lines: Vec<&str> = quote_text.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "başlık + iki alıntı satırı bekleniyordu (arada boş `>` satırı olmamalı): {quote_text}"
        );
        assert!(
            lines[0].starts_with("> ") && lines[0].starts_with("> **"),
            "başlık blok alıntının ilk satırı olmalı: {}",
            lines[0]
        );
        assert_eq!(lines[1], "> satır bir");
        assert_eq!(lines[2], "> satır iki");
        assert!(
            !lines.iter().any(|line| line.trim() == ">"),
            "boş alıntı satırı eklenmemeli: {quote_text}"
        );

        // Başlık ve alıntılanan metin aynı hizada: her satır blok alıntı olmalı ve girinti
        // için fazladan boşluk karakteri (em boşluğu / kırılmaz boşluk) kullanılmamalı.
        for line in &lines {
            assert!(
                line.starts_with('>'),
                "her satır blok alıntı olmalı: {line}"
            );
            assert!(
                !line.contains('\u{2003}') && !line.contains('\u{00A0}'),
                "girinti için boşluk karakteri kullanılmamalı: {line}"
            );
            assert!(
                !line.starts_with("-# "),
                "başlık alt metin olarak yazılmamalı: {line}"
            );
        }

        // Alıntı yoksa gereksiz ayraç eklenmez.
        let plain = build_payload(&card(
            &sample_post(),
            &options,
            &ResolvedMedia::default(),
            &emojis,
        ));
        assert_eq!(
            components(&plain)
                .iter()
                .filter(|component| component["type"] == SEPARATOR)
                .count(),
            0,
            "alıntı yokken ayraç eklenmez"
        );
    }

    /// Kullanıcının gönderdiği ekran görüntüsündeki (X alıntı düzeni) çıktının **birebir**
    /// aynısı: başlık bloğun ilk satırı, ardından alıntı metni satır satır (boş satır yok).
    #[test]
    fn quote_block_matches_the_reference_x_layout() {
        let mut post = sample_post();
        post.text = "Neresi burası ya arkada cs açık tüm parayı basardık mekana".to_string();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/gerginimhelll/status/2104000000000000000",
            Author::new("durusal", "gerginimhelll"),
        );
        quote.text = "Durusal neşesi gerçek değil\nO sırada durusal neşesi".to_string();
        quote.author.profile_url = Some("https://x.com/gerginimhelll".to_string());
        post.quote = Some(Box::new(quote));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .expect("alıntı bileşeni");

        assert_eq!(
            quote_text,
            "> **durusal** \
             [@gerginimhelll](https://x.com/gerginimhelll/status/2104000000000000000)\n\
             > Durusal neşesi gerçek değil\n\
             > O sırada durusal neşesi"
        );
    }

    #[test]
    fn three_level_quote_chain_is_shown_when_the_post_has_no_media() {
        let mut post = sample_post();
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("En İç", "enic"),
        );
        inner.text = "en içteki metin".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "ortadaki metin".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload).join("\n");

        assert!(body.contains("ortadaki metin"), "alıntı metni: {body}");
        assert!(
            body.contains("en içteki metin"),
            "medyasız zincirde alıntının alıntısı da gösterilir: {body}"
        );
        assert!(
            body.contains("https://x.com/enic/status/3"),
            "iç içe alıntının linki kartta olmalı: {body}"
        );
    }

    #[test]
    fn three_level_quote_with_bottom_media_uses_section_thumbnail() {
        let mut post = sample_post();
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("En İç", "enic"),
        );
        inner.text = "en içteki metin".to_string();
        inner.media = vec![image("https://cdn/bottom.jpg")];

        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "ortadaki metin".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));

        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia {
            images: vec!["https://cdn/bottom.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let comps = components(&payload);

        // 3. seviyedeki alıntı bir Section (type 9) olarak oluşturulmalı ve Thumbnail (type 11) accessory taşımalı:
        let sec = comps
            .iter()
            .find(|c| c["type"] == SECTION)
            .expect("en alttaki alıntı section olmalı");
        assert_eq!(sec["accessory"]["type"], THUMBNAIL);
        assert_eq!(sec["accessory"]["media"]["url"], "https://cdn/bottom.jpg");

        // Alıntı metni Section'ın components dizisinde bulunmalı:
        let text_inside = sec["components"][0]["content"].as_str().unwrap();
        assert!(text_inside.contains("en içteki metin"));

        // Görsel thumbnail'a alındığı için ayrıca büyük media_gallery eklenmemeli:
        assert!(
            !comps.iter().any(|c| c["type"] == MEDIA_GALLERY),
            "tek görsel thumbnail'a taşındığından ayrı media gallery olmamalı"
        );
    }

    #[test]
    fn quote_chain_stays_two_levels_when_the_post_has_media() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/1.jpg")];
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("En İç", "enic"),
        );
        inner.text = "en içteki metin".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "ortadaki metin".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload).join("\n");

        assert!(body.contains("ortadaki metin"));
        assert!(
            !body.contains("en içteki metin"),
            "gönderide medya varsa kart medyaya odaklanır, zincir iki seviyede kalır: {body}"
        );
    }

    #[test]
    fn quoted_video_is_shown_when_the_post_has_no_media() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/diger/status/2",
            Author::new("Diğer", "diger"),
        );
        quote.text = "alıntı".to_string();
        quote.media = vec![video("https://cdn/q.mp4", "https://cdn/q.jpg")];
        post.quote = Some(Box::new(quote));

        // İndirilemeyen (alıntıdan gelen) video kartın içinde tek öğe olarak gösterilir.
        let resolved = ResolvedMedia {
            video_link: Some("https://cdn/q.mp4".to_string()),
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn/q.mp4"],
            "alıntının videosu kartın içinde (kapağıyla birlikte değil, tek başına) gösterilmeli"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "alıntı videosu kartın içinde oynadığı için ayrı bağlantı eklenmez: {meta}"
        );
    }

    #[test]
    fn gif_in_direct_mode_plays_directly_in_media_gallery_without_video_button() {
        let mut post = sample_post();
        post.media = vec![crate::converters::builtin::Media {
            alt: None,
            kind: crate::converters::builtin::MediaKind::Gif,
            url: "https://video.twimg.com/tweet_video/HTm_K6jaEAAMaNm.mp4".to_string(),
            poster: Some("https://pbs.twimg.com/tweet_video_thumb/HTm_K6jaEAAMaNm.jpg".to_string()),
            width: Some(1536),
            height: Some(1536),
            duration: Some(0),
        }];

        let options = RenderOptions { ..options() };
        let plan = crate::converters::builtin::render::plan_media(&post, &options);
        let resolved = crate::converters::builtin::render::direct_media(&plan);
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert_eq!(
            gallery_urls(&payload),
            vec![
                "https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2FHTm_K6jaEAAMaNm.mp4"
            ],
            "GIF, vxTwitter üzerinden AVIF formatında galeride gösterilir"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "GIF için videoyu aç butonu çıkmamalı: {meta}"
        );
    }

    #[test]
    fn sensitive_posts_are_wrapped_and_gallery_items_are_blurred() {
        let mut post = sample_post();
        post.sensitive = true;

        let resolved = ResolvedMedia {
            images: vec!["attachment://SPOILER_photo.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert_eq!(components(&payload)[1]["content"], "||merhaba dünya||");
        let gallery = components(&payload)
            .iter()
            .find(|component| component["type"] == MEDIA_GALLERY)
            .expect("galeri");
        assert_eq!(gallery["items"][0]["spoiler"], true);

        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.contains("[Link](https://x.com/kullanici/status/1)") && !meta.contains("||"),
            "link açıkta kalmalı: {meta}"
        );
    }

    #[test]
    fn user_spoiler_hides_text_link_and_media() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia {
            images: vec!["attachment://photo.jpg".to_string()],
            ..ResolvedMedia::default()
        };

        let mut card = card(&post, &options, &resolved, &emojis);
        card.spoiler = true;
        let payload = build_payload(&card);

        assert_eq!(components(&payload)[1]["content"], "||merhaba dünya||");
        let gallery = components(&payload)
            .iter()
            .find(|component| component["type"] == MEDIA_GALLERY)
            .expect("galeri");
        assert_eq!(
            gallery["items"][0]["spoiler"], true,
            "galeri öğesi de gizlenmeli"
        );

        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.contains("[Link](https://x.com/kullanici/status/1)") && !meta.contains("||"),
            "link açıkta kalmalı: {meta}"
        );
    }

    #[test]
    fn sender_tag_is_shown_in_the_meta_line_only_for_bot_messages() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        let mut bot_card = card(&post, &options, &resolved, &emojis);
        bot_card.sender = Some(UserId::new(42));
        bot_card.user_comment = Some("selam");
        let payload = build_payload(&bot_card);
        assert_eq!(
            top_level(&payload),
            vec!["selam".to_string()],
            "üstte yalnızca kullanıcı notu durur, etiket üstte gösterilmez"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.trim_end().ends_with("Gönderen: <@42>"),
            "gönderen etiketi kartın sağ altında (meta satırı sonunda) durmalı: {meta}"
        );
        // Platform emojisi ve tarih de aynı satırdadır.
        assert!(
            meta.contains("<:twitterx:1476614201207292035>"),
            "platform: {meta}"
        );
        assert!(meta.contains("<t:1714998896:R>"), "tarih: {meta}");

        // Taklit (webhook) açıkken mesaj kullanıcının adıyla gider: etiket eklenmez.
        let identity = Impersonation {
            username: "Eray".to_string(),
            avatar_url: None,
        };
        let mut webhook_card = card(&post, &options, &resolved, &emojis);
        webhook_card.impersonation = Some(&identity);
        let payload = build_payload(&webhook_card);
        assert!(
            top_level(&payload).is_empty(),
            "taklitte not/etiket olmamalı"
        );
        assert!(
            !texts(&payload).pop().unwrap().contains("Gönderen:"),
            "taklitte gönderen etiketi eklenmez"
        );
    }

    #[test]
    fn impersonation_sets_username_and_avatar() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let identity = Impersonation {
            username: "Eray".to_string(),
            avatar_url: Some("https://cdn.example/eray.png".to_string()),
        };

        let mut card = card(&post, &options, &resolved, &emojis);
        card.impersonation = Some(&identity);
        let payload = build_payload(&card);

        assert_eq!(payload["username"], "Eray");
        assert_eq!(payload["avatar_url"], "https://cdn.example/eray.png");
    }

    #[test]
    fn long_texts_are_truncated_to_discord_limits() {
        let mut post = sample_post();
        post.text = "a".repeat(TEXT_DISPLAY_LIMIT + 500);
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = components(&payload)[1]["content"].as_str().unwrap();
        assert!(body.chars().count() <= TEXT_DISPLAY_LIMIT);
        let total: usize = top_level(&payload)
            .iter()
            .chain(texts(&payload).iter())
            .map(|s| s.chars().count())
            .sum();
        assert!(total <= CUMULATIVE_TEXT_LIMIT);
    }

    #[test]
    fn container_children_stay_within_the_component_budget() {
        let mut post = sample_post();
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("En İç", "enic"),
        );
        inner.text = "iç".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "orta".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));
        post.community_note = Some("Topluluk Notu İçeriği".to_string());
        post.media = vec![image("https://cdn/1.jpg")];

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let children = components(&payload);
        assert!(children.len() <= MAX_CONTAINER_CHILDREN);
        const { assert!(MAX_CONTAINER_CHILDREN < 40) };
    }

    #[test]
    fn cumulative_text_across_components_never_exceeds_four_thousand() {
        let mut post = sample_post();
        post.text = "p".repeat(3000);
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let mut card_data = card(&post, &options, &resolved, &emojis);
        let comment = "c".repeat(2000);
        card_data.user_comment = Some(&comment);
        let payload = build_payload(&card_data);

        let total: usize = top_level(&payload)
            .iter()
            .chain(texts(&payload).iter())
            .map(|s| s.chars().count())
            .sum();
        assert!(total <= CUMULATIVE_TEXT_LIMIT);
    }

    /// Özgün mesaj silindiği için not kesilmez; kartın metinleri kısalır.
    #[test]
    fn user_note_survives_while_the_card_shrinks() {
        let mut post = sample_post();
        post.text = "p".repeat(1500);
        let mut quote = sample_post();
        quote.text = "q".repeat(900);
        post.quote = Some(Box::new(quote));
        let (options, emojis) = (options(), emojis());
        let resolved = ResolvedMedia::default();
        for len in [1990, NOTE_SAFE_LIMIT] {
            let note = "n".repeat(len);
            let mut c = card(&post, &options, &resolved, &emojis);
            c.user_comment = Some(&note);
            let payload = build_payload(&c);
            assert_eq!(top_level(&payload), vec![note], "not kesilmemeli");
            let total = sum_text_displays(payload["components"].as_array().unwrap(), &[], |s| {
                s.chars().count()
            }) + texts(&payload)
                .iter()
                .map(|s| s.chars().count())
                .sum::<usize>();
            assert!(total <= CUMULATIVE_TEXT_LIMIT, "{total}");
        }
    }

    #[test]
    fn text_inside_a_collapsible_counts_toward_the_limit() {
        let mut post = sample_post();
        let article = format!("{}\n\n{}", "baş ".repeat(150), "devam ".repeat(450));
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: None,
            components: components::expandable(article, 600),
            accent_color: None,
            video_components: None,
            buttons: Vec::new(),
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let mut card_data = card(&post, &options, &resolved, &emojis);
        let comment = "c".repeat(1500);
        card_data.user_comment = Some(&comment);
        let payload = build_payload(&card_data);

        let top = payload["components"].as_array().unwrap();
        let children = top.last().unwrap()["components"].as_array().unwrap();
        assert_eq!(children[1]["type"], components::COLLAPSIBLE);
        let total = sum_text_displays(top, &[], |s| s.chars().count())
            + sum_text_displays(children, &[], |s| s.chars().count());
        assert!(total <= CUMULATIVE_TEXT_LIMIT, "{total}");
    }

    #[test]
    fn link_preview_is_shown_below_the_text_with_its_image_in_the_gallery() {
        let mut post = sample_post();
        post.link_preview = Some(LinkPreview {
            url: "https://example.com/haber".to_string(),
            title: Some("Haber başlığı".to_string()),
            description: Some("İlk satır\n\nİkinci satır".to_string()),
            image: Some("https://cdn.example.com/onizleme.jpg".to_string()),
            site_name: Some("example.com".to_string()),
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia {
            images: vec!["https://cdn.example.com/onizleme.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        let texts = texts(&payload);
        let preview = texts
            .iter()
            .find(|text| text.starts_with("**[Haber"))
            .expect("link kartı bloğu kartta durmalı");
        assert_eq!(
            preview,
            "**[Haber başlığı](https://example.com/haber)**\n> İlk satır\n> İkinci satır\n-# example.com",
            "başlık bağlantılı, açıklama alıntı bloğunda, site adı alt bilgide"
        );
        assert!(
            texts.iter().position(|text| text == preview)
                > texts.iter().position(|text| text == "merhaba dünya"),
            "link kartı gövde metninin altında durur"
        );
        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn.example.com/onizleme.jpg".to_string()],
            "önizleme görseli kartın galerisinde gösterilir"
        );
    }

    #[test]
    fn empty_link_preview_adds_nothing_to_the_card() {
        let mut post = sample_post();
        post.link_preview = Some(LinkPreview {
            url: "https://example.com/haber".to_string(),
            ..LinkPreview::default()
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert!(
            !texts(&payload).iter().any(|text| text.contains("🔗")),
            "gösterilecek veri yoksa link kartı eklenmez"
        );
    }

    /// Uzun gizli metin kısaltılınca kapanış `||` korunmalı; aksi hâlde metin açığa çıkar.
    #[test]
    fn truncating_hidden_text_keeps_the_spoiler_closed() {
        let wrapped = spoiler_wrap(&"a".repeat(TEXT_DISPLAY_LIMIT * 2), true);
        let component = text(wrapped);
        let content = component["content"].as_str().unwrap();
        assert!(content.starts_with("||") && content.ends_with("||"));
        assert!(content.chars().count() <= TEXT_DISPLAY_LIMIT);

        let short = truncate_display(&spoiler_wrap(&"b".repeat(50), true), 10);
        assert!(short.starts_with("||") && short.ends_with("||"));
        assert!(short.chars().count() <= 10);
    }

    /// Gizli metnin içindeki `||` gizlemeyi erken kapatmamalı.
    #[test]
    fn inner_spoiler_bars_cannot_close_the_spoiler_early() {
        let wrapped = spoiler_wrap("a || gizli", true);
        assert_eq!(wrapped.matches("||").count(), 2);
    }

    #[test]
    fn hidden_card_spoils_body_and_quote_and_folds_custom_texts() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/a/status/2",
            Author::new("a", "A"),
        );
        quote.text = "alıntı".to_string();
        post.quote = Some(Box::new(quote));
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let mut c = card(&post, &options, &resolved, &emojis);
        c.spoiler = true;
        let lines = texts(&build_payload(&c));
        let spoiled: Vec<_> = lines.iter().filter(|l| l.contains("||")).collect();
        assert_eq!(
            spoiled,
            [
                "||merhaba dünya||",
                "> ||**[a](https://x.com/a/status/2)**\n> alıntı||"
            ],
            "{lines:?}"
        );

        let mut parts = vec![
            json!({"type": TEXT_DISPLAY, "content": "başlık"}),
            json!({"type": TEXT_DISPLAY, "content": "açıklama"}),
            json!({"type": TEXT_DISPLAY, "content": "-# alt bilgi"}),
        ];
        apply_spoiler_to_components(&mut parts);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["content"], "||başlık\naçıklama||");
        assert_eq!(parts[1]["content"], "-# alt bilgi");
    }
}
