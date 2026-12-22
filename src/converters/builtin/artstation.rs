//! ArtStation artwork: `/projects/{hash}.json` is blocked by Cloudflare, so it is read through the
//! datacat proxy (plain mode). Images are embedded by their CDN addresses, without downloads, in
//! the largest public size (`4k`); ArtStation does not publish the original file.
//!
//! The proxy puts the JSON below a `Markdown Content:` heading; the **first complete JSON value**
//! from the first `{` is read and any text after it (footnotes, browser leftovers) ignored.

use crate::locale::Lang;
use serde::Deserialize;

use super::render::escape_markdown;
use super::{Author, BuiltinPost, Media, MediaKind, preview};
use crate::converters::parser::{ParsedPost, Platform};

#[derive(Debug, Deserialize)]
struct Project {
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: String,
    permalink: String,
    published_at: Option<String>,
    #[serde(default)]
    likes_count: u64,
    #[serde(default)]
    views_count: u64,
    #[serde(default)]
    comments_count: u64,
    #[serde(default)]
    adult_content: bool,
    user: User,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct User {
    #[serde(default)]
    username: String,
    #[serde(default)]
    full_name: String,
    medium_avatar_url: Option<String>,
    permalink: Option<String>,
}

#[derive(Debug, Deserialize)]
#[expect(
    clippy::struct_field_names,
    reason = "the field names mirror the external API's JSON keys"
)]
struct Asset {
    asset_type: String,
    #[serde(default)]
    has_image: bool,
    image_url: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let hash = parsed
        .original_url
        .rsplit('/')
        .next()
        .filter(|hash| !hash.is_empty())
        .ok_or("no ArtStation artwork id")?;
    let url = format!(
        "{}https://www.artstation.com/projects/{hash}.json",
        super::DATACAT
    );
    let body =
        super::get_text_with_timeout(client, &url, super::DATACAT_TIMEOUT, &[("x-render", "off")])
            .await?;
    project_post(&body, lang)
}

fn project_post(body: &str, lang: Lang) -> Result<BuiltinPost, String> {
    let start = body.find('{').ok_or("no JSON in the ArtStation response")?;
    let project: Project = serde_json::Deserializer::from_str(&body[start..])
        .into_iter()
        .next()
        .ok_or("no JSON in the ArtStation response")?
        .map_err(|e| format!("ArtStation JSON could not be parsed: {e}"))?;
    if !project
        .permalink
        .starts_with("https://www.artstation.com/artwork/")
    {
        return Err("not an ArtStation artwork".into());
    }

    let user = &project.user;
    let name = if user.full_name.trim().is_empty() {
        &user.username
    } else {
        &user.full_name
    };
    let mut author = Author::new(name.trim(), user.username.trim());
    author.avatar.clone_from(&user.medium_avatar_url);
    author.profile_url.clone_from(&user.permalink);

    let mut post = BuiltinPost::new(Platform::ArtStation, &project.permalink, author);
    let title = project.title.trim();
    post.title = (!title.is_empty()).then(|| title.to_string());
    let mut blocks = Vec::new();
    if !title.is_empty() {
        blocks.push(format!("**{}**", escape_markdown(title)));
    }
    let description = super::pixiv::comment_text(&project.description);
    if !description.is_empty() {
        blocks.push(preview::escape_preview_markdown(&description));
    }
    post.text = blocks.join("\n");
    post.created_at = project
        .published_at
        .as_deref()
        .and_then(super::parse_timestamp);
    post.stats.likes = project.likes_count;
    post.stats.replies = project.comments_count;
    post.stats.views = (project.views_count > 0).then_some(project.views_count);
    post.sensitive = project.adult_content;

    let images: Vec<_> = project
        .assets
        .iter()
        .filter(|asset| asset.asset_type == "image" && asset.has_image)
        .filter_map(|asset| {
            let url = asset
                .image_url
                .as_deref()
                .filter(|url| url.starts_with("https://") && url.contains(".artstation.com/"))?;
            Some(Media {
                kind: MediaKind::Image,
                url: url.replacen("/large/", "/4k/", 1),
                poster: None,
                width: asset.width,
                height: asset.height,
                duration: None,
                alt: None,
            })
        })
        .collect();
    post.extra_label = Some(match images.len() {
        0 | 1 => "Artwork".to_string(),
        count => format!("Artwork · {count} {}", lang.pick("görsel", "images")),
    });
    // More than 10 images are shown on ◀ ▶ pages by pager.rs.
    post.media = images;
    Ok(post)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample shortened from datacat's output for a real artwork.
    const BODY: &str = r#"URL Source: https://www.artstation.com/projects/41aq9k.json
Content-Type: text/html

Markdown Content:
{"assets":[{"has_image":true,"asset_type":"image","image_url":"https://cdna.artstation.com/p/assets/images/images/104/009/392/large/dardo-studios-rogue.jpg?1794498695","width":5072,"height":5000},{"has_image":false,"asset_type":"cover","image_url":"https://cdnb.artstation.com/p/assets/covers/images/104/009/643/large/x.jpg"},{"has_image":true,"asset_type":"image","image_url":"https://cdnb.artstation.com/p/assets/images/images/104/009/675/large/y.jpg?1","width":609,"height":825}],"title":"Rogue","description":"<p>The queen.\n<br />Thanks</p>","permalink":"https://www.artstation.com/artwork/41aq9k","published_at":"2026-12-07T11:22:00.079-06:00","likes_count":98,"views_count":806,"comments_count":0,"adult_content":false,"user":{"username":"dardostudios","full_name":"Dardo Studios","medium_avatar_url":"https://cdnb.artstation.com/a.jpg","permalink":"https://www.artstation.com/dardostudios"}}"#;

    #[test]
    fn reads_all_images_as_direct_4k_links() {
        let post = project_post(BODY, Lang::Tr).unwrap();
        let urls: Vec<_> = post.media.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://cdna.artstation.com/p/assets/images/images/104/009/392/4k/dardo-studios-rogue.jpg?1794498695",
                "https://cdnb.artstation.com/p/assets/images/images/104/009/675/4k/y.jpg?1",
            ]
        );
        assert_eq!(post.author.name, "Dardo Studios");
        assert_eq!(post.author.handle, "dardostudios");
        assert_eq!(post.stats.likes, 98);
        assert_eq!(post.extra_label.as_deref(), Some("Artwork · 2 görsel"));
        let english = project_post(BODY, Lang::En).unwrap();
        assert_eq!(english.extra_label.as_deref(), Some("Artwork · 2 images"));
        assert!(
            post.text.starts_with("**Rogue**\nThe queen."),
            "{}",
            post.text
        );
    }

    #[test]
    fn keeps_every_image_for_the_pager() {
        let asset = r#"{"has_image":true,"asset_type":"image","image_url":"https://cdna.artstation.com/p/large/a.jpg"}"#;
        let body = format!(
            r#"{{"assets":[{}],"permalink":"https://www.artstation.com/artwork/x","user":{{}}}}"#,
            [asset; 11].join(",")
        );
        assert_eq!(project_post(&body, Lang::Tr).unwrap().media.len(), 11);
    }

    #[test]
    fn ignores_text_after_the_json() {
        let body = format!("{BODY}\n\n[Source](https://x.y) {{not json}}");
        assert_eq!(project_post(&body, Lang::Tr).unwrap().media.len(), 2);
    }

    #[test]
    fn rejects_proxy_error_pages() {
        assert!(project_post("error code: 1102", Lang::Tr).is_err());
    }
}
