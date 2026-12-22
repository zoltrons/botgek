//! Helpers for downloading media and attaching files in Discord.
//!
//! Attaching a downloaded file to the message avoids the limits of an embed preview (full
//! resolution, video playback).

use serenity::all::CreateAttachment;

use super::{MEDIA_TIMEOUT, USER_AGENT};

/// Discord's default limit per file (20 MiB). It applies to each attachment, not to the message
/// total.
pub const DISCORD_FILE_LIMIT: u64 = 20 * 1024 * 1024;

/// Limit per file at the server's boost level (level 2: 50, level 3: 100 MiB).
pub fn guild_file_limit(tier: serenity::all::PremiumTier) -> u64 {
    use serenity::all::PremiumTier;
    match tier {
        PremiumTier::Tier2 => 50 * 1024 * 1024,
        PremiumTier::Tier3 => 100 * 1024 * 1024,
        _ => DISCORD_FILE_LIMIT,
    }
}

/// A downloaded media file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFile {
    pub bytes: Vec<u8>,
    pub filename: String,
    pub mime: String,
}

/// Turns a downloaded file into a message attachment. For sensitive posts the file name gets the
/// `SPOILER_` prefix (which serenity treats as a spoiler).
pub fn to_attachment(file: MediaFile, spoiler: bool) -> CreateAttachment {
    let filename = if spoiler {
        format!("SPOILER_{}", file.filename)
    } else {
        file.filename
    };
    CreateAttachment::bytes(file.bytes, filename)
}

/// X CDN variant used for card images: the original resolution (`orig`), like vxTwitter and
/// fxTwitter. Sharp on the card, and opening the image in Discord shows it in full resolution.
pub const CARD_IMAGE_SIZE: &str = "orig";

/// Switches an image to its original resolution (`name=orig`).
///
/// Without a parameter or with `name=medium` the Twitter CDN compresses images and limits them to
/// 1200 px. CDNs other than X stay as they are.
pub fn card_image_url(url: &str) -> String {
    if !url.contains("pbs.twimg.com") {
        return url.to_string();
    }
    if url.contains("name=orig") {
        return url.to_string();
    }
    for variant in ["name=large", "name=medium", "name=small", "name=thumb"] {
        if url.contains(variant) {
            return url.replace(variant, &format!("name={CARD_IMAGE_SIZE}"));
        }
    }
    if url.contains('?') {
        return format!("{url}&name={CARD_IMAGE_SIZE}");
    }
    format!("{url}?name={CARD_IMAGE_SIZE}")
}

/// Asks for the full resolution when downloading (Twitter `name=orig` instead of `name=large`).
/// Avatars do not know the `name` parameter (404); their size is in the file name (`_normal`).
pub fn download_url(url: &str) -> String {
    if url.contains("pbs.twimg.com") && !url.contains("/profile_images/") {
        let base = url.split('?').next().unwrap_or(url);
        return format!("{base}?name=orig");
    }
    url.to_string()
}

/// Derives a safe file name from a URL (`fallback_ext` is used without an extension).
pub fn filename_for(url: &str, fallback_ext: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let path = without_query
        .strip_prefix("https://")
        .or_else(|| without_query.strip_prefix("http://"))
        .unwrap_or(without_query);
    // Without a path (e.g. "https://example.com") there is no file name: use "media".
    let last = if path.contains('/') {
        path.rsplit('/').next().unwrap_or("")
    } else {
        ""
    };
    let cleaned: String = last
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();

    if let Some(ext) = known_extension(&cleaned) {
        let stem: String = cleaned
            .trim_end_matches(&format!(".{ext}"))
            .chars()
            .take(40)
            .collect();
        let stem = if stem.is_empty() {
            "media".to_string()
        } else {
            stem
        };
        return format!("{stem}.{ext}");
    }

    let stem: String = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .chars()
        .take(40)
        .collect();
    let stem = if stem.is_empty() {
        "media".to_string()
    } else {
        stem
    };
    format!("{stem}.{fallback_ext}")
}

/// Matches the extension of a file name against known media types.
pub fn known_extension(name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next()?.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => Some("jpg"),
        "png" => Some("png"),
        "webp" => Some("webp"),
        "gif" => Some("gif"),
        "mp4" => Some("mp4"),
        "m4v" => Some("m4v"),
        "mov" => Some("mov"),
        "webm" => Some("webm"),
        _ => None,
    }
}

/// File extension from a MIME type (`mime_guess` + canonical extension).
pub fn extension_from_mime(mime: &str) -> Option<&'static str> {
    if mime == "image/jpeg" {
        return Some("jpg");
    }
    mime_guess::get_mime_extensions_str(mime)?
        .iter()
        .copied()
        .find(|ext| {
            matches!(
                *ext,
                "jpg" | "png" | "webp" | "gif" | "mp4" | "webm" | "mov"
            )
        })
}

