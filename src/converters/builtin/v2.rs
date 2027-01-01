//! Native cards in the modern layout (Components V2).
//!
//! Discord ignores the `video` field of classic embeds in bot/webhook messages, so a downloaded
//! video would show up as a separate player outside the card. The **Media Gallery** component of
//! Components V2 (`1 << 15`) shows both videos and images inside the card. The layout follows X's
//! own embed:
//!
//! ```text
//! text typed by the user                                         ← OUTSIDE the card (above it)
//! ┌────────────────────────────────────────────────────────────┐
//! │ **Name <:verified:...> ([@user](https://x.com/user))**     ← bold author line
//! │    (with a quote, ` · <t:…:R>` goes here and is not repeated in the footer)
//! │    (Reddit: `**[r/sub](subreddit)** • flair • Posted by [u/user](profile)`)   ← no avatar
//! │ post text
//! │ ────────────────────── thin divider (if quoting) ──────────
//! │ > **Name** [@user](quote link) · <t:…:R>   ← small image beside it (if any)
//! │ > quoted text                  ← aligned with the header (block quote)
//! │ (the quote's community note) and a small gap without a line
//! │ -# <:comment:...> 6  <:rt:...> 27  <:like:...> 386  <:metric:...> 12.3K
//! │ -# <:twitter:...> • <t:1714998896:R> • [Link](https://x.com/user/status/1)
//! └────────────────────────────────────────────────────────────┘
//! ```
//!
//! Text the user typed next to the link is **not put inside** the card. It is sent as plain text
//! (`Text Display`) above everything else, so with impersonation (webhook) on it looks exactly like
//! the user's own message. The Components V2 flag forbids `content`; this component replaces it.
//!
//! The colored bar on the left edge (container `accent_color`) is not used.

use serde_json::{Value, json};
use serenity::all::UserId;

use super::components::{self, MEDIA_GALLERY, SECTION, TEXT_DISPLAY, THUMBNAIL, section};
use super::pager;
use super::render::{RenderOptions, ResolvedMedia, escape_markdown, format_count};
use super::{BuiltinPost, Impersonation, MediaKind};
use crate::converters::parser::Platform;
use crate::locale::Lang;
use crate::settings::EmojiSettings;
use crate::utils::truncate_chars;

/// Discord's Components V2 flag (`1 << 15`): components replace the `content`/`embeds` fields.
pub const COMPONENTS_V2_FLAG: u64 = 1 << 15;
/// Discord's limit for a single `Text Display` component.
pub const TEXT_DISPLAY_LIMIT: usize = 4000;
/// Discord's cumulative text limit across all components of a message.
pub const CUMULATIVE_TEXT_LIMIT: usize = 4000;
/// A user note up to this length is never cut: the card's own texts shrink first and the remaining
/// budget is enough for them. With a longer note the original message is not deleted (see
/// `should_delete_original`).
pub const NOTE_SAFE_LIMIT: usize = 3000;
/// Limit of the message text (`content`).
const MESSAGE_CONTENT_LIMIT: usize = 2000;
/// Limit of an embed description.
const EMBED_DESCRIPTION_LIMIT: usize = 4096;
/// A `Media Gallery` holds at most 10 items.
pub const MEDIA_GALLERY_LIMIT: usize = 10;
/// Top-level components inside the card (Container). Discord dropped the per-container limit in
/// April 2025; the **40 components per message** limit (nested ones included) still applies. The
/// rest is reserved for the container itself, the user note, texts inside sections and the pager
/// buttons.
const MAX_CONTAINER_CHILDREN: usize = 30;

// Component types

/// Everything needed to build a card.
pub struct V2Card<'a> {
    pub post: &'a BuiltinPost,
    pub options: &'a RenderOptions,
    pub resolved: &'a ResolvedMedia,
    /// Custom emoji set used by the modern card.
    pub emojis: &'a EmojiSettings,
    /// Did the user wrap the link in `||spoiler||`? (hides the card content)
    pub spoiler: bool,
    /// The user to credit on a card sent as the bot (a reply, where impersonation is off). The
    /// mention does not ping: it is missing from `allowed_mentions`, so it renders as plain `@user`
    /// text.
    pub sender: Option<UserId>,
    /// Extra text the user wrote with the link (if any).
    pub user_comment: Option<&'a str>,
    /// Impersonation (webhook) identity; with `None` the message is sent as the bot.
    pub impersonation: Option<&'a Impersonation>,
    /// Discord `allowed_mentions` body (built with serde).
    pub allowed_mentions: Option<Value>,
}

