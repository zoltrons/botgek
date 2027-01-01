//! Platform adapters share these data types; no I/O, settings or Discord client lives here.
use crate::converters::parser::Platform;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    pub name: String,
    /// Username without the @ sign.
    pub handle: String,
    pub avatar: Option<String>,
    pub verified: bool,
    pub profile_url: Option<String>,
}

impl Author {
    pub fn new(name: impl Into<String>, handle: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            handle: handle.into(),
            avatar: None,
            verified: false,
            profile_url: None,
        }
    }
    #[cfg(test)]
    pub fn label(&self) -> String {
        if self.handle.is_empty() {
            self.name.clone()
        } else {
            format!("{} (@{})", self.name, self.handle)
        }
    }
}

/// Engagement metrics. Reddit's score uses the `likes` field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub replies: u64,
    pub reposts: u64,
    pub likes: u64,
    pub quotes: u64,
    pub views: Option<u64>,
}
impl Stats {
    pub fn is_empty(&self) -> bool {
        self.replies == 0
            && self.reposts == 0
            && self.likes == 0
            && self.quotes == 0
            && self.views.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Video,
    Gif,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Media {
    pub kind: MediaKind,
    /// Direct image/mp4/HLS address.
    pub url: String,
    pub poster: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Seconds.
    pub duration: Option<u64>,
    /// Alt text supplied by the platform (accessibility); becomes the `description` of the gallery
    /// item on the card.
    pub alt: Option<String>,
}
impl Media {
    pub fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::Video | MediaKind::Gif)
    }
    #[cfg(test)]
    pub fn is_image(&self) -> bool {
        matches!(self.kind, MediaKind::Image)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    /// Source language code; None if the platform did not report it.
    pub source: Option<String>,
}

/// Preview of a public target page for a post without media. The image is not downloaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkPreview {
    /// Final URL after DNS and redirect validation; og:url is not trusted.
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub site_name: Option<String>,
}
impl LinkPreview {
    pub fn is_empty(&self) -> bool {
        self.title.is_none() && self.description.is_none() && self.image.is_none()
    }
}

/// Ready-made V2 container content of platforms like Spotify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomCard {
    pub components: Vec<serde_json::Value>,
    pub accent_color: Option<u32>,
    /// Layout used instead of `components` when a video attachment could be produced (e.g. Spotify:
    /// a compact title without the thumbnail, since the video shows the cover). The video goes
    /// below the first component. `None`:
    /// `components` is used even with a video.
    pub video_components: Option<Vec<serde_json::Value>>,
    /// Components outside the card (container), below it: link button rows.
    pub buttons: Vec<serde_json::Value>,
    /// Classic embed and external buttons for legacy updates, hidden products and long notes.
    /// A non-empty V2 alternative contains its own buttons.
    pub embed: Option<serde_json::Value>,
}

/// Platform-independent input of the render layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinPost {
    pub platform: Platform,
    pub url: String,
    pub author: Author,
    pub title: Option<String>,
    pub text: String,
    /// Unix seconds.
    pub created_at: Option<i64>,
    pub stats: Stats,
    pub(super) x: super::twitter::XDetails,
    pub media: Vec<Media>,
    /// Quote chain, limited by the adapter.
    pub quote: Option<Box<BuiltinPost>>,
    /// The replied-to parent post (thread context). Unlike a quote it is drawn as a small context
    /// line **above** the post. Its text may be empty (author and link only).
    pub reply_to: Option<Box<BuiltinPost>>,
    /// Position in the author's own thread: (index, total). Shown as `🧵 2/4` in the footer.
    pub thread_position: Option<(u32, u32)>,
    /// Thread position not resolved yet: [`super::enrich`] resolves it after the card is sent and
    /// updates the card in place, so thread requests do not delay it.
    pub thread_lookup: bool,
    pub community_note: Option<String>,
    /// Content the source explicitly marked as a spoiler (Reddit `spoiler`). Never opened
    /// automatically, not even in an NSFW channel.
    pub source_spoiler: bool,
    pub sensitive: bool,
    pub extra_label: Option<String>,
    pub language: Option<String>,
    pub translation: Option<Translation>,
    pub custom_card: Option<CustomCard>,
    pub link_preview: Option<LinkPreview>,
}

impl BuiltinPost {
    pub fn new(platform: Platform, url: impl Into<String>, author: Author) -> Self {
        Self {
            platform,
            url: url.into(),
            author,
            title: None,
            text: String::new(),
            created_at: None,
            stats: Stats::default(),
            x: super::twitter::XDetails::default(),
            media: Vec::new(),
            quote: None,
            reply_to: None,
            thread_position: None,
            thread_lookup: false,
            community_note: None,
            source_spoiler: false,
            sensitive: false,
            extra_label: None,
            language: None,
            translation: None,
            custom_card: None,
            link_preview: None,
        }
    }
}