/// vxTwitter's GIF conversion service for X's animated GIFs.
///
/// X serves GIFs only as silent mp4s; vxTwitter (BetterTwitFix) converts them to animated AVIF and
/// caches them on its CDN (`image/avif`, `max-age=1 week`). The service accepts only
/// `video.twimg.com/tweet_video/` paths:
/// `https://video.twimg.com/tweet_video/<name>.mp4`
///   →
///   `https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2F<name>.mp4`
pub fn gif_convert_url(url: &str) -> Option<String> {
    // An already converted URL is returned as is.
    if url.starts_with("https://gifconvert.vxtwitter.com/") {
        return Some(url.to_string());
    }
    // Only mp4s from tweet_video are converted.
    if !url.contains("video.twimg.com/tweet_video/") {
        return None;
    }
    // Drop the query parameters: the service expects the raw mp4 URL.
    let clean = url.split(['?', '#']).next()?.trim();
    if clean.is_empty() {
        return None;
    }
    let encoded = urlencoding::encode(clean);
    Some(format!(
        "https://gifconvert.vxtwitter.com/convert.avif?url={encoded}"
    ))
}

/// Is it an X video that `/gif-yap` can use: an MP4 on `video.twimg.com` (an X GIF under
/// `tweet_video` or a real video under `ext_tw_video`/`amplify_video`, not an HLS list)?
pub fn is_twimg_mp4(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .and_then(|clean| clean.trim().strip_prefix("https://video.twimg.com/"))
        .and_then(|path| path.strip_suffix(".mp4"))
        .is_some_and(|stem| !stem.is_empty())
}

/// Downloads the video. For **Reddit (v.redd.it)** posts tries to merge video and audio into a
/// **single MP4 with sound** (`reddit_video::merge`, a pure-Rust transmux without ffmpeg). Returns
/// None if merging fails or is busy: the renderer keeps the remote video, as uploading the silent
/// MP4 again would waste traffic and memory.
///
/// A **Spotify** preview (`p.scdn.co`) is an MP3: it becomes a single MP4 with the `poster` (cover)
/// through `spotify_video::build`; None without a cover or on failure.
pub async fn download_video(
    client: &reqwest::Client,
    url: &str,
    poster: Option<&str>,
    max_bytes: u64,
) -> Option<MediaFile> {
    if url::Url::parse(url).is_ok_and(|url| url.host_str() == Some("v.redd.it")) {
        return super::reddit_video::merge(client, url, max_bytes).await;
    }
    if super::spotify_video::is_preview_url(url) {
        return super::spotify_video::build(url, poster?, max_bytes).await;
    }
    download(url, max_bytes).await
}

/// Downloads the media at a URL. `None` if it exceeds `max_bytes` or is not media (e.g. an HTML
/// error page), so sending the message does not break.
pub async fn download(url: &str, max_bytes: u64) -> Option<MediaFile> {
    use crate::telemetry::{HttpHost, InFlight};
    let request = InFlight::start(HttpHost::classify(url));
    let result = download_inner(url, max_bytes).await;
    match &result {
        Some(file) => request.success(file.bytes.len()),
        None => request.error(),
    }
    result
}