/// Builds the body of Discord's `POST /channels/{id}/messages` (or webhook) request.
///
/// `components[0]` is the user's text (if any), `components[1]` is the card (`Container`). The
/// user's text sits **above** the card, not inside it, so an impersonated message looks
/// user-written.
fn sum_text_displays(top: &[Value], children: &[Value], measure: fn(&str) -> usize) -> usize {
    fn sum(comp: &Value, measure: fn(&str) -> usize) -> usize {
        match comp["type"].as_u64() {
            Some(TEXT_DISPLAY) => comp["content"].as_str().map_or(0, measure),
            Some(SECTION | components::CONTAINER) => {
                nested(comp, "components", |c| sum(c, measure))
            }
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

/// Every text component of the card: top level, inside Sections and inside Collapsibles. All of
/// them count toward Discord's 4000 character total (see [`sum_text_displays`]).
fn text_displays_mut<'a>(top: &'a mut [Value], children: &'a mut [Value]) -> Vec<&'a mut Value> {
    fn collect<'a>(comp: &'a mut Value, out: &mut Vec<&'a mut Value>) {
        match comp["type"].as_u64() {
            Some(TEXT_DISPLAY) => out.push(comp),
            Some(SECTION | components::CONTAINER) => {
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

/// Space left for a replaceable page, excluding any outer spoiler delimiters.
pub(super) fn page_budget(tree: &mut Value, id: u64) -> Result<(usize, bool), String> {
    let parts = tree.as_array_mut().ok_or("missing card components")?;
    let mut available = CUMULATIVE_TEXT_LIMIT;
    let mut hidden = false;
    for display in text_displays_mut(parts, &mut []) {
        if display["id"] == id {
            hidden = display["content"]
                .as_str()
                .is_some_and(|s| s.starts_with("||"));
        } else {
            let used = display["content"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .count();
            available = available.saturating_sub(used);
        }
    }
    if available < 5 {
        return Err("no room for a page".into());
    }
    Ok((if hidden { available - 4 } else { available }, hidden))
}

pub(super) fn total_text_chars(top: &[Value], children: &[Value]) -> usize {
    sum_text_displays(top, children, |s| s.chars().count())
}

/// Brings the total text under the limit. The card's texts (`children`) shrink first; the user's
/// note (`top`) is cut only when the card cannot shrink further, because it is lost once the
/// original message is deleted.
fn enforce_cumulative_text_limit(top: &mut [Value], children: &mut [Value]) {
    // Fast path: if the byte count fits, the character count fits too (chars <= bytes).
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

/// Shortens texts, longest first, until `total` fits the limit; returns the remaining total.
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
        // Discord rejects an empty text component: the shortest form still fits a spoiler plus `…`.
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
        Some((custom, _))
            if !custom.components.is_empty()
                && !hidden(card)
                && card
                    .user_comment
                    .is_none_or(|s| s.chars().count() <= NOTE_SAFE_LIMIT) =>
        {
            components_payload(card)
        }
        Some((custom, embed)) => embed_payload(card, custom, embed),
        None => components_payload(card),
    };

    if let Some(allowed_mentions) = &card.allowed_mentions {
        payload["allowed_mentions"] = allowed_mentions.clone();
    }

    // Impersonation: the message is sent with the user's name and avatar.
    if let Some(identity) = card.impersonation {
        payload["username"] = json!(identity.username);
        if let Some(avatar) = &identity.avatar_url {
            payload["avatar_url"] = json!(avatar);
        }
    }

    payload
}

/// Classic embed card: the user note is the message text, the card is an embed with a button row
/// below.
fn embed_payload(card: &V2Card<'_>, custom: &super::CustomCard, embed: &Value) -> Value {
    let mut embed = embed.clone();
    if hidden(card) {
        spoil_embed(&mut embed);
    }
    let mut embeds = vec![embed];
    let mut content = None;
    let mut note_len = 0;
    if let Some(comment) = card.user_comment.map(str::trim).filter(|c| !c.is_empty()) {
        // Message text is limited to 2000 characters. The original message gets deleted, so a
        // longer note is not cut but moved to a description-only embed (4096) above the card.
        if comment.chars().count() <= MESSAGE_CONTENT_LIMIT {
            content = Some(comment.to_string());
        } else {
            let note = crate::utils::truncate_chars(comment, EMBED_DESCRIPTION_LIMIT);
            note_len = note.chars().count();
            embeds.insert(0, json!({ "description": note }));
        }
    }
    if let Some(card_embed) = embeds.last_mut() {
        fit_embed_budget(card_embed, 6000usize.saturating_sub(note_len));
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

/// Shrinks a classic embed so all embeds in the message stay within Discord's 6000-character total.
fn fit_embed_budget(embed: &mut Value, max: usize) {
    let chars = |v: &Value| v.as_str().map_or(0, |s| s.chars().count());
    let total = |e: &Value| {
        chars(&e["title"])
            + chars(&e["description"])
            + chars(&e["author"]["name"])
            + chars(&e["footer"]["text"])
            + e["fields"].as_array().map_or(0, |fs| {
                fs.iter()
                    .map(|f| chars(&f["name"]) + chars(&f["value"]))
                    .sum()
            })
    };
    if total(embed) <= max {
        return;
    }
    let base = chars(&embed["title"])
        + chars(&embed["description"])
        + chars(&embed["author"]["name"])
        + chars(&embed["footer"]["text"]);
    if let Some(fields) = embed.get_mut("fields").and_then(Value::as_array_mut) {
        while !fields.is_empty() {
            let excess: usize = fields
                .iter()
                .map(|f| chars(&f["name"]) + chars(&f["value"]))
                .sum();
            if base + excess <= max {
                break;
            }
            fields.pop();
        }
    }
    let over = total(embed).saturating_sub(max);
    if over > 0
        && let Some(text) = embed["footer"]["text"].as_str().map(str::to_owned)
    {
        let keep = text.chars().count().saturating_sub(over);
        embed["footer"]["text"] = json!(crate::utils::truncate_chars(&text, keep));
    }
    let over = total(embed).saturating_sub(max);
    if over > 0
        && let Some(desc) = embed["description"].as_str().map(str::to_owned)
    {
        let keep = desc.chars().count().saturating_sub(over);
        embed["description"] = json!(truncate_display(&desc, keep));
    }
}

/// Spoiler in an embed: the image, author line (shop · brand) and footer (seller) cannot be hidden,
/// so they are dropped; title, description and details become plain lines in one `||…||` block.
/// Heading marks (`#`, `-#`) are dropped too: a line-start heading could stay visible inside the
/// spoiler.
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
    // The user note stays outside the card, as written: it is not turned into a quote (`>`).
    let mut top: Vec<Value> = card
        .user_comment
        .map(str::trim)
        .filter(|comment| !comment.is_empty())
        .map(text)
        .into_iter()
        .collect();

    // The sender is **not** a separate component on top: on a card sent as the bot the name appears
    // in the last line as `Gönderen: @user` (see [`meta_line`] and [`V2Card::sender`]).

    let accent = card
        .post
        .custom_card
        .as_ref()
        .and_then(|custom| custom.accent_color);

    let parent_card = card
        .post
        .custom_card
        .is_none()
        .then(|| reply_parent_card(card.post, hidden(card), card.options.lang))
        .flatten();

    let mut children: Vec<Value> = match &card.post.custom_card {
        // Platform-specific card (e.g. Spotify): the platform module supplies ready-made child
        // components.
        Some(custom) => custom_children(custom, card.resolved, card.post.platform),
        None => generic_children(card, total_text_chars(&top, parent_card.as_slice())),
    };
    // Custom cards are cached as source data and must receive the same per-send decision as
    // generic cards. This covers Spotify title/body text and thumbnail/media components.
    if hidden(card) && card.post.custom_card.is_some() {
        apply_spoiler_to_components(&mut children);
    }

    // Both containers belong to the card, so both shrink before the user's note.
    let mut card_parts = Vec::with_capacity(children.len() + usize::from(parent_card.is_some()));
    if let Some(parent) = parent_card {
        card_parts.push(parent);
    }
    card_parts.append(&mut children);
    enforce_cumulative_text_limit(&mut top, &mut card_parts);

    if card_parts
        .first()
        .is_some_and(|c| c["type"] == components::CONTAINER)
    {
        top.push(card_parts.remove(0));
    }
    // The main card is the last container; the user's text and any parent context sit above it.
    top.push(components::container(accent, card_parts));
    // The platform's link buttons sit right below the card.
    if let Some(custom) = &card.post.custom_card
        && custom.embed.is_none()
    {
        top.extend(custom.buttons.iter().cloned());
    }

    let mut payload = json!({
        "flags": COMPONENTS_V2_FLAG,
        "components": top,
        "attachments": attachments_json(card.resolved),
    });
    // Keep Overflow Menu (type 25) inside the Container: serenity 0.12 deserializes top-level
    // Action Rows strictly and drops INTERACTION_CREATE events if one contains type 25.
    if let Some(actions) = x_links(card)
        && let Some(container) = payload["components"].as_array_mut().and_then(|parts| {
            parts
                .iter_mut()
                .rev()
                .find(|c| c["type"] == components::CONTAINER)
        })
        && let Some(children) = container["components"].as_array_mut()
        && children.len() < MAX_CONTAINER_CHILDREN
    {
        children.push(actions);
        if !components::fits_message(&payload) {
            payload["components"]
                .as_array_mut()
                .and_then(|parts| {
                    parts
                        .iter_mut()
                        .rev()
                        .find(|c| c["type"] == components::CONTAINER)
                })
                .and_then(|c| c["components"].as_array_mut())
                .expect("container components")
                .pop();
        }
    }
    payload
}

fn x_links(card: &V2Card<'_>) -> Option<Value> {
    let post = card.post;
    if post.platform != Platform::Twitter || hidden(card) || post.custom_card.is_some() {
        return None;
    }
    let lang = card.options.lang;
    let mut links = Vec::new();
    if let Some(profile) = post.author.profile_url.as_deref() {
        links.push((lang.pick("Profili aç", "Open profile"), profile));
    }
    for (item, label) in [
        (
            post.reply_to.as_deref(),
            lang.pick("Önceki gönderi", "Previous post"),
        ),
        (
            post.quote.as_deref().filter(|_| card.options.show_quote),
            lang.pick("Alıntıyı aç", "Open quote"),
        ),
    ] {
        if let Some(item) = item.filter(|p| !p.sensitive && !p.source_spoiler) {
            links.push((label, item.url.as_str()));
        }
    }
    let valid = |url: &str| {
        url.len() <= 512
            && (url.starts_with("https://x.com/") || url.starts_with("https://twitter.com/"))
    };
    links.retain(|(_, url)| valid(url));
    if links.len() < 2 || !valid(&post.url) {
        return None;
    }
    Some(components::row(vec![
        components::link_button(lang.pick("X’te aç", "Open on X"), &post.url, None),
        components::overflow_links(links),
    ]))
}

/// Components of a platform-specific card. A video produced for sending (Spotify: cover + 30 s
/// preview) plays in a gallery right below the first component, or in the card's own video layout
/// (`video_components`) when it has one. Spotify uses only the **attachment** (its remote link is
/// an MP3, which a gallery cannot play); Twitch and Kick clips play from the remote MP4 until the
/// file is attached. The spoiler is then applied to the whole tree.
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
    // With a video, the platform's compact layout (if any) is used.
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

/// Preview of an external link in the post (X's "link card").
///
/// The title (linked), description and site name form a single text block in the card, as X shows
/// them below the link. The preview image goes large into the media gallery (see
/// [`super::render::plan_media`]). Nothing is downloaded.
fn link_preview_component(card: &V2Card<'_>) -> Option<Value> {
    let preview = card
        .post
        .link_preview
        .as_ref()
        .filter(|preview| !preview.is_empty())?;

    // Reddit: like Discord's built-in preview, the external link is a **single** `Site | Title`
    // line in the middle of the card, without description or image.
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
        // The parts are escaped separately; the ` | ` separator stays raw (an escape would show a
        // backslash).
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

    // For an OG-only post the preview is the post itself: the title is plain bold, because the
    // footer already has the link and site name.
    let own = preview.url == card.post.url;
    let mut lines: Vec<String> = Vec::new();
    match preview.title.as_deref() {
        // Skipped when the title only repeats the author name (e.g. a Tumblr blog name).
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
        // The description stays short so the preview does not overpower the card body.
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

fn author_header(card: &V2Card<'_>) -> Option<Value> {
    let mut header = header_line(card.post, card.emojis);
    if let Some(created_at) = time_beside_author(card) {
        header.push_str(&format!(" · <t:{created_at}:R>"));
    }
    if let Some(sig) = reply_signature(card.post, card.options.lang) {
        if !header.is_empty() {
            header.push('\n');
        }
        header.push_str(&sig);
    }
    if header.is_empty() {
        return None;
    }
    let author = &card.post.author;
    let avatar = author.avatar.as_deref().filter(|url| {
        !hidden(card)
            && card.post.platform != Platform::Reddit
            && card.post.platform != Platform::Twitter
            && url.starts_with("https://")
            && avatar_prefix(card.post).is_empty()
    });
    Some(match avatar {
        Some(url) => section(
            vec![text(header)],
            components::small_thumbnail(url, &author.name),
        ),
        None => text(header),
    })
}

fn reddit_title(post: &BuiltinPost, hidden: bool) -> Option<String> {
    if post.platform != Platform::Reddit {
        return None;
    }
    let title = escape_markdown(post.title.as_deref()?.trim());
    if title.is_empty() {
        return None;
    }
    Some(if hidden {
        format!("**{title}**")
    } else {
        format!("### {title}")
    })
}

/// Budget the main post after the note, reply, quote, media captions and footer are known.
fn fit_x_body(card: &V2Card<'_>, children: &mut Vec<Value>, index: usize, outside: usize) {
    let Some(content) = children
        .get(index)
        .and_then(|part| part["content"].as_str())
    else {
        return;
    };
    let len = content.chars().count();
    let other = outside + total_text_chars(&[], children) - len;
    let remaining = CUMULATIVE_TEXT_LIMIT.saturating_sub(other);
    if len <= remaining {
        return;
    }
    let available = remaining.max(240);
    if len > available {
        let cut = if hidden(card) {
            truncate_display(content, available)
        } else {
            clamp_body(content, available, None, card.options.lang)
        };
        children[index] = text(cut);
    }
    let label = card.options.lang.pick("Tam gönderiyi gör", "See full post");
    if let Some(button) = pager::text_button(&card.post.url, hidden(card), label) {
        children.insert(index + 1, components::row(vec![button]));
    }
}

pub(super) fn poll_components(
    poll: &super::twitter::XPoll,
    id: &str,
    lang: Lang,
    hidden: bool,
) -> Vec<Value> {
    let mut lines = vec![lang.pick("**Anket**", "**Poll**").to_owned()];
    for (label, votes) in &poll.choices {
        let pct =
            (u128::from(*votes) * 100 + u128::from(poll.total) / 2) / u128::from(poll.total.max(1));
        let bars = ((pct + 5) / 10) as usize;
        lines.push(format!(
            "{}{} **{pct}%** · {} ({votes})",
            "▰".repeat(bars),
            "▱".repeat(10 - bars),
            escape_markdown(label)
        ));
    }
    let ended = poll
        .ends
        .is_some_and(|end| end <= crate::utils::unix_secs() as i64);
    let mut summary = format!("{} {}", poll.total, lang.pick("oy", "votes"));
    if let Some(end) = poll.ends {
        let status = if ended {
            lang.pick("Bitti", "Ended")
        } else {
            lang.pick("Bitiş", "Ends")
        };
        summary.push_str(&format!(" · {status} <t:{end}:R>"));
    }
    lines.push(summary);
    let mut children = vec![text(spoiler_wrap(&lines.join("\n"), hidden))];
    if !hidden && !ended {
        let url = format!("https://x.com/i/status/{id}");
        children.push(components::row(vec![
            components::link_button(lang.pick("X’te oy ver", "Vote on X"), &url, None),
            components::action_button(
                lang.pick("Sonuçları yenile", "Refresh results"),
                format!("rtext:0:a:poll/{id}"),
                false,
            ),
        ]));
    }
    children
}

/// Generic card layout: author line, title (Reddit), body text, community note, quotes, media
/// gallery, metrics and footer. Used by every post without a platform-specific card.
fn generic_children(card: &V2Card<'_>, outside: usize) -> Vec<Value> {
    let mut children: Vec<Value> = Vec::new();
    let hidden = hidden(card);
    children.extend(author_header(card));

    let mut body = reddit_title(card.post, hidden)
        .into_iter()
        .collect::<Vec<_>>();
    let post_text = card.post.text.trim();
    // The Reddit body is shortened to the remaining budget once the rest of the card is built
    // (below).
    let reddit_body = card.post.platform == Platform::Reddit && !post_text.is_empty();
    let body_index = body.len();
    if !post_text.is_empty() && !reddit_body {
        body.push(escape_block_markers(post_text));
    }
    let body_pos = children.len();
    if let Some(poll) = &card.post.x.poll
        && let Some(path) = super::twitter::compact_path(&card.post.url)
        && let Some(id) = path.strip_prefix("i/status/")
    {
        children.extend(poll_components(poll, id, card.options.lang, hidden));
    }
    if card.options.show_community_note
        && let Some(note) = card
            .post
            .community_note
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
    {
        children.push(community_note(
            card.post.platform,
            note,
            hidden,
            card.options.lang,
        ));
    }
    if let Some(mut preview) = link_preview_component(card) {
        if hidden {
            apply_spoiler_to_value(&mut preview);
        }
        children.push(preview);
    }
    // The post's own media sits above the quote (X layout); the quote's media stays below it.
    let mut quote_start = children.len();
    let QuoteLayout {
        nested_has_thumbnail,
        quote_shown,
        quote_note,
    } = append_quote(card, &mut children, hidden);
    let mut after_body = None;
    if reddit_body {
        // The user note, quote and preview count toward the same 4000 character limit. Past the
        // limit the longest text would be cut without a button, so the body shrinks to the
        // remaining space instead.
        let used = card.user_comment.map_or(0, |c| c.trim().chars().count())
            + total_text_chars(&[], &children)
            + body.iter().map(|part| part.chars().count()).sum::<usize>();
        let (shown, after) = reddit_body_parts(card.post, used, hidden, card.options.lang);
        body.insert(body_index, shown);
        after_body = after;
    }
    let mut has_x_body = false;
    if !body.is_empty() {
        // The Reddit title is a heading line; no blank line is needed before the text below it.
        let joined = match body.split_first() {
            Some((title, rest)) if title.starts_with("### ") && !rest.is_empty() => {
                format!("{title}\n{}", rest.join("\n\n"))
            }
            _ => body.join("\n\n"),
        };
        let wrapped = spoiler_wrap(&joined, hidden);
        if !wrapped.is_empty() {
            has_x_body = card.post.platform == Platform::Twitter;
            let parts =
                if !hidden && !matches!(card.post.platform, Platform::Twitter | Platform::Reddit) {
                    components::expandable(wrapped, 500, card.options.lang)
                } else {
                    vec![text(wrapped)]
                };
            quote_start += parts.len();
            children.splice(body_pos..body_pos, parts);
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
        if let Some(caption) = x_media_caption(card) {
            at += 1;
            children.insert(at, text(format!("-# {caption}")));
        }
        // Only images with a remote URL are paged (not downloaded `attachment://` files).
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
    // Small gap without a line after the quote, so the metrics do not read as the quote's metrics.
    if quote_shown {
        children.push(components::separator(false, 1));
    }
    if let Some(metrics) = metrics_line(card.post, card.options, card.emojis) {
        children.push(text(metrics));
    }
    if card.post.platform == Platform::Twitter
        && let Some(button) = pager::thread_button(card.post, hidden, card.options.lang)
    {
        children.push(components::row(vec![button]));
    }
    children.push(text(meta_line(card)));

    if has_x_body {
        fit_x_body(card, &mut children, body_pos, outside);
    }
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
        // If the post has **no media**, the quote's own quote is shown too: X's card shows three
        // posts (main + quote + nested quote) in chains without media. With media the card focuses
        // on it and the chain stays at two levels.
        let nested = if card.post.media.is_empty() {
            quote.quote.as_deref()
        } else {
            None
        };

        // A quote's single image (when the post has no media) becomes a thumbnail beside the quote
        // text: in the large gallery it looked like it belonged to the main post.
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
        // When the post's own media fills the gallery, the quote's media stays out of it: like on X
        // it becomes a thumbnail beside the quote (cover for a video) with a dimmed type/duration
        // label below.
        let quote_preview = (!hidden && !quote_hidden && !card.post.media.is_empty())
            .then(|| quote_media_preview(quote))
            .flatten();
        // The quote stays a separate block on a hidden card too: merged into the body, its header
        // read like a second author line.
        if let Some(component) = quote_component(
            quote,
            card.emojis,
            card.options,
            hidden || quote_hidden,
            !hidden && !quote_hidden,
        ) {
            // A thin divider with a large vertical gap before the quote separates it from the card
            // body.
            children.push(separator());
            quote_shown = true;
            nested_has_thumbnail = quote_image.is_some();
            let quote_preview_complete = quote_preview.is_some()
                && matches!(quote.media.as_slice(), [m] if m.kind == MediaKind::Image);
            children.push(quote_with_media(
                component,
                quote_image.map(|url| (url, card.post)),
                quote_preview,
                quote,
            ));
            let quote_media_shown = quote_preview_complete
                || (card.post.media.is_empty() && !quote.sensitive && !quote.source_spoiler);
            children.extend(quote_more(
                card,
                quote,
                hidden || quote_hidden,
                quote_media_shown,
            ));
        }
        // The quote's community note belongs to the quote (and its media in the gallery): it goes
        // in after the gallery.
        if card.options.show_community_note
            && let Some(note) = quote
                .community_note
                .as_deref()
                .map(str::trim)
                .filter(|n| !n.is_empty())
        {
            quote_note = Some(community_note(
                quote.platform,
                note,
                hidden || quote_hidden,
                card.options.lang,
            ));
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
            // A nested quote gets its own divider; its header line (`**Name** [@user](link)`) shows
            // that it is a different post.
            children.push(separator());

            // In a three-post chain, when the only media is a single image of the innermost tweet,
            // it is shown as a thumbnail beside the quote text (Section accessory) instead of a
            // large gallery, like X does.
            if is_nested_image && let Some(image_url) = card.resolved.images.first() {
                // On a hidden card the alt text would reveal the content.
                let alt_source = (!hidden).then_some(card.post);
                let accessory = with_alt(thumbnail(image_url, hidden), alt_source, image_url);
                children.push(section(vec![component], accessory));
                nested_has_thumbnail = true;
            } else {
                children.push(component);
            }
            let nested_hidden = hidden || quote_hidden || nested.sensitive;
            let nested_media_shown = card.post.media.is_empty()
                && quote.media.is_empty()
                && !quote_hidden
                && !quote.source_spoiler
                && !nested.sensitive
                && !nested.source_spoiler;
            children.extend(quote_more(card, nested, nested_hidden, nested_media_shown));
        }
    }
    QuoteLayout {
        nested_has_thumbnail,
        quote_shown,
        quote_note,
    }
}

/// Line below a shortened quoted tweet with a button on its right edge that opens the full text (see
/// [`pager::text_page`]). `None` if the quote is shown whole or its text cannot be paged.
fn quote_more(
    card: &V2Card<'_>,
    quote: &BuiltinPost,
    hidden: bool,
    media_shown: bool,
) -> Option<Value> {
    let chars = |post: &BuiltinPost| post.text.chars().count();
    let lines = quote.text.lines().filter(|line| !line.trim().is_empty());
    // Past the message's text limit the longest text is cut (see `enforce_cumulative_text_limit`).
    // With media in the post, `append_quote` leaves the nested quote out.
    let shown = if card.post.media.is_empty() { 3 } else { 2 };
    let posts = || std::iter::successors(Some(card.post), |post| post.quote.as_deref()).take(shown);
    let total = card.user_comment.map_or(0, |note| note.chars().count())
        + posts().map(chars).sum::<usize>()
        + REDDIT_FOOTER_RESERVE;
    let cut_by_limit =
        total > CUMULATIVE_TEXT_LIMIT && posts().all(|post| chars(post) <= chars(quote));
    let lang = card.options.lang;
    if lines.count() <= QUOTE_LINES && !cut_by_limit {
        if quote.platform != Platform::Twitter || quote.media.is_empty() || media_shown {
            return None;
        }
        let label = match quote.media.as_slice() {
            [m] if m.kind == MediaKind::Gif => lang.pick("GIF’i oynat", "Play GIF"),
            [m] if m.kind == MediaKind::Video => lang.pick("Videoyu oynat", "Play video"),
            _ => lang.pick("Alıntı medyasını gör", "View quoted media"),
        };
        return Some(components::row(vec![pager::text_button(
            &quote.url, hidden, label,
        )?]));
    }
    let label = lang.pick("Tam gönderiyi gör", "See full post");
    let button = pager::text_button(&quote.url, hidden, label)?;
    let note = lang.pick("-# Alıntı kısaltıldı", "-# Quote shortened");
    Some(section(vec![text(note)], button))
}

/// Longest body shown for a Reddit text post; the rest is read with the "Devamını oku" button.
const REDDIT_BODY_LIMIT: usize = 2500;
/// Minimum body shown when the user note is long (the old default).
const REDDIT_BODY_MIN: usize = 700;
/// Reserved for the metrics and footer lines added after the body.
const REDDIT_FOOTER_RESERVE: usize = 400;
/// Maximum lines and characters of the parent post shown as reply context.
const REPLY_CONTEXT_LINES: usize = 3;
const REPLY_CONTEXT_CHARS: usize = 220;
/// Maximum non-empty lines shown in a quote block.
const QUOTE_LINES: usize = 6;

fn is_own_reply(post: &BuiltinPost, parent: &BuiltinPost) -> bool {
    let handle = parent.author.handle.trim();
    !handle.is_empty() && handle.eq_ignore_ascii_case(post.author.handle.trim())
}

/// Compact top `Container` showing the replied-to post above the main reply card.
///
/// Separating the parent into its own muted container keeps the reading order chronological
/// (parent on top, reply below) without blurring which post was shared. If the platform supplied
/// the parent's text/media (and the card is not hidden), up to 3 lines / 220 characters and a
/// small thumbnail (`size: 4`) appear inside it.
fn reply_parent_card(post: &BuiltinPost, hidden: bool, lang: Lang) -> Option<Value> {
    let parent = post.reply_to.as_deref()?;
    let url = parent.url.trim();
    let handle = parent.author.handle.trim();
    let same = is_own_reply(post, parent);
    let mut lines = vec![if same {
        lang.pick(
            format!("-# Thread'in devamı · [önceki gönderi ↗]({url})"),
            format!("-# Continues a thread · [previous post ↗]({url})"),
        )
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
        format!("-# {who} · [{} ↗]({url})", lang.pick("gönderi", "post"))
    }];

    let mut more = None;
    let mut thumb: Option<&str> = None;
    if !hidden && !parent.sensitive {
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
        if parent.platform == Platform::Twitter && (truncated || !parent.media.is_empty()) {
            more = pager::text_button(
                url,
                false,
                lang.pick("Önceki gönderiyi oku", "Read previous post"),
            );
        }
        thumb = reply_thumb_url(parent);
        if thumb.is_none() && !parent.media.is_empty() {
            match shown.last_mut() {
                Some(last) => last.push_str(" 🖼️"),
                None => shown.push("🖼️".to_string()),
            }
        }
        lines.extend(shown.into_iter().map(|line| format!("-# {line}")));
    }

    let block = match thumb {
        Some(url) => components::section(
            vec![text(lines.join("\n"))],
            components::small_thumbnail(
                url,
                lang.pick("Yanıtlanan gönderi görseli", "Replied-to post image"),
            ),
        ),
        None => text(lines.join("\n")),
    };
    let mut parts = vec![block];
    if let Some(button) = more {
        parts.push(components::row(vec![button]));
    }
    Some(components::container(None, parts))
}

/// X-style `Replying to @user` subtext placed right below the reply author's line inside the main
/// card. Omitted for a self-reply thread because the top container already labels it as a thread.
fn reply_signature(post: &BuiltinPost, lang: Lang) -> Option<String> {
    let parent = post.reply_to.as_deref()?;
    if is_own_reply(post, parent) {
        return None;
    }
    let url = parent.url.trim();
    let handle = parent.author.handle.trim();
    let name = parent.author.name.trim();
    let target = if !handle.is_empty() {
        format!("[@{}]({url})", escape_markdown(handle))
    } else if !name.is_empty() {
        format!("[{}]({url})", escape_markdown(name))
    } else {
        return None;
    };
    Some(lang.pick(
        format!("-# {target} kullanıcısına yanıt olarak"),
        format!("-# Replying to {target}"),
    ))
}

/// Thumbnail URL for a replied-to post's first visual item: images use `url`, videos/GIFs use
/// their `poster` image (Discord Thumbnails do not accept videos).
fn reply_thumb_url(parent: &BuiltinPost) -> Option<&str> {
    parent.media.iter().find_map(|item| {
        let candidate = match item.kind {
            MediaKind::Image => Some(item.url.as_str()),
            MediaKind::Video | MediaKind::Gif => item.poster.as_deref(),
        };
        candidate
            .map(str::trim)
            .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
    })
}

/// In plain-text sources (X, Bluesky, Instagram, TikTok) a line-start `>`, `#` or `-#` would become
/// a quote/heading/subtext in Discord, so it is escaped. Reddit's own markdown is intentional; the
/// caller skips this for it.
pub(super) fn escape_block_markers(text: &str) -> String {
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

/// Visible part of the Reddit body and the component below it. `used`: text of the rest of the
/// card.
///
/// On an open card the rest sits in a collapsed section, so the card stays short while the whole
/// text budget is used. A body that exceeds even the budget gets a "Devamını oku" button at the end
/// of the section. A hidden card has no section.
fn reddit_body_parts(
    post: &BuiltinPost,
    used: usize,
    hidden: bool,
    lang: Lang,
) -> (String, Option<Value>) {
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
        read_more = pager::read_more_row(post, hidden, lang);
    }
    let link = read_more.is_none().then_some(post.url.as_str());
    let shown = clamp_body(text_body, limit, link, lang);
    match components::split_preview(&shown, REDDIT_PREVIEW_CHARS).filter(|_| !hidden) {
        Some((head, tail)) => {
            let mut inside = vec![text(tail)];
            inside.extend(read_more);
            let more = components::collapsible(components::show_more(lang), inside);
            (head.to_string(), Some(more))
        }
        None => (shown, read_more),
    }
}

/// Characters of the body visible on an open card; the rest is in the collapsible section.
const REDDIT_PREVIEW_CHARS: usize = 600;

/// Shortens a long body, at a paragraph end when possible. The rest is read in Discord with the
/// button below the card; if no button can be built, a `Devamını oku` link (`url`) is appended.
fn clamp_body(text: &str, max: usize, url: Option<&str>, lang: Lang) -> String {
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
        // Stays inline: a `-#` line would not work inside a spoiler (`||…||`).
        Some(url) => format!(
            "{cut}{ellipsis} [{}]({url})",
            lang.pick("Devamını oku", "Read more")
        ),
        None => format!("{cut}{ellipsis}"),
    }
}

/// X's "Readers added context" block (community note).
///
/// The whole note is **one block quote** with every line prefixed `> `. A bare `>` or an empty
/// quote line is never produced: Discord draws those as a separate empty strip, i.e. a stray `>`
/// (same reason as in `quote_component`). The note's own blank lines are dropped (see
/// `link_preview_component`).
fn community_note(platform: Platform, note: &str, hidden: bool, lang: Lang) -> Value {
    if platform != Platform::Twitter {
        return text(spoiler_wrap(
            &format!(
                "-# 🔎 {}\n{note}",
                lang.pick("Topluluk Notu", "Community Note")
            ),
            hidden,
        ));
    }

    let mut lines = Vec::new();
    lines.extend(
        note.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| format!("> {line}")),
    );
    components::collapsible(
        lang.pick("👥 Topluluk notu", "👥 Readers added context"),
        vec![text(spoiler_wrap(&lines.join("\n"), hidden))],
    )
}

/// `{"type": 10, "content": ...}`: a text component with markdown support.
///
/// Content within the limit is **not copied** (a card has dozens of components); only content that
/// is really too long is shortened.
fn text(content: impl Into<String>) -> Value {
    let content = content.into();
    let content = if content.len() <= TEXT_DISPLAY_LIMIT {
        content
    } else {
        truncate_display(&content, TEXT_DISPLAY_LIMIT)
    };
    components::text(content)
}

/// The card's **top line** (author/identity).
///
/// The name is bold: `**Name <:verified:> ([@user](profile))**` on X and `**[r/sub](subreddit)** •
/// flair • Posted by [u/user](profile)` on Reddit. Dimmed lines (`-# `) are only for metrics, the
/// translation note and the link.
///
/// The avatar is not a Thumbnail (that opens a large slot at the top right). On X a cached avatar
/// sits before the name at emoji size (see `avatar_emoji`).
fn header_line(post: &BuiltinPost, emojis: &EmojiSettings) -> String {
    // For a post without a known identity (OG only) the author is the platform name, which the
    // footer already shows.
    if post.author.handle.trim().is_empty()
        && post.author.name.trim() == post.platform.display_name()
    {
        return String::new();
    }
    if post.platform == Platform::Reddit {
        // Community and author are on the small gray line; the title below stays large.
        let body = reddit_header_body(post);
        return if body.trim().is_empty() {
            body
        } else {
            format!("-# {body}")
        };
    }
    author_line(post, emojis)
}

/// Body of the Reddit top line, following Reddit's built-in preview:
/// `[r/sub](subreddit) • <flair> • Posted by [u/user](profile)`.
///
/// The community label (`extra_label`) and flair are shown **here**, so the footer does not repeat
/// them. `u/user` is clickable when the profile link is known.
fn reddit_header_body(post: &BuiltinPost) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(label) = post
        .extra_label
        .as_deref()
        .map(str::trim)
        .filter(|label| !label.is_empty())
    {
        // The first part is the community (`r/sub`): bold and linked to the subreddit. The rest,
        // like the flair, stays plain. On a reply card the first part is `Yanıt`, which gets no
        // link.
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
    // The adapter supplies the name as `u/user`; the prefix is written once, here.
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

/// Author text as `Name <:verified:...> ([@user](profile))` (the caller decides weight and scale).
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

    // Bold name, regular-weight username: the X/Bluesky hierarchy. A name equal to the username (or
    // a missing name) is not repeated; the name itself becomes the link.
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

/// The cached avatar emoji plus a space on a card that is not hidden; otherwise empty.
fn avatar_prefix(post: &BuiltinPost) -> String {
    post.author
        .avatar
        .as_deref()
        .filter(|_| !post.sensitive)
        .and_then(super::avatar_emoji::cached)
        .map(|emoji| format!("{emoji} "))
        .unwrap_or_default()
}

/// Quoted post: a one-line header `**Name** ✓ [@user](quote link) · <t:…:R>` directly followed by
/// the quoted text in the **same block quote** (X layout: name, username, time; the left strip and
/// divider mark it as a quote).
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
    // Same hierarchy as the author line: bold white name with a single blue link beside it. The
    // link opens the quote itself (as clicking a quote does on X), or the profile when there is no
    // address.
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
    // A name equal to the username (or a missing username) is not repeated; the name itself is the
    // link.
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
    // The avatar would stay outside the spoiler of a hidden quote: the caller asks for it only on
    // open ones.
    if avatar {
        header.insert_str(0, &avatar_prefix(quote));
    }
    if options.show_timestamp
        && let Some(created_at) = quote.created_at
    {
        header.push_str(&format!(" · <t:{created_at}:R>"));
    }

    // The header is **inside** the quote block too, so it aligns with the quoted text and a single
    // left strip groups the whole quote (X/fxembed layout). There is **no empty quote line** after
    // the header:
    // Discord showed it as a separate empty strip, while consecutive `> ` lines form one quote. No
    // extra indentation or `-# ` subtext marks either: inside a block quote Discord applies only
    // inline rules, so `-# ` would show as plain text.
    let mut lines = vec![format!("> {header}")];
    // Blank lines are dropped (the quote stays one short block); a long quote is shortened with
    // `…`.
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

    // Discord does not draw a block quote inside `||...||`: the spoiler goes inside the quote (`>
    // ||...||`).
    let content = spoiler_wrap(&unquote(&lines.join("\n")), spoiler)
        .lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    Some(text(content))
}

fn x_media_caption(card: &V2Card<'_>) -> Option<String> {
    if card.post.platform != Platform::Twitter || hidden(card) {
        return None;
    }
    let lang = card.options.lang;
    match card.post.media.as_slice() {
        [item] if item.kind == MediaKind::Gif => Some("GIF".into()),
        [item] if item.kind == MediaKind::Video => {
            let mut fields = Vec::new();
            if let Some(s) = item.duration.filter(|&s| s > 0) {
                fields.push(format!("{}:{:02}", s / 60, s % 60));
            }
            if let (Some(w), Some(h)) = (item.width, item.height)
                && w > 0
                && h > 0
            {
                fields.push(format!("{w}×{h}"));
            }
            (!fields.is_empty()).then(|| fields.join(" · "))
        }
        [] | [_] => None,
        items => {
            let count = items.len();
            Some(if items.iter().all(|m| m.kind == MediaKind::Image) {
                lang.pick(format!("{count} fotoğraf"), format!("{count} photos"))
            } else {
                lang.pick(format!("{count} medya"), format!("{count} media items"))
            })
        }
    }
}

/// Thumbnail of the quote's first media (cover for a video; Thumbnail does not take videos) and its
/// dimmed label: `Video · 1:34`, `GIF`, or `4 medya` for more than one.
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

/// Thin divider plus a large gap, so the quote reads as a section of its own (`divider: true` draws
/// the line, `spacing: 2` is the large gap).
fn separator() -> Value {
    components::separator(true, 2)
}

/// `Media Gallery`: video + images, all inside the card.
///
/// A video is shown **alone**, without a cover image: with both, the gallery drew the two items
/// side by side.
///
/// If the post has no media, [`super::render::plan_media`] has already put the quote's media into
/// `card.resolved`. If it has its own, only that is shown. With `skip_images` (e.g. the quote's
/// image is a Section thumbnail) images are left out.
fn media_gallery(card: &V2Card<'_>, skip_images: bool) -> Option<Value> {
    let hidden = hidden(card);
    // The shared download plan represents one video. X can play mixed remote media directly.
    if !skip_images
        && card.post.platform == Platform::Twitter
        && card.resolved.attached_video.is_none()
    {
        let source = std::iter::successors(Some(card.post), |p| {
            p.quote
                .as_deref()
                .filter(|q| card.options.show_quote && !q.sensitive && !q.source_spoiler)
        })
        .find(|p| !p.media.is_empty());
        if let Some(post) = source
            && post.media.len() > 1
            && post.media.iter().any(|m| m.kind != MediaKind::Image)
            && card.options.max_images > 0
            && card
                .resolved
                .images
                .iter()
                .all(|s| !s.starts_with("attachment://"))
        {
            let count = post.media.len().min(usize::from(card.options.max_images));
            return Some(pager::gallery(&post.media[..count], hidden));
        }
    }
    let mut items: Vec<Value> = Vec::new();

    match (&card.resolved.attached_video, &card.resolved.video_link) {
        // A video attached as a file plays right inside the card.
        (Some(reference), _) => items.push(media_item(reference, hidden)),
        // If it could not be downloaded, the remote link plays inside the card (Discord plays
        // external videos too). No cover image is added, or the gallery would show two items.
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
    // Not added on a hidden card: the alt text would reveal the content.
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

/// Alt text supplied by the platform (media with the same address in the post or quote chain).
/// Discord limits `description` to 1024 characters.
pub(super) fn alt_text(post: &BuiltinPost, url: &str) -> Option<String> {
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

/// The quote component, with a thumbnail beside it if there is one: the quote's single image when
/// the post has no media (`image`, taken from the gallery), or the quote's first media when the
/// post has its own (`preview`: cover for a video, plus a dimmed type/duration label).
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

/// Adds the platform's alt text (`description`) to a thumbnail, with the gallery's rule: not on a
/// hidden card (no `post`).
fn with_alt(mut thumbnail: Value, post: Option<&BuiltinPost>, url: &str) -> Value {
    if let Some(alt) = post.and_then(|post| alt_text(post, url)) {
        thumbnail["description"] = json!(alt);
    }
    thumbnail
}

/// Thumbnail accessory.
fn thumbnail(url: &str, spoiler: bool) -> Value {
    json!({
        "type": THUMBNAIL,
        "media": { "url": url },
        "spoiler": spoiler,
    })
}

pub(super) fn media_item(url: &str, spoiler: bool) -> Value {
    json!({"media": {"url": url}, "spoiler": spoiler})
}

/// Metrics line: `-# <:comment:...> 6  <:rt:...> 27  <:like:...> 386  <:metric:...> 12.3K` Reddit
/// replies use a custom emoji and show the score (`likes`) between two vote arrows.
fn metrics_line(
    post: &BuiltinPost,
    options: &RenderOptions,
    emojis: &EmojiSettings,
) -> Option<String> {
    if !options.show_metrics || (post.stats.is_empty() && post.x.bookmarks.is_none()) {
        return None;
    }

    let stats = &post.stats;

    // Reddit: same layout as Discord's built-in preview, `⬆ N upvotes • 💬 M comments` (votes first,
    // then comments, no downvotes), with our own emojis.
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
    if let Some(count) = post.x.bookmarks {
        parts.push(format!("{} {}", emojis.bookmarks(), format_count(count)));
    }
    if let Some(views) = stats.views.filter(|views| *views > 0) {
        parts.push(format!("{} {}", emojis.views(), format_count(views)));
    }
    // X's own bar has no quote count; when known it is shown with the quote emoji.
    if stats.quotes > 0 {
        parts.push(format!("{} {}", emojis.quote(), format_count(stats.quotes)));
    }

    if parts.is_empty() {
        None
    } else {
        Some(format!("-# {}", parts.join("  ")))
    }
}

/// On a card with a quote the main post's time moves from the footer to the author line (`**Name**
/// ✓ @user · <t:…:R>`): the quote header also has its time beside the name. Without a quote the
/// time stays in the footer.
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

/// Last line of the card: `-# <:twitter:...> • <t:...:R> • [Link](post)`
fn meta_line(card: &V2Card<'_>) -> String {
    let post = card.post;
    let mut parts: Vec<String> = Vec::new();

    // The platform mark is **always leftmost**: a custom emoji for X, Instagram, Reddit and
    // Bluesky, the platform name for the others.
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

    // Thread position right after the platform: `🧵 2/4`.
    if let Some((index, total)) = post.thread_position.filter(|(_, total)| *total > 1) {
        parts.push(format!("🧵 {index}/{total}"));
    }

    // On Reddit the community label (`extra_label`) is in the **top line** (see
    // `reddit_header_line`) and not repeated in the footer.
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

    // The translation note is **inline code** (backticks) **right beside the time**:
    // `Portekizce'den çevrildi`
    if let Some(translation) = &post.translation {
        parts.push(format!(
            "`{}`",
            super::translate::translated_from_note(
                translation.source.as_deref(),
                card.options.lang
            )
        ));
    }

    // The post link is inside the card.
    let link = format!("[Link]({})", post.url);
    parts.push(link);

    // Sender: when the card is sent as the bot (impersonation off), whoever posted the link appears
    // at the end of the last line as plain `@user`. `allowed_mentions` keeps it from pinging (see
    // `card_allowed_mentions`).
    if let Some(sender) = card.sender {
        parts.push(format!(
            "{}: <@{sender}>",
            card.options.lang.pick("Gönderen", "Shared by")
        ));
    }

    // No separate "open video" link for a video that could not be downloaded: it already plays in
    // the card's Media Gallery.
    format!("-# {}", parts.join(" • "))
}

/// Shortens text while keeping the closing mark of `||...||`: cutting it would reveal the hidden
/// (sensitive/spoiler) text.
fn truncate_display(content: &str, max: usize) -> String {
    match content
        .strip_prefix("||")
        .and_then(|rest| rest.strip_suffix("||"))
    {
        // Keep the closing mark of a single outer spoiler block.
        Some(inner) if !inner.contains("||") && max >= 5 && content.chars().count() > max => {
            format!("||{}||", truncate_chars(inner, max - 4))
        }
        _ => {
            let out = truncate_chars(content, max);
            // With several spoilers, a cut inside an open `||` block gets a new closing mark so
            // nothing hidden is revealed.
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

/// Strips the `> ` prefixes of a quote folded into a spoiler: Discord draws no block quote inside
/// `||...||`, so the lines would show a plain `>`.
fn unquote(content: &str) -> String {
    content
        .lines()
        .map(|line| line.strip_prefix("> ").unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `content` field of a text component.
fn content_of(component: &Value) -> String {
    component["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Wraps the text of sensitive posts in a spoiler.
fn spoiler_wrap(text: &str, spoiler: bool) -> String {
    if !spoiler || text.is_empty() {
        return text.to_string();
    }
    // An inner `||` would end the hiding early; a single `|` at the edge would produce `|||`.
    let cleaned = text.replace("||", "");
    let trimmed = cleaned.trim_matches('|');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("||{trimmed}||")
    }
}

/// Should the card content be hidden? Yes if the post is marked sensitive (`post.sensitive`) **or**
/// the user wrapped the link in `||spoiler||` (`is_spoiler`): text goes into `||...||` and gallery
/// items are marked `spoiler`, matching `||link||` in the classic embed flow.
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

/// Footer lines starting with `-# ` stay outside the spoiler.
fn is_footer(component: &Value) -> bool {
    component["content"]
        .as_str()
        .is_some_and(|c| c.starts_with("-#"))
}

/// Merges the text components of a list into one: one spoiler, one click.
fn merge_text_displays(components: &mut Vec<Value>) {
    let idx: Vec<usize> = components
        .iter()
        .enumerate()
        .filter(|(_, c)| {
            c["type"] == TEXT_DISPLAY
                && c["content"].is_string()
                && c.get("id").is_none()
                && !is_footer(c)
        })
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
        // The "Devamını oku" pages open hidden as well.
        if let Some(path) = object
            .get("custom_id")
            .and_then(Value::as_str)
            .and_then(|id| id.strip_prefix("rtext:0:a:"))
        {
            let id = format!("{}0:s:{path}", pager::TEXT_CUSTOM_ID_PREFIX);
            object.insert("custom_id".to_string(), Value::String(id));
        }
        if object.contains_key("media") {
            object.remove("description");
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

/// Uploaded files are referenced as `attachment://<file name>`, so the payload must list them (id +
/// name).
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
            "https://x.com/user/status/1",
            Author::new("Culture Base", "Culture3ase"),
        );
        post.text = "hello world".to_string();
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

    /// The main card is the last `Container` in the component list (a reply card places its
    /// parent context in a compact `Container` right above it).
    fn container(payload: &Value) -> &Value {
        payload["components"]
            .as_array()
            .expect("component list")
            .iter()
            .rfind(|component| component["type"] == CONTAINER)
            .expect("card (container) component")
    }

    fn containers(payload: &Value) -> Vec<&Value> {
        payload["components"]
            .as_array()
            .expect("component list")
            .iter()
            .filter(|component| component["type"] == CONTAINER)
            .collect()
    }

    /// Top-level components **outside** the card (container).
    fn top_level(payload: &Value) -> Vec<String> {
        payload["components"]
            .as_array()
            .expect("component list")
            .iter()
            .filter(|component| component["type"] == TEXT_DISPLAY)
            .map(|component| component["content"].as_str().unwrap().to_string())
            .collect()
    }

    fn components(payload: &Value) -> &Vec<Value> {
        container(payload)["components"]
            .as_array()
            .expect("component list")
    }

    #[test]
    fn hidden_dynamic_body_keeps_its_id_and_media_hides_alt() {
        let mut tree = vec![
            text("header"),
            json!({"type":TEXT_DISPLAY,"id":123,"content":"body"}),
            components::thumbnail("https://example.org/a", "secret"),
        ];
        apply_spoiler_to_components(&mut tree);
        assert_eq!(tree[1]["id"], 123);
        assert_eq!(tree[1]["content"], "||body||");
        assert_eq!(tree[2]["spoiler"], true);
        assert!(tree[2].get("description").is_none());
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
    fn product_layout_keeps_private_and_long_notes_in_classic_embeds() {
        let mut post = sample_post();
        post.custom_card = Some(super::super::CustomCard {
            components: vec![text("item")],
            embed: Some(json!({"title":"item"})),
            accent_color: None,
            video_components: None,
            buttons: vec![],
        });
        let (options, emojis, resolved) = (options(), emojis(), ResolvedMedia::default());
        let mut c = card(&post, &options, &resolved, &emojis);
        assert_eq!(build_payload(&c)["flags"], COMPONENTS_V2_FLAG);
        c.spoiler = true;
        assert!(
            build_payload(&c)["embeds"][0]["description"]
                .as_str()
                .unwrap()
                .starts_with("||")
        );
        c.spoiler = false;
        let note = "n".repeat(3500);
        c.user_comment = Some(&note);
        assert_eq!(build_payload(&c)["embeds"][0]["description"], note);

        post.custom_card.as_mut().unwrap().embed = Some(json!({
            "title": "item",
            "description": "d".repeat(3000),
            "fields": [{"name": "Spec", "value": "v".repeat(500)}],
        }));
        let long_note = "n".repeat(4000);
        c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(&long_note);
        assert!(components::fits_message(&build_payload(&c)));
        c.spoiler = true;
        assert!(components::fits_message(&build_payload(&c)));
    }

    #[test]
    fn embed_card_is_a_classic_message_with_button_and_comment() {
        let mut post = sample_post();
        let row = json!({"type": 1, "components": [{"type": 2, "style": 5, "label": "Aç", "url": "https://x"}]});
        let embed = json!({
            "title": "Product", "description": "# 10 TL", "thumbnail": {"url": "https://x/a.jpg"},
            "author": {"name": "Shop · Brand"}, "footer": {"text": "seller X"},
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
        assert!(payload.get("flags").is_none(), "V2 flag missing");
        assert_eq!(payload["embeds"], json!([embed]));
        assert_eq!(payload["components"], json!([row]));
        assert_eq!(payload["content"], "bak buna");

        // Spoiler: the image is dropped, title and text go into `||…||`; the cached card stays
        // unchanged.
        c.spoiler = true;
        let hidden = build_payload(&c);
        let e = &hidden["embeds"][0];
        for key in ["thumbnail", "title", "author", "footer", "fields"] {
            assert!(e.get(key).is_none(), "{key} must not stay on a hidden card");
        }
        assert_eq!(e["description"], "||**Product**\n10 TL\nRenk: Siyah||");
        assert_eq!(post.custom_card.as_ref().unwrap().embed, Some(embed));

        // A note over 2000 characters is not cut: it becomes a separate embed above the card.
        c.spoiler = false;
        let long = "a".repeat(2500);
        c.user_comment = Some(&long);
        let payload = build_payload(&c);
        assert!(payload.get("content").is_none());
        assert_eq!(payload["embeds"][0]["description"], long);
        assert_eq!(payload["embeds"][1]["title"], "Product");
    }

    #[test]
    fn sensitive_custom_card_hides_text_and_media_without_mutating_source_card() {
        let mut post = sample_post();
        let source_components = vec![json!({
            "type": SECTION,
            "components": [{"type": TEXT_DISPLAY, "content": "Spotify title"}],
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
        assert_eq!(section["components"][0]["content"], "||Spotify title||");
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

        // A remote link (MP3 for Spotify) does not go into the gallery.
        let remote_only = ResolvedMedia {
            video_link: Some("https://p.scdn.co/mp3-preview/abc".to_string()),
            ..ResolvedMedia::default()
        };
        let payload = build_payload(&card(&post, &options, &remote_only, &emojis));
        assert!(gallery_urls(&payload).is_empty());

        // A Twitch clip plays from the signed MP4 address until the file is attached.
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

        // A card's own video layout is used when present; the gallery goes below the first
        // component.
        post.custom_card.as_mut().unwrap().video_components =
            Some(vec![json!({"type": TEXT_DISPLAY, "content": "compact"})]);
        let payload = build_payload(&card(&post, &options, &attached, &emojis));
        let children = container(&payload)["components"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(children.len(), 2);
        assert_eq!(children[0]["content"], "compact");
        assert_eq!(children[1]["type"], MEDIA_GALLERY);
        let payload = build_payload(&card(&post, &options, &remote_only, &emojis));
        assert_eq!(
            container(&payload)["components"][0]["type"],
            SECTION,
            "without a video the compact layout is not used"
        );

        // On a sensitive post the gallery item is a spoiler too.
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
            "the colored left bar was removed: {}",
            container(&payload)
        );
        assert!(
            payload.get("content").is_none(),
            "v2 messages do not use content"
        );
        assert_eq!(payload["attachments"], json!([]));
    }

    #[test]
    fn author_line_matches_the_x_layout() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        // Bold name, regular-weight username (the X hierarchy).
        assert_eq!(
            texts(&payload)[0],
            "**Culture Base** <:verified:1553709836859084841> [@Culture3ase](https://x.com/Culture3ase)"
        );
        // No avatar/image component (Section/Thumbnail).
        assert!(
            !components(&payload)
                .iter()
                .any(|c| c["type"] == 9 || c["type"] == 11),
            "the author line must have no section/thumbnail"
        );
    }

    #[test]
    fn cached_avatar_sits_before_the_name_only_on_visible_cards() {
        // The cache is process-wide: this address belongs to this test only.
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
            "no avatar on a hidden card"
        );
    }

    #[test]
    fn underscored_usernames_stay_clean_in_the_author_line() {
        // Regression: escaping `_` made the card show `world\_record\_egg`. Discord does not treat
        // an intra-word `_` as emphasis, so no escape is needed.
        let mut post = sample_post();
        post.author.name = "Just An Egg".to_string();
        post.author.handle = "world_record_egg".to_string();
        post.author.profile_url = Some("https://x.com/world_record_egg".to_string());

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let author = texts(&payload)[0].clone();

        assert!(author.contains("world_record_egg"), "username: {author}");
        assert!(
            !author.contains('\\'),
            "no escape character may appear in the username: {author}"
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
        post.title = Some("Title".into());
        post.text = "body ".repeat(320); // ~1900 characters, below the default limit
        let note = "not ".repeat(500); // 2000 characters
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let mut c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(&note);
        let payload = build_payload(&c);

        assert_eq!(
            top_level(&payload),
            vec![note.trim().to_string()],
            "the note must not be cut"
        );
        let has_button = payload
            .to_string()
            .contains(&format!("\"custom_id\":\"{}", pager::TEXT_CUSTOM_ID_PREFIX));
        assert!(
            has_button,
            "the rest of the shortened body must stay readable"
        );
    }

    #[test]
    fn long_parent_quote_shrinks_reply_body_with_button() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/def/",
            Author::new("u/a", "a"),
        );
        post.text = "reply ".repeat(400); // ~2400 characters, below the default limit
        let mut parent = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/ust/",
            Author::new("u/b", "b"),
        );
        parent.text = "parent ".repeat(340); // a single paragraph, ~2400 characters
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
                    .is_some_and(|t| t.starts_with("reply"))
            })
            .unwrap();
        assert_eq!(
            more_button(&children[at + 1])["custom_id"],
            "rtext:0:a:comments/abc/_/def",
            "the rest of the shortened reply must stay readable"
        );
    }

    #[test]
    fn user_comment_is_sent_above_the_card_like_a_user_message() {
        let post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        let mut card = card(&post, &options, &resolved, &emojis);
        card.user_comment = Some("  look at this\nperfect  ");
        let payload = build_payload(&card);

        // The user's text sits **outside** the card, on top, and is not turned into a quote (`>`).
        assert_eq!(
            top_level(&payload),
            vec!["look at this\nperfect".to_string()]
        );
        assert_eq!(
            payload["components"][0]["type"], TEXT_DISPLAY,
            "the user's text must be above the card"
        );
        assert_eq!(
            payload["components"][1]["type"], CONTAINER,
            "the card must be below the user's text"
        );
        assert!(
            !texts(&payload)
                .iter()
                .any(|text| text.contains("look at this")),
            "the user's text must not be inside the card: {:?}",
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
            "without a comment there is no text component on top"
        );
        assert_eq!(
            payload["components"].as_array().unwrap().len(),
            1,
            "only the card"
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
            texts.iter().any(|t| t == "hello world"),
            "post text: {texts:?}"
        );

        assert!(
            texts.iter().any(|t| t
                == "-# <:comment:1553712370302451782> 6  <:rt:1553712344939495424> 27  <:like:1553712395057365102> 386  <:metric:1553712416242798712> 12.3K"),
            "metrics line: {texts:?}"
        );

        let meta = texts.last().expect("last line");
        assert_eq!(
            meta,
            "-# <:twitterx:1476614201207292035> • <t:1714998896:R> • [Link](https://x.com/user/status/1)"
        );
        assert!(
            !meta.contains("Botgek"),
            "the card must not have a brand line: {meta}"
        );
        assert!(!meta.contains("<https://"), "no link tricks: {meta}");
    }

    #[test]
    fn x_menu_only_offers_visible_destinations() {
        let mut post = sample_post();
        let mut quote = post.clone();
        quote.url = "https://x.com/other/status/22".into();
        post.quote = Some(Box::new(quote));
        let mut opts = options();
        opts.show_quote = true;
        let render = |post: &BuiltinPost| {
            build_payload(&card(post, &opts, &ResolvedMedia::default(), &emojis()))
        };
        let payload = render(&post);
        assert!(components::fits_message(&payload));
        // Top-level must not hold an Action Row with Overflow Menu (type 25), or serenity 0.12
        // fails to deserialize INTERACTION_CREATE events for every button on the message.
        assert!(
            payload["components"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| c["type"] != components::ACTION_ROW)
        );
        let menu = &components(&payload).last().unwrap()["components"][1];
        assert_eq!(menu["type"], components::OVERFLOW_MENU);
        assert_eq!(
            menu["groups"][0]["components"][1]["url"],
            "https://x.com/other/status/22"
        );
        post.quote.as_mut().unwrap().sensitive = true;
        assert!(
            components(&render(&post))
                .iter()
                .all(|c| c["components"][1]["type"] != components::OVERFLOW_MENU)
        );
    }

    #[test]
    fn poll_results_are_read_only_and_spoiler_safe() {
        let mut post = sample_post();
        post.x.poll = Some(super::super::twitter::XPoll {
            choices: vec![("A".into(), 0), ("B".into(), 0)],
            total: 0,
            ends: Some(4102444800),
        });
        let payload = build_payload(&card(
            &post,
            &options(),
            &ResolvedMedia::default(),
            &emojis(),
        ));
        assert!(payload.to_string().contains("rtext:0:a:poll/1"));
        assert!(texts(&payload).iter().any(|t| t.contains("0%")));
        let poll = post.x.poll.as_mut().unwrap();
        let hidden = poll_components(poll, "1", Lang::Tr, true);
        assert_eq!(hidden.len(), 1);
        assert!(hidden[0]["content"].as_str().unwrap().starts_with("||"));
        poll.ends = Some(1);
        assert_eq!(poll_components(poll, "1", Lang::Tr, false).len(), 1);
    }

    #[test]
    fn twitter_community_note_matches_the_readers_context_layout() {
        let mut post = sample_post();
        // Includes the note's own blank line, the source of the stray `>` bug.
        post.community_note = Some(
            "First line.\n\nSecond line: https://example.com/note\n   \nThird line.".to_string(),
        );
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let notes: Vec<_> = components(&payload)
            .iter()
            .filter(|c| c["type"] == components::COLLAPSIBLE)
            .collect();
        assert_eq!(notes.len(), 1);
        let item = &notes[0]["items"][0];
        assert_eq!(item["label"], "👥 Topluluk notu");
        assert_ne!(item["expanded"], true);
        let note = item["components"][0]["content"].as_str().unwrap();
        assert_eq!(
            note,
            "> First line.\n> Second line: https://example.com/note\n> Third line."
        );
        let hidden = community_note(Platform::Twitter, "secret", true, Lang::En);
        assert_eq!(hidden["items"][0]["label"], "👥 Readers added context");
        assert_eq!(
            hidden["items"][0]["components"][0]["content"],
            "||> secret||"
        );
        // No bare `>` or empty quote line: Discord drew those as a stray `>` / separate empty strip
        // (same rule as `quote_component`).
        assert!(
            !note.lines().any(|line| line.trim() == ">"),
            "no bare/empty quote line allowed: {note}"
        );
        // The whole note stays one block quote (every line starts with `> `).
        assert!(
            note.lines().all(|line| line.starts_with("> ")),
            "the whole note must be a block quote: {note}"
        );
    }

    #[test]
    fn non_twitter_community_note_keeps_the_existing_layout() {
        let mut post = sample_post();
        post.platform = Platform::Reddit;
        post.community_note = Some("Reddit note\nSecond line".to_string());
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        assert!(
            texts(&payload)
                .iter()
                .any(|text| text == "-# 🔎 Topluluk Notu\nReddit note\nSecond line")
        );
    }

    #[test]
    fn bookmarks_can_be_the_only_visible_metric() {
        let mut post = sample_post();
        post.stats = Stats::default();
        post.x.bookmarks = Some(42);
        let emojis = emojis();
        assert_eq!(
            metrics_line(&post, &options(), &emojis).as_deref(),
            Some(format!("-# {} 42", emojis.bookmarks())).as_deref()
        );
        let mut quiet = options();
        quiet.show_metrics = false;
        assert!(metrics_line(&post, &quiet, &emojis).is_none());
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
            "metrics off: {texts:?}"
        );
        assert_eq!(
            texts.last().unwrap(),
            "-# <:twitterx:1476614201207292035> • [Link](https://x.com/user/status/1)"
        );
    }

    #[test]
    fn reddit_title_precedes_body_and_escapes_markdown() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/comments/abc/",
            Author::new("reddituser", ""),
        );
        post.title = Some("  Headphone **advice** [link]  ".to_string());
        post.text = "Body text".to_string();
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let lines = texts(&payload);
        assert_eq!(
            lines[1],
            "### Headphone \\*\\*advice\\*\\* \\[link\\]\nBody text"
        );
    }

    #[test]
    fn reddit_title_respects_sensitive_and_user_spoilers() {
        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/comments/abc/",
            Author::new("reddituser", ""),
        );
        post.title = Some("Title || text".to_string());
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        for (sensitive, spoiler) in [(true, false), (false, true)] {
            post.sensitive = sensitive;
            let mut card = card(&post, &options, &resolved, &emojis);
            card.spoiler = spoiler;
            let payload = build_payload(&card);
            assert_eq!(texts(&payload)[1], r"||**Title \|\| text**||");
        }
    }

    #[test]
    fn absent_reddit_titles_and_other_platforms_keep_the_existing_layout() {
        let mut post = sample_post();
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let original = build_payload(&card(&post, &options, &resolved, &emojis));
        post.title = Some("Other platform title".to_string());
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
        post.text = "reddit post".to_string();
        post.extra_label = Some("r/rust • 128 comments".to_string());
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
            "Reddit must use its own emoji: {meta}"
        );
        // The community label (r/sub • flair) is in the **top line** and not repeated in the
        // footer.
        assert!(
            !meta.contains("r/rust • 128 comments"),
            "the extra label belongs to the top line, not the footer: {meta}"
        );
        assert!(
            !meta.contains("twitter:"),
            "the X emoji must not be used: {meta}"
        );
        assert!(meta.contains("[Link]("), "the post link is kept: {meta}");
        // Top line: `r/sub • flair • Posted by u/user` (Reddit's built-in preview layout).
        assert_eq!(
            texts(&payload)[0],
            "-# **[r/rust](https://www.reddit.com/r/rust)** • 128 comments • Posted by u/rustfan"
        );
        // Metrics: votes first, then comments, no downvotes (built-in layout).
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
        post.extra_label = Some("Yanıt • u/someone".to_string());
        assert_eq!(
            reddit_header_body(&post),
            "**Yanıt** • u/someone • Posted by u/rustfan"
        );
        post.extra_label = Some("r/a](https://bad) • x".to_string());
        assert!(
            reddit_header_body(&post).starts_with("**r/a](https://bad)**"),
            "an invalid name must not get into the link"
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
            "the external link must be a single line: {lines:?}"
        );
        // The site name is not repeated on its own line and the link line creates no image gallery.
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with("-# Counter-Strike.net")),
            "the site name must not be on its own line: {lines:?}"
        );
        assert!(
            !components(&payload)
                .iter()
                .any(|component| component["type"] == MEDIA_GALLERY),
            "the link line must not create an image slot/gallery"
        );
    }

    #[test]
    fn long_caption_folds_without_hiding_media_or_exposing_private_avatars() {
        let mut post = sample_post();
        post.platform = Platform::Instagram;
        post.author.avatar = Some("https://example.org/avatar.jpg".into());
        post.text = "caption ".repeat(130);
        let (options, emojis) = (options(), emojis());
        let resolved = ResolvedMedia {
            images: vec!["https://example.org/photo.jpg".into()],
            ..Default::default()
        };
        let mut c = card(&post, &options, &resolved, &emojis);
        let visible = build_payload(&c);
        let parts = components(&visible);
        assert_eq!(parts[0]["accessory"]["size"], 4);
        assert_eq!(parts[2]["type"], components::COLLAPSIBLE);
        assert_eq!(parts[3]["type"], MEDIA_GALLERY);
        c.spoiler = true;
        let hidden = build_payload(&c);
        assert!(!hidden.to_string().contains("avatar.jpg"));
        assert!(
            components(&hidden)
                .iter()
                .all(|c| c["type"] != components::COLLAPSIBLE)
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
            // Reddit's top line is small on purpose (see `reddit_header_links_the_profile`).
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
                Author::new("Ad", "user"),
            );
            let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
            let header = texts(&payload).first().cloned().unwrap_or_default();
            // The author name starts **bold** (`-# ` is for the dimmed lines).
            assert!(
                header.starts_with("**Ad**"),
                "{platform:?}: the top line must start with a bold name: {header}"
            );
            assert!(
                !header.starts_with("-# "),
                "{platform:?}: the top line must not be dimmed: {header}"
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

    /// Platforms without an emoji (TikTok/Spotify) show the platform **name**.
    #[test]
    fn platforms_without_an_emoji_use_their_name() {
        let mut post = BuiltinPost::new(
            Platform::TikTok,
            "https://www.tiktok.com/@alice/video/123",
            Author::new("alice", "alice"),
        );
        post.text = "tiktok post".to_string();
        post.extra_label = Some("3 replies".to_string());

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let meta = texts(&payload).last().unwrap().clone();

        assert!(meta.contains("TikTok"), "platform name: {meta}");
        assert!(meta.contains("3 replies"), "extra label: {meta}");
        assert!(
            !meta.contains("twitter:"),
            "the X emoji must not be used: {meta}"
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

        // One line: the platform emoji leftmost, the time, and right beside it the translation note
        // as inline code (`Portekizce'den çevrildi`), not as a block quote.
        assert!(
            meta.starts_with(
                "-# <:twitterx:1476614201207292035> • <t:1714998896:R> • `Portekizce'den çevrildi`"
            ),
            "the translation note must be inline code beside the time: {meta}"
        );
        assert!(
            !meta.contains("\n> "),
            "the translation note must not be a block quote: {meta}"
        );
        assert!(
            !meta.contains("<:translation:"),
            "the translation emoji must not be used anymore: {meta}"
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
            bookmarks: String::new(),
        };
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let lines = texts(&payload);

        assert_eq!(
            lines[0],
            "**Culture Base** ☑ [@Culture3ase](https://x.com/Culture3ase)"
        );
        assert!(
            lines.iter().any(|t| t.contains("💬 6")),
            "metrics: {lines:?}"
        );
        assert!(
            lines.last().unwrap().contains("Twitter • <t:"),
            "platform name: {:?}",
            lines.last()
        );

        // With emojis off, only the metrics and the translation note fall back to Unicode.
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
            "the uploaded file must be listed in the payload"
        );

        assert!(texts(&payload).iter().any(|s| s == "-# 0:12 · 1280×720"));
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "no link needed when the video is in the card: {meta}"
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
            "the gallery must not show cover + video as two items (they appeared side by side)"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "the video plays in the card, so no separate open link: {meta}"
        );
        assert!(
            !meta.contains("🎬"),
            "the open-video mark must not be used: {meta}"
        );
    }

    #[test]
    fn shortened_x_parent_has_a_private_reader() {
        let mut post = sample_post();
        let mut parent = sample_post();
        parent.url = "https://x.com/parent/status/22".into();
        parent.text = "a".repeat(1159);
        post.reply_to = Some(Box::new(parent));
        let open = reply_parent_card(&post, false, Lang::Tr).unwrap();
        assert_eq!(
            open["components"][1]["components"][0]["custom_id"],
            "rtext:0:a:i/status/22"
        );
        assert_eq!(
            reply_parent_card(&post, true, Lang::Tr).unwrap()["components"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn reply_context_sits_above_the_author_line() {
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();

        // Continuation of the author's own thread: compact parent container on top, main card
        // below, `🧵 2/4` in the footer.
        let mut post = sample_post();
        post.reply_to = Some(Box::new(BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/Culture3ase/status/0",
            Author::new("Culture3ase", "Culture3ase"),
        )));
        post.thread_position = Some((2, 4));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let cards = containers(&payload);
        assert_eq!(cards.len(), 2, "parent container + main reply container");
        assert!(payload.to_string().contains("rtext:0:a:thread/1/1"));
        assert_eq!(
            cards[0]["components"][0]["content"],
            "-# Thread'in devamı · [önceki gönderi ↗](https://x.com/Culture3ase/status/0)"
        );
        let main = texts(&payload);
        assert!(main[0].starts_with("**Culture Base**"), "{main:?}");
        assert!(!main[0].contains("yanıt olarak"), "{main:?}");
        let meta = main.last().unwrap();
        assert!(
            meta.starts_with("-# <:twitterx:1476614201207292035> • 🧵 2/4 • "),
            "{meta}"
        );
        post.thread_position = Some((1, 1));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        assert!(!texts(&payload).last().unwrap().contains('🧵'));

        // Reply to someone else: compact parent container on top with small thumbnail (`size: 4`),
        // and the main card's header carries the X-style "Replying to @user" signature right below
        // the author line.
        let mut parent = BuiltinPost::new(
            Platform::Bluesky,
            "https://bsky.app/profile/parent.bsky.social/post/1",
            Author::new("Parent", "parent.bsky.social"),
        );
        parent.text = "one\n\n> two\nthree\nfour".to_string();
        parent.media = vec![image("https://cdn/p.jpg")];
        post.reply_to = Some(Box::new(parent));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let cards = containers(&payload);
        assert_eq!(cards.len(), 2);
        let top_block = &cards[0]["components"][0];
        assert_eq!(top_block["type"], components::SECTION);
        assert_eq!(
            top_block["components"][0]["content"],
            "-# **Parent** @parent.bsky.social · [gönderi ↗](https://bsky.app/profile/parent.bsky.social/post/1)\n\
             -# one\n\
             -# \\> two\n\
             -# three …"
        );
        assert_eq!(top_block["accessory"]["type"], components::THUMBNAIL);
        assert_eq!(top_block["accessory"]["size"], 4);
        assert_eq!(top_block["accessory"]["media"]["url"], "https://cdn/p.jpg");
        let main_header = cards[1]["components"][0]["content"].as_str().unwrap();
        assert!(
            main_header.ends_with(
                "\n-# [@parent.bsky.social](https://bsky.app/profile/parent.bsky.social/post/1) kullanıcısına yanıt olarak"
            ),
            "{main_header}"
        );

        // A sensitive parent omits its text and thumbnail even when the main reply is safe.
        post.reply_to.as_mut().unwrap().sensitive = true;
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let cards = containers(&payload);
        assert_eq!(cards[0]["components"][0]["type"], components::TEXT_DISPLAY);
        let context = cards[0]["components"][0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(context.lines().count(), 1, "{context}");

        // On a hidden card neither the parent's text nor its thumbnail is shown.
        post.reply_to.as_mut().unwrap().sensitive = false;
        post.sensitive = true;
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let cards = containers(&payload);
        assert_eq!(cards[0]["components"][0]["type"], components::TEXT_DISPLAY);
        let context = cards[0]["components"][0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(context.lines().count(), 1, "{context}");
    }

    #[test]
    fn plain_text_line_markers_are_escaped_but_reddit_markdown_is_kept() {
        assert_eq!(
            escape_block_markers("> quote\n# title\n#tag\n-# small\nnormal"),
            "\\> quote\n\\# title\n#tag\n\\-# small\nnormal"
        );

        let mut post = BuiltinPost::new(
            Platform::Reddit,
            "https://www.reddit.com/r/rust/comments/abc/x/",
            Author::new("u/a", "a"),
        );
        // An open card uses the whole text budget; a body that exceeds it is cut and gets a button.
        post.text = format!("> quote\n\n{}", "long ".repeat(900));
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload)[1].clone();
        assert!(body.starts_with("> quote"), "{body}");
        assert!(body.chars().count() <= REDDIT_PREVIEW_CHARS, "{body}");
        // The rest is read without leaving for Reddit: in the collapsible below the body, with a
        // button at its end.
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

    /// The "Devamını oku" button at the end of the collapsible.
    fn more_button(collapsible: &Value) -> &Value {
        let inside = collapsible["items"][0]["components"].as_array().unwrap();
        &inside.last().unwrap()["components"][0]
    }

    #[test]
    fn mixed_x_gallery_preserves_order_and_all_videos() {
        let mut post = sample_post();
        post.media = vec![
            image("https://cdn/a"),
            video("https://cdn/b", "https://cdn/p"),
            video("https://cdn/c", "https://cdn/p"),
        ];
        let (options, emojis) = (options(), emojis());
        let resolved =
            super::super::render::direct_media(&super::super::render::plan_media(&post, &options));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn/a", "https://cdn/b", "https://cdn/c"]
        );
    }

    #[test]
    fn own_media_sits_above_the_quote() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/own.jpg")];
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "quote".to_string();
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
        assert!(
            gallery < quote,
            "the post's image must come before the quote"
        );
        assert_eq!(all[gallery - 1]["content"], post.text.as_str());
    }

    #[test]
    fn long_quotes_skip_blank_lines_and_end_with_an_ellipsis() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = (1..=9)
            .map(|n| format!("line {n}\n\n"))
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
        assert_eq!(lines[1], "> line 1");
        assert_eq!(*lines.last().unwrap(), "> …");
        assert_eq!(quote_button(&payload), "rtext:0:a:i/status/2");
    }

    /// `custom_id` of the "Tam gönderiyi gör" button; `Null` if the card has none.
    fn quote_button(payload: &Value) -> Value {
        components(payload)
            .iter()
            .find(|c| c["accessory"]["label"] == "Tam gönderiyi gör")
            .map_or(Value::Null, |c| c["accessory"]["custom_id"].clone())
    }

    #[test]
    fn full_post_button_only_on_a_shortened_quote() {
        let button = |text: String, sensitive: bool| {
            let mut post = sample_post();
            let mut quote = BuiltinPost::new(
                Platform::Twitter,
                "https://x.com/another/status/2",
                Author::new("Other", "another"),
            );
            quote.text = text;
            quote.sensitive = sensitive;
            post.quote = Some(Box::new(quote));
            let (options, emojis) = (options(), emojis());
            quote_button(&build_payload(&card(
                &post,
                &options,
                &ResolvedMedia::default(),
                &emojis,
            )))
        };
        assert_eq!(button("line\n\n".repeat(QUOTE_LINES), false), Value::Null);
        assert_eq!(button("a".repeat(4500), false), "rtext:0:a:i/status/2");
        assert_eq!(button("line\n".repeat(9), true), "rtext:0:s:i/status/2");
    }

    #[test]
    fn hidden_quote_stays_a_blockquote_with_the_spoiler_inside() {
        let mut post = sample_post();
        post.sensitive = true;
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "first\nsecond".to_string();
        post.quote = Some(Box::new(quote));
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));
        // The quote is not merged into the body: its header read like a second author line.
        assert_eq!(all[1], "||hello world||");
        let quote = &all[2];
        assert!(quote.starts_with("> ||**Other**"), "{quote}");
        assert!(quote.ends_with("\n> first\n> second||"), "{quote}");

        // A nested quote with a thumbnail also uses the `> ||` form; `||>` draws no quote.
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/third/status/3",
            Author::new("Third", "third"),
        );
        inner.text = "original".to_string();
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
            title: Some("Title".into()),
            description: Some("Description".into()),
            image: None,
            site_name: Some("Tumblr".into()),
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let all = texts(&build_payload(&card(&post, &options, &resolved, &emojis)));

        assert_eq!(all[0], "**Title**\n> Description");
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
        assert_eq!(
            all.len(),
            2,
            "a title equal to the author must be skipped: {all:?}"
        );
    }

    #[test]
    fn gallery_items_carry_platform_alt_text_unless_hidden() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.media = vec![image("https://cdn/quote.jpg")];
        quote.media[0].alt = Some("  Sleeping cat  ".to_string());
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
        assert_eq!(shown[1], "Sleeping cat");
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
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "quote".to_string();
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

        // If the quoting user attached media, the quote's image does not go into the gallery.
        assert_eq!(
            gallery_urls(&payload),
            vec!["attachment://photo.jpg", "https://cdn/second.jpg"]
        );

        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .expect("quote component");
        assert!(
            quote_text.contains("> quote"),
            "the quote must be a block quote: {quote_text}"
        );
        assert_eq!(
            quote_text.lines().next().unwrap(),
            "> **Other** [@another](https://x.com/another/status/2)"
        );
    }

    #[test]
    fn quoted_image_is_shown_when_the_post_has_no_media() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "quote".to_string();
        quote.media = vec![image("https://cdn/quote.jpg")];
        post.quote = Some(Box::new(quote));

        let options = options();
        let plan = crate::converters::builtin::render::plan_media(&post, &options);
        let resolved = crate::converters::builtin::render::direct_media(&plan);
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        // If the quoting user attached no media, the quote's single image becomes a thumbnail
        // beside the quote.
        assert!(gallery_urls(&payload).is_empty());
        let section = components(&payload)
            .iter()
            .find(|component| component["type"] == SECTION)
            .expect("quote section");
        assert_eq!(
            section["accessory"]["media"]["url"],
            "https://cdn/quote.jpg"
        );
        assert!(
            section["components"][0]["content"]
                .as_str()
                .unwrap()
                .contains("> quote")
        );
    }

    /// With media on the post the quote's video is not lost: a cover thumbnail and a dimmed
    /// duration label. The quote's community note follows the quote, then a gap without a line
    /// before the metrics.
    #[test]
    fn quote_media_and_note_survive_when_the_post_has_media() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/own.jpg")];
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.created_at = Some(1_714_990_000);
        quote.media = vec![video("https://video/q.mp4", "https://cdn/q-poster.jpg")];
        quote.media[0].duration = Some(94);
        quote.community_note = Some("context".to_string());
        post.quote = Some(Box::new(quote));
        let resolved = ResolvedMedia {
            images: vec!["https://cdn/own.jpg".to_string()],
            ..ResolvedMedia::default()
        };
        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let all = components(&payload);
        assert!(all.iter().any(|part| part["components"][0]["custom_id"]
            == "rtext:0:a:i/status/2"
            && part["components"][0]["label"] == "Videoyu oynat"));

        let section = all
            .iter()
            .find(|c| c["type"] == SECTION)
            .expect("the quote must be a section with a thumbnail");
        assert_eq!(
            section["accessory"]["media"]["url"],
            "https://cdn/q-poster.jpg"
        );
        assert_eq!(
            section["components"][0]["content"],
            "> **Other** [@another](https://x.com/another/status/2) · <t:1714990000:R>"
        );
        assert_eq!(section["components"][1]["content"], "-# Video · 1:34");
        assert_eq!(gallery_urls(&payload), vec!["https://cdn/own.jpg"]);

        let note = all
            .iter()
            .position(|c| {
                c["type"] == components::COLLAPSIBLE
                    && c["items"][0]["components"][0]["content"] == "> context"
            })
            .expect("the quote's note must be shown");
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
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "quote".to_string();
        post.quote = Some(Box::new(quote));
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));
        let texts: Vec<String> = components(&payload)
            .iter()
            .filter_map(|c| c["content"].as_str().map(str::to_string))
            .collect();
        let header = texts
            .iter()
            .find(|t| t.starts_with("**"))
            .expect("author line");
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
        quote.text = "quoted text".to_string();
        quote.author.profile_url = Some("https://x.com/daykerpriest".to_string());
        post.quote = Some(Box::new(quote));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));

        let quote_text = texts(&payload)
            .into_iter()
            .find(|text| text.starts_with("> **"))
            .expect("quote component");

        assert_eq!(
            quote_text.lines().next().unwrap(),
            "> **Daykerpriest🐉** \
             [@Daykerpriest](https://x.com/Daykerpriest/status/2103751786901144035)"
        );
        assert!(
            quote_text.contains("> quoted text"),
            "the quoted text must be inside a block quote: {quote_text}"
        );
    }

    #[test]
    fn quote_avatar_sits_before_the_quoted_name_only_when_visible() {
        // Process-wide cache: this address belongs to this test only.
        let avatar = "https://pbs.twimg.com/profile_images/8/quote_avatar_test.jpg";
        super::super::avatar_emoji::remember(avatar, 88);
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/q/status/1",
            Author::new("Quote", "q"),
        );
        quote.text = "quoted text".to_string();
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
        assert!(quote_header(&post).contains(":88> **Quote**"));
        post.quote.as_mut().unwrap().sensitive = true;
        assert!(
            !quote_header(&post).contains(":88>"),
            "no avatar on a hidden quote"
        );
        post.quote.as_mut().unwrap().sensitive = false;
        post.sensitive = true;
        assert!(
            !quote_header(&post).contains(":88>"),
            "no quote avatar on a hidden card"
        );
    }

    /// A thin divider separates the quote from the card body and the **whole** quote is a block
    /// quote: header and quoted text are aligned (X/fxembed layout), with no empty quote line or
    /// extra indentation.
    #[test]
    fn quote_block_is_quoted_and_separated_from_the_card_body() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "line one\nline two".to_string();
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
            .expect("quote component");

        let before = &children[quote_index - 1];
        assert_eq!(
            before["type"], SEPARATOR,
            "a divider must precede the quote"
        );
        assert_eq!(before["divider"], true, "the divider must draw a thin line");
        assert_eq!(before["spacing"], 2, "the divider must leave a large gap");

        let quote_text = children[quote_index]["content"].as_str().unwrap();
        let lines: Vec<&str> = quote_text.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "expected header + two quote lines (without an empty `>` line between them): {quote_text}"
        );
        assert!(
            lines[0].starts_with("> ") && lines[0].starts_with("> **"),
            "the header must be the first line of the block quote: {}",
            lines[0]
        );
        assert_eq!(lines[1], "> line one");
        assert_eq!(lines[2], "> line two");
        assert!(
            !lines.iter().any(|line| line.trim() == ">"),
            "no empty quote line may be added: {quote_text}"
        );

        // Header and quoted text are aligned: every line is a block quote, without extra spacing
        // characters (em space / no-break space) for indentation.
        for line in &lines {
            assert!(
                line.starts_with('>'),
                "every line must be a block quote: {line}"
            );
            assert!(
                !line.contains('\u{2003}') && !line.contains('\u{00A0}'),
                "no spacing characters for indentation: {line}"
            );
            assert!(
                !line.starts_with("-# "),
                "the header must not be subtext: {line}"
            );
        }

        // Without a quote no divider is added.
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
            "no divider without a quote"
        );
    }

    /// **Exactly** the output of a user's screenshot (X quote layout): the header is the first line
    /// of the block, followed by the quote text line by line, without blank lines.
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
            .expect("quote component");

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
            Author::new("Innermost", "innermost"),
        );
        inner.text = "innermost text".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "middle text".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload).join("\n");

        assert!(body.contains("middle text"), "quote text: {body}");
        assert!(
            body.contains("innermost text"),
            "a chain without media also shows the nested quote: {body}"
        );
        assert!(
            body.contains("https://x.com/enic/status/3"),
            "the nested quote's link must be on the card: {body}"
        );
    }

    #[test]
    fn three_level_quote_with_bottom_media_uses_section_thumbnail() {
        let mut post = sample_post();
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("Innermost", "innermost"),
        );
        inner.text = "innermost text".to_string();
        inner.media = vec![image("https://cdn/bottom.jpg")];

        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "middle text".to_string();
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

        // The third-level quote must be a Section (type 9) with a Thumbnail (type 11) accessory.
        let sec = comps
            .iter()
            .find(|c| c["type"] == SECTION)
            .expect("the innermost quote must be a section");
        assert_eq!(sec["accessory"]["type"], THUMBNAIL);
        assert_eq!(sec["accessory"]["media"]["url"], "https://cdn/bottom.jpg");

        // The quote text must be in the Section's components.
        let text_inside = sec["components"][0]["content"].as_str().unwrap();
        assert!(text_inside.contains("innermost text"));

        // The image moved to the thumbnail, so there must be no large media gallery as well.
        assert!(
            !comps.iter().any(|c| c["type"] == MEDIA_GALLERY),
            "no media gallery when the single image became a thumbnail"
        );
    }

    #[test]
    fn quote_chain_stays_two_levels_when_the_post_has_media() {
        let mut post = sample_post();
        post.media = vec![image("https://cdn/1.jpg")];
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("Innermost", "innermost"),
        );
        inner.text = "innermost text".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "middle text".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));

        let options = options();
        let emojis = emojis();
        let payload = build_payload(&card(&post, &options, &ResolvedMedia::default(), &emojis));
        let body = texts(&payload).join("\n");

        assert!(body.contains("middle text"));
        assert!(
            !body.contains("innermost text"),
            "with media on the post the card focuses on it and the chain stays at two levels: {body}"
        );
    }

    #[test]
    fn quoted_video_is_shown_when_the_post_has_no_media() {
        let mut post = sample_post();
        let mut quote = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/another/status/2",
            Author::new("Other", "another"),
        );
        quote.text = "quote".to_string();
        quote.media = vec![video("https://cdn/q.mp4", "https://cdn/q.jpg")];
        post.quote = Some(Box::new(quote));

        // A video that could not be downloaded (from the quote) is a single item inside the card.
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
            "the quote's video must be in the card, alone, without its cover"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "the quote's video plays in the card, so no separate link: {meta}"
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
            "the GIF is shown in the gallery as AVIF through vxTwitter"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            !meta.contains("Videoyu aç"),
            "no open-video button for a GIF: {meta}"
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

        assert_eq!(components(&payload)[1]["content"], "||hello world||");
        let gallery = components(&payload)
            .iter()
            .find(|component| component["type"] == MEDIA_GALLERY)
            .expect("gallery");
        assert_eq!(gallery["items"][0]["spoiler"], true);

        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.contains("[Link](https://x.com/user/status/1)") && !meta.contains("||"),
            "the link must stay visible: {meta}"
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

        assert_eq!(components(&payload)[1]["content"], "||hello world||");
        let gallery = components(&payload)
            .iter()
            .find(|component| component["type"] == MEDIA_GALLERY)
            .expect("gallery");
        assert_eq!(
            gallery["items"][0]["spoiler"], true,
            "the gallery item must be hidden too"
        );

        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.contains("[Link](https://x.com/user/status/1)") && !meta.contains("||"),
            "the link must stay visible: {meta}"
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
            "only the user note is on top, the mention is not"
        );
        let meta = texts(&payload).pop().unwrap();
        assert!(
            meta.trim_end().ends_with("Gönderen: <@42>"),
            "the sender must be at the end of the last line: {meta}"
        );
        // The platform emoji and the date are on the same line.
        assert!(
            meta.contains("<:twitterx:1476614201207292035>"),
            "platform: {meta}"
        );
        assert!(meta.contains("<t:1714998896:R>"), "tarih: {meta}");

        // With impersonation (webhook) on, the message carries the user's name: no mention is
        // added.
        let identity = Impersonation {
            username: "Eray".to_string(),
            avatar_url: None,
        };
        let mut webhook_card = card(&post, &options, &resolved, &emojis);
        webhook_card.impersonation = Some(&identity);
        let payload = build_payload(&webhook_card);
        assert!(
            top_level(&payload).is_empty(),
            "no note/mention when impersonating"
        );
        assert!(
            !texts(&payload).pop().unwrap().contains("Gönderen:"),
            "no sender mention when impersonating"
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
        assert_eq!(
            components(&payload)[2]["components"][0]["custom_id"],
            "rtext:0:a:i/status/1"
        );
        let total: usize = top_level(&payload)
            .iter()
            .chain(texts(&payload).iter())
            .map(|s| s.chars().count())
            .sum();
        assert!(total <= CUMULATIVE_TEXT_LIMIT);
    }

    #[test]
    fn x_body_cut_by_long_note_still_offers_full_post_button() {
        let mut post = sample_post();
        post.text = "a".repeat(200);
        let mut quote = sample_post();
        quote.url = "https://x.com/other/status/2".into();
        quote.text = "q".repeat(750);
        post.quote = Some(Box::new(quote));
        let note = "n".repeat(3000);
        let (options, emojis, resolved) = (options(), emojis(), ResolvedMedia::default());
        let mut c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(&note);
        let payload = build_payload(&c);
        assert!(
            components(&payload)
                .iter()
                .any(|part| part["components"][0]["custom_id"] == "rtext:0:a:i/status/1")
        );
    }

    #[test]
    fn quoted_media_button_only_appears_when_media_is_not_in_gallery() {
        let mut post = sample_post();
        let mut quote = sample_post();
        quote.url = "https://x.com/other/status/2".into();
        quote.media = vec![image("https://cdn/q.jpg")];
        post.quote = Some(Box::new(quote));
        let (options, emojis) = (options(), emojis());
        let resolved =
            super::super::render::direct_media(&super::super::render::plan_media(&post, &options));
        let mut c = card(&post, &options, &resolved, &emojis);
        c.spoiler = true;
        let hidden = build_payload(&c);
        assert!(
            !hidden.to_string().contains("rtext:0:s:i/status/2"),
            "quote media is already in the hidden card gallery"
        );

        // Main post has media and quote has a single plain image already shown as a thumbnail.
        post.media = vec![image("https://cdn/main.jpg")];
        let resolved =
            super::super::render::direct_media(&super::super::render::plan_media(&post, &options));
        let visible = build_payload(&card(&post, &options, &resolved, &emojis));
        assert!(
            !visible.to_string().contains("rtext:0:a:i/status/2"),
            "single quote image is already visible as a thumbnail"
        );

        // With 2 quote images only the first is a thumbnail, so the button is needed.
        post.quote
            .as_mut()
            .unwrap()
            .media
            .push(image("https://cdn/q2.jpg"));
        let multi = build_payload(&card(&post, &options, &resolved, &emojis));
        assert!(multi.to_string().contains("rtext:0:a:i/status/2"));
    }

    #[test]
    fn container_children_stay_within_the_component_budget() {
        let mut post = sample_post();
        let mut inner = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/enic/status/3",
            Author::new("Innermost", "innermost"),
        );
        inner.text = "inner".to_string();
        let mut middle = BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/orta/status/2",
            Author::new("Orta", "orta"),
        );
        middle.text = "orta".to_string();
        middle.quote = Some(Box::new(inner));
        post.quote = Some(Box::new(middle));
        post.community_note = Some("Community note content".to_string());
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

    /// The original message is deleted, so the note is not cut; the card's texts shrink.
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
            assert_eq!(top_level(&payload), vec![note], "the note must not be cut");
            let total = total_text_chars(payload["components"].as_array().unwrap(), &[]);
            assert!(total <= CUMULATIVE_TEXT_LIMIT, "{total}");
        }

        // Two-container reply cards count both containers toward the 4000-char limit too.
        let mut parent = sample_post();
        parent.author = Author::new("Parent", "parent");
        parent.url = "https://x.com/parent/status/1".into();
        parent.text = "r".repeat(220);
        post.reply_to = Some(Box::new(parent));
        let note = "n".repeat(NOTE_SAFE_LIMIT);
        let mut c = card(&post, &options, &resolved, &emojis);
        c.user_comment = Some(&note);
        let payload = build_payload(&c);
        assert_eq!(containers(&payload).len(), 2);
        assert_eq!(top_level(&payload), vec![note], "the note must not be cut");
        let total = total_text_chars(payload["components"].as_array().unwrap(), &[]);
        assert!(total <= CUMULATIVE_TEXT_LIMIT, "{total}");
    }

    #[test]
    fn text_inside_a_collapsible_counts_toward_the_limit() {
        let mut post = sample_post();
        let article = format!("{}\n\n{}", "start ".repeat(150), "devam ".repeat(450));
        post.custom_card = Some(crate::converters::builtin::CustomCard {
            embed: None,
            components: components::expandable(article, 600, Lang::Tr),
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
        let total = total_text_chars(top, &[]);
        assert!(total <= CUMULATIVE_TEXT_LIMIT, "{total}");
    }

    #[test]
    fn link_preview_is_shown_below_the_text_with_its_image_in_the_gallery() {
        let mut post = sample_post();
        post.link_preview = Some(LinkPreview {
            url: "https://example.com/news".to_string(),
            title: Some("News title".to_string()),
            description: Some("First line\n\nSecond line".to_string()),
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
            .find(|text| text.starts_with("**[News"))
            .expect("the link card block must be on the card");
        assert_eq!(
            preview,
            "**[News title](https://example.com/news)**\n> First line\n> Second line\n-# example.com",
            "linked title, description in a quote block, site name below"
        );
        assert!(
            texts.iter().position(|text| text == preview)
                > texts.iter().position(|text| text == "hello world"),
            "the link card sits below the body text"
        );
        assert_eq!(
            gallery_urls(&payload),
            vec!["https://cdn.example.com/onizleme.jpg".to_string()],
            "the preview image is shown in the card's gallery"
        );
    }

    #[test]
    fn empty_link_preview_adds_nothing_to_the_card() {
        let mut post = sample_post();
        post.link_preview = Some(LinkPreview {
            url: "https://example.com/news".to_string(),
            ..LinkPreview::default()
        });
        let options = options();
        let emojis = emojis();
        let resolved = ResolvedMedia::default();
        let payload = build_payload(&card(&post, &options, &resolved, &emojis));

        assert!(
            !texts(&payload).iter().any(|text| text.contains("🔗")),
            "no link card when there is nothing to show"
        );
    }

    /// Shortening a long hidden text must keep the closing `||`, or the text would be revealed.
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

    /// A `||` inside hidden text must not end the hiding early.
    #[test]
    fn inner_spoiler_bars_cannot_close_the_spoiler_early() {
        let wrapped = spoiler_wrap("a || hidden", true);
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
        quote.text = "quote".to_string();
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
                "||hello world||",
                "> ||**[a](https://x.com/a/status/2)**\n> quote||"
            ],
            "{lines:?}"
        );

        let mut parts = vec![
            json!({"type": TEXT_DISPLAY, "content": "title"}),
            json!({"type": TEXT_DISPLAY, "content": "description"}),
            json!({"type": TEXT_DISPLAY, "content": "-# alt bilgi"}),
        ];
        apply_spoiler_to_components(&mut parts);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["content"], "||title\ndescription||");
        assert_eq!(parts[1]["content"], "-# alt bilgi");
    }
}
