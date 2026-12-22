//! Kick clip: read from the site's public `api/v2/clips/{id}` endpoint (no session needed).
//!
//! Kick offers videos only as HLS (`.m3u8` + `.ts` segments), which Discord cannot play. The card
//! uses clkick.com, which serves the segments as a single MP4 without re-encoding (like fxTikTok
//! for TikTok). A video that fits the file limit is attached to the card later (see `keep_video`);
//! 1080p60 clips usually do not fit and keep playing remotely.

use crate::locale::Lang;
use serde::Deserialize;

use super::twitch::{clip_card, https};
use super::{Author, BuiltinPost, Media, MediaKind};
use crate::converters::parser::{ParsedPost, Platform};

const API_URL: &str = "https://kick.com/api/v2/clips/";
const CLKICK_VIDEO: &str = "https://clkick.com/clips/";
const KICK_GREEN: u32 = 0x53_FC_18;

#[derive(Debug, Deserialize)]
struct Response {
    clip: Clip,
}

#[derive(Debug, Deserialize)]
struct Clip {
    title: Option<String>,
    thumbnail_url: Option<String>,
    views: Option<u64>,
    duration: Option<u64>,
    created_at: Option<String>,
    category: Option<Category>,
    creator: Option<User>,
    channel: User,
}

#[derive(Debug, Deserialize)]
struct Category {
    name: String,
}

#[derive(Debug, Deserialize)]
struct User {
    username: String,
    slug: String,
    profile_picture: Option<String>,
}

/// Fetches the clip and turns it into a card. On failure returns an error and the original message
/// stays.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let id = clip_id(&parsed.original_url).ok_or("Kick clip id unreadable")?;
    let response: Response = super::get_json(client, &format!("{API_URL}{id}")).await?;
    clip_post(&parsed.original_url, id, &response.clip, lang)
}

/// `https://kick.com/{channel}/clips/{id}` (the parser's canonical form) → id.
fn clip_id(url: &str) -> Option<&str> {
    let (_, id) = url.split_once("/clips/")?;
    let valid =
        id.starts_with("clip_") && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    valid.then_some(id)
}

fn clip_post(url: &str, id: &str, clip: &Clip, lang: Lang) -> Result<BuiltinPost, String> {
    let title = clip.title.as_deref().unwrap_or_default().trim();
    if title.is_empty() {
        return Err(format!("Kick clip title unreadable: {id}"));
    }
    let slug = clip.channel.slug.as_str();
    let mut author = Author::new(clip.channel.username.as_str(), slug);
    author.avatar = https(clip.channel.profile_picture.as_ref()).map(str::to_string);
    author.profile_url = (!slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then(|| format!("https://kick.com/{slug}"));

    let mut post = BuiltinPost::new(Platform::Kick, url, author);
    post.title = Some(title.to_string());
    post.text = title.to_string();
    post.created_at = clip.created_at.as_deref().and_then(super::parse_timestamp);
    post.stats.views = clip.views;
    post.extra_label = clip.category.as_ref().map(|category| category.name.clone());
    post.media.push(Media {
        alt: None,
        kind: MediaKind::Video,
        url: format!("{CLKICK_VIDEO}{id}.mp4"),
        poster: https(clip.thumbnail_url.as_ref()).map(str::to_string),
        width: None,
        height: None,
        duration: clip.duration,
    });
    let clipper = clip.creator.as_ref().map(|user| user.username.as_str());
    post.custom_card = Some(clip_card(
        &post,
        clip.duration,
        clipper,
        None,
        KICK_GREEN,
        lang,
    ));
    Ok(post)
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://kick.com/mertgunhan/clips/clip_01HV54NQ1YQ65DSM3JRKZ1CBFX";
    /// Sample shortened from a live API response.
    const CLIP_JSON: &str = r#"{"clip":{"id":"clip_01HV54NQ1YQ65DSM3JRKZ1CBFX",
        "title":"Mert günhan yanlışlıkla tüm diziyi tahmin ediyor",
        "video_url":"https://clips.kick.com/clips/9f/clip_01HV54NQ1YQ65DSM3JRKZ1CBFX/playlist.m3u8",
        "thumbnail_url":"https://clips.kick.com/clips/9f/clip_01HV54NQ1YQ65DSM3JRKZ1CBFX/thumbnail.png",
        "views":14589,"duration":24,"created_at":"2024-04-10T23:16:22.038007Z","is_mature":true,
        "category":{"id":15,"name":"Just Chatting"},
        "creator":{"id":1,"username":"Aslanbay","slug":"aslanbay","profile_picture":null},
        "channel":{"id":2,"username":"MertGunhan","slug":"mertgunhan",
            "profile_picture":"https://files.kick.com/images/user/2/thumb.webp"}}}"#;

    fn sample() -> Clip {
        serde_json::from_str::<Response>(CLIP_JSON).unwrap().clip
    }

    #[test]
    fn clip_becomes_a_playable_card() {
        let post = clip_post(URL, clip_id(URL).unwrap(), &sample(), Lang::Tr).unwrap();
        assert_eq!(post.created_at, Some(1_712_790_982));
        assert!(post.media[0].is_video());
        assert_eq!(
            post.media[0].url,
            "https://clkick.com/clips/clip_01HV54NQ1YQ65DSM3JRKZ1CBFX.mp4"
        );
        let card = post.custom_card.unwrap();
        assert_eq!(card.accent_color, Some(KICK_GREEN));
        let text = serde_json::to_string(&card.components).unwrap();
        for part in [
            "### [Mert günhan yanlışlıkla tüm diziyi tahmin ediyor](https://kick.com/mertgunhan/clips/",
            "-# [MertGunhan](https://kick.com/mertgunhan) · Just Chatting",
            "14.6K izlenme · 24 sn · <t:1712790982:D> · Klipleyen: Aslanbay",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn missing_optional_fields_still_make_a_card_but_a_title_is_needed() {
        let mut clip = sample();
        clip.category = None;
        clip.creator = None;
        clip.channel.profile_picture = None;
        assert!(clip_post(URL, "clip_1", &clip, Lang::Tr).is_ok());
        clip.title = Some(" ".into());
        assert!(clip_post(URL, "clip_1", &clip, Lang::Tr).is_err());
    }

    #[test]
    fn clip_id_never_leaves_the_api_path() {
        assert_eq!(clip_id(URL), Some("clip_01HV54NQ1YQ65DSM3JRKZ1CBFX"));
        assert_eq!(clip_id("https://kick.com/a/clips/clip_1/../x"), None);
        assert_eq!(clip_id("https://kick.com/a"), None);
    }

    #[tokio::test]
    #[ignore = "requires live Kick access; run explicitly"]
    async fn live_clip_plays_as_mp4() {
        let client = reqwest::Client::new();
        let parsed = crate::converters::parser::parse_message(URL).unwrap();
        let post = fetch(&client, &parsed, Lang::Tr)
            .await
            .expect("the clip must be read");
        let file = crate::converters::builtin::media::download(&post.media[0].url, 50 << 20).await;
        assert!(file.is_some(), "clkick must return an MP4");
    }
}