/// Media addresses come from source APIs (oEmbed, post JSON) and the file is uploaded to Discord.
/// The request therefore goes not through the shared client but through
/// [`super::safe_http::public_get`], which is pinned to public IPs and checks every redirect.
/// Otherwise a domain or redirect could read an address in the server's internal network.
async fn download_inner(url: &str, max_bytes: u64) -> Option<MediaFile> {
    if !url.starts_with("https://") {
        return None;
    }

    let (_, response) = super::safe_http::public_get(&download_url(url), MEDIA_TIMEOUT, USER_AGENT)
        .await
        .ok()?;
    let mime = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .trim()
        .to_ascii_lowercase();

    let acceptable = mime.starts_with("image/")
        || mime.starts_with("video/")
        || matches!(
            mime.as_str(),
            "application/octet-stream" | "binary/octet-stream"
        );
    if !acceptable {
        return None;
    }

    let bytes = crate::utils::read_limited_bytes(response, max_bytes as usize)
        .await
        .ok()?;
    if bytes.is_empty() {
        return None;
    }

    let fallback_ext = if mime.starts_with("video/") {
        extension_from_mime(&mime).unwrap_or("mp4")
    } else {
        extension_from_mime(&mime).unwrap_or("jpg")
    };

    Some(MediaFile {
        bytes,
        filename: filename_for(url, fallback_ext),
        mime,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_limit_follows_the_boost_tier() {
        use serenity::all::PremiumTier;
        assert_eq!(guild_file_limit(PremiumTier::Tier0), DISCORD_FILE_LIMIT);
        assert_eq!(guild_file_limit(PremiumTier::Tier1), DISCORD_FILE_LIMIT);
        assert_eq!(guild_file_limit(PremiumTier::Tier2), 50 * 1024 * 1024);
        assert_eq!(guild_file_limit(PremiumTier::Tier3), 100 * 1024 * 1024);
    }

    #[test]
    fn card_image_url_ensures_orig_variant() {
        // Card images use the original high resolution, like vx/fxTwitter.
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC.jpg?name=orig"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC.jpg?name=large"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC.jpg?name=medium"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC.jpg"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        // The new X format (`?format=jpg`) is supported.
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC?format=jpg&name=large"),
            "https://pbs.twimg.com/media/ABC?format=jpg&name=orig"
        );
        assert_eq!(
            card_image_url("https://pbs.twimg.com/media/ABC?format=jpg"),
            "https://pbs.twimg.com/media/ABC?format=jpg&name=orig"
        );
        assert_eq!(
            card_image_url("https://cdn.bsky.app/img/x.jpg"),
            "https://cdn.bsky.app/img/x.jpg"
        );
        assert_eq!(
            card_image_url("https://i.redd.it/x.jpg"),
            "https://i.redd.it/x.jpg"
        );
    }

    #[test]
    fn downloads_request_original_resolution() {
        assert_eq!(
            download_url("https://pbs.twimg.com/media/ABC.jpg?name=large"),
            "https://pbs.twimg.com/media/ABC.jpg?name=orig"
        );
        assert_eq!(
            download_url("https://video.twimg.com/x/y.mp4"),
            "https://video.twimg.com/x/y.mp4"
        );
        // Regression: `?name=orig` returned 404 for avatars (the avatar emoji could not be
        // uploaded).
        assert_eq!(
            download_url("https://pbs.twimg.com/profile_images/1/a_normal.jpg"),
            "https://pbs.twimg.com/profile_images/1/a_normal.jpg"
        );
    }

    #[test]
    fn filenames_are_derived_safely() {
        assert_eq!(
            filename_for("https://pbs.twimg.com/media/ABC123.jpg?name=orig", "jpg"),
            "ABC123.jpg"
        );
        assert_eq!(
            filename_for(
                "https://video.twimg.com/amplify_video/1/vid/720x1280/xyz.mp4",
                "mp4"
            ),
            "xyz.mp4"
        );
        // The fallback is used for an unknown extension
        assert_eq!(
            filename_for("https://example.com/media/playlist.m3u8", "mp4"),
            "playlist.mp4"
        );
        // Path characters are cleaned
        assert_eq!(
            filename_for("https://example.com/../../etc/passwd", "jpg"),
            "passwd.jpg"
        );
        assert_eq!(filename_for("https://example.com", "jpg"), "media.jpg");
    }

    #[test]
    fn vxtwitter_gif_convert_urls_are_derived_from_tweet_videos() {
        assert_eq!(
            gif_convert_url("https://video.twimg.com/tweet_video/HTEtNFcXEAAY4Dv.mp4").as_deref(),
            Some(
                "https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2FHTEtNFcXEAAY4Dv.mp4"
            )
        );
        // Variants with query parameters work too (the parameters are dropped)
        assert_eq!(
            gif_convert_url("https://video.twimg.com/tweet_video/abc.mp4?tag=12").as_deref(),
            Some(
                "https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2Fabc.mp4"
            )
        );
        // A direct gifconvert.vxtwitter.com address is returned unchanged
        assert_eq!(
            gif_convert_url("https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2Fx.mp4").as_deref(),
            Some("https://gifconvert.vxtwitter.com/convert.avif?url=https%3A%2F%2Fvideo.twimg.com%2Ftweet_video%2Fx.mp4")
        );
        // Real videos (amplify/ext_tw_video) are not sent to the GIF service
        assert!(
            gif_convert_url("https://video.twimg.com/amplify_video/123/vid/720/x.mp4").is_none()
        );
        assert!(gif_convert_url("https://cdn.example/video.mp4").is_none());
    }

    #[test]
    fn gif_sources_are_x_mp4s_only() {
        assert!(is_twimg_mp4(
            "https://video.twimg.com/ext_tw_video/1/pu/vid/480x270/a.mp4?tag=14"
        ));
        assert!(is_twimg_mp4(
            "https://video.twimg.com/tweet_video/HTEtNFcXEAAY4Dv.mp4"
        ));
        assert!(!is_twimg_mp4(
            "https://video.twimg.com/ext_tw_video/1/pu/pl/x.m3u8"
        ));
        assert!(!is_twimg_mp4("https://cdn.example/video.mp4"));
    }
}
