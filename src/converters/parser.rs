use regex::{Captures, Regex};
use std::sync::LazyLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Twitter,
    TikTok,
    Instagram,
    Reddit,
    Bluesky,
    Spotify,
    Twitch,
    Xbox,
    Pixiv,
    Tumblr,
    Facebook,
    YouTube,
    Letterboxd,
    Miniflux,
    Amazon,
    Trendyol,
    Hepsiburada,
    Steam,
    ArtStation,
    Kick,
}

impl Platform {
    pub fn display_name(self) -> &'static str {
        match self {
            Platform::Twitter => "Twitter",
            Platform::TikTok => "TikTok",
            Platform::Instagram => "Instagram",
            Platform::Reddit => "Reddit",
            Platform::Bluesky => "Bluesky",
            Platform::Spotify => "Spotify",
            Platform::Twitch => "Twitch",
            Platform::Xbox => "Xbox",
            Platform::Pixiv => "Pixiv",
            Platform::Tumblr => "Tumblr",
            Platform::Facebook => "Facebook",
            Platform::YouTube => "YouTube",
            Platform::Letterboxd => "Letterboxd",
            Platform::Miniflux => "Miniflux",
            Platform::Amazon => "Amazon",
            Platform::Trendyol => "Trendyol",
            Platform::Hepsiburada => "Hepsiburada",
            Platform::Steam => "Steam",
            Platform::ArtStation => "ArtStation",
            Platform::Kick => "Kick",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedPost {
    pub platform: Platform,
    pub is_spoiler: bool,
    /// Note/comment the user added besides the link (if any)
    pub user_comment: Option<String>,
    /// Original link (e.g. https://x.com/username/status/123)
    pub original_url: String,
}

// Twitter / X
static TWITTER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:(?:www|mobile)\.)?(?:x|twitter)\.com)/(?:i/web|([^/\s|<>]+))/status/(\d+)(?:/([a-zA-Z0-9_/]+))?/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Twitter regex")
});

// TikTok
static TIKTOK_VIDEO_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?tiktok\.com)/@([^/\s|<>]+)/(video|photo)/(\d+)/?(?:\?[^\s|<>]*)?")
        .expect("Invalid TikTok Video regex")
});
static TIKTOK_T_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?tiktok\.com)/t/([a-zA-Z0-9_-]+)/?(?:\?[^\s|<>]*)?")
        .expect("Invalid TikTok /t/ regex")
});
static TIKTOK_SHORT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(vm|vt)\.tiktok\.com)/([a-zA-Z0-9_-]+)/?(?:\?[^\s|<>]*)?")
        .expect("Invalid TikTok VM/VT regex")
});

// Instagram
static INSTAGRAM_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?instagram\.com)/(?:[A-Za-z0-9_.]{1,30}/)?(p|reel|reels|tv)/([a-zA-Z0-9_-]+)(?:/[^\s|<>]*)?/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Instagram regex")
});

// Reddit
static REDDIT_POST_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:(?:www|old|new|np|m|sh)\.)?reddit\.com)/(r|user|u)/([^/\s|<>]+)/comments/([a-zA-Z0-9]+)(?:/[^/\s|<>?#]+/([a-zA-Z0-9]+))?(?:/[^\s|<>]*)?/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Reddit Post regex")
});
static REDDIT_SHARE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:(?:www|old|new|np|m|sh)\.)?reddit\.com)/r/([^/\s|<>]+)/s/([a-zA-Z0-9_-]+)/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Reddit Share regex")
});
static REDDIT_SHORT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:(?i:https?)://(?i:redd\.it)/([a-zA-Z0-9]+)|(?i:https?)://(?i:(?:(?:www|old|new|np|m|sh)\.)?reddit\.com)/comments/([a-zA-Z0-9]+))(?:/[^\s|<>]*)?/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Reddit Short regex")
});

// Bluesky
static BLUESKY_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?bsky\.app)/profile/([^/\s|<>]+)/post/([a-zA-Z0-9]+)/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Bluesky regex")
});

// Spotify
static SPOTIFY_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:open\.spotify\.com)/(?:intl-[a-zA-Z-]+/)?(track|album|playlist|artist|episode|show)/([a-zA-Z0-9]{16,40})/?(?:\?[^\s|<>]*)?")
        .expect("Invalid Spotify regex")
});
static SPOTIFY_SHORT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:spotify\.link)/([A-Za-z0-9]+)[^\s|<>]*")
        .expect("Invalid Spotify short link regex")
});

// Newer public platforms
static TWITCH_CLIP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?(?:clips\.twitch\.tv/[A-Za-z0-9_-]+|twitch\.tv/[^/\s|<>]+/clip/[A-Za-z0-9_-]+)[^\s|<>()]*")
        .expect("valid Twitch clip regex")
});
/// `kick.com/{channel}/clips/{id}` and the old `kick.com/{channel}?clip={id}`.
static KICK_CLIP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?://(?:www\.)?kick\.com)/([A-Za-z0-9_-]+)(?:/clips/|/?\?(?:[^\s|<>()#]*&)?clip=)(clip_[A-Za-z0-9]+)[^\s|<>()]*")
        .expect("valid Kick clip regex")
});
static XBOX_CLIP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?xbox\.com/(?:[a-z]{2}-[a-z]{2}/)?play/media/([A-Za-z0-9]+)[^\s|<>()]*")
        .expect("valid Xbox clip regex")
});
static PIXIV_ARTWORK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?pixiv\.net/(?:[a-z]{2}/)?artworks/[0-9]+[^\s|<>()]*")
        .expect("valid Pixiv regex")
});
static ARTSTATION_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:(?:www\.)?artstation\.com/artwork|[A-Za-z0-9_-]+\.artstation\.com/projects)/([A-Za-z0-9]+)[^\s|<>()]*")
        .expect("valid ArtStation regex")
});
static TUMBLR_POST_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?(?:[A-Za-z0-9-]+\.tumblr\.com/post/[0-9]+|tumblr\.com/(?:[^/\s|<>]+/post/[0-9]+|[^/\s|<>]+/[0-9]+))[^\s|<>()]*")
        .expect("valid Tumblr regex")
});
static FACEBOOK_POST_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.|m\.)?facebook\.com/(?:[^/\s|<>]+/posts/(?:[0-9]+|pfbid[A-Za-z0-9_-]+)|watch/\?v=[0-9]+|videos/(?:[0-9]+|pfbid[A-Za-z0-9_-]+)|reel/[0-9]+)[^\s|<>()]*")
        .expect("valid Facebook regex")
});
static YOUTUBE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.|m\.)?youtube\.com/(?:post|shorts)/[A-Za-z0-9_-]+[^\s|<>()]*")
        .expect("valid YouTube regex")
});

// Miniflux
const MINIFLUX_HOST: &str = r"[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+(?::[0-9]{1,5})?";
const MINIFLUX_SEGMENT: &str = r"/[A-Za-z0-9._~-]+";

static MINIFLUX_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    let (h, s) = (MINIFLUX_HOST, MINIFLUX_SEGMENT);
    Regex::new(&format!(
        r"(?:((?i:https?))://((?i:miniflux)\.{h})((?:{s})*)/share/([0-9a-fA-F]{{40}})|((?i:https?))://({h})((?:{s})*/(?i:miniflux)(?:{s})*)/share/([0-9a-fA-F]{{40}}))[^\s|<>()]*"
    ))
    .expect("valid Miniflux regex")
});

// Letterboxd
static LETTERBOXD_FILM_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?letterboxd\.com)/film/([a-z0-9-]+)[^\s|<>()]*")
        .expect("valid Letterboxd film regex")
});
static LETTERBOXD_REVIEW_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:(?:www\.)?letterboxd\.com)/([A-Za-z0-9_]+)/film/([a-z0-9-]+)(?:/([0-9]{1,6}))?[^\s|<>()]*")
        .expect("valid Letterboxd review regex")
});
static LETTERBOXD_SHORT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i:https?)://(?i:boxd\.it)/([A-Za-z0-9]+)[^\s|<>]*").expect("valid boxd.it regex")
});
static LETTERBOXD_PROFILE_CANDIDATE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?letterboxd\.com/[^\s<>()|]*")
        .expect("valid Letterboxd profile candidate regex")
});
/// Letterboxd's fixed top-level paths: these are not usernames and must not count as profiles (e.g.
/// `/films/`, `/about/`, `/settings/`).
const LETTERBOXD_RESERVED_PROFILE_SEGMENTS: &[&str] = &[
    "about",
    "account",
    "activity",
    "advertise",
    "api",
    "api-beta",
    "apps",
    "contact",
    "country",
    "create-account",
    "crew",
    "decade",
    "diary",
    "dmca",
    "export",
    "film",
    "films",
    "followers",
    "following",
    "genre",
    "gift-guide",
    "guidelines",
    "help",
    "import",
    "incoming",
    "invite",
    "journal",
    "language",
    "likes",
    "list",
    "lists",
    "logout",
    "members",
    "network",
    "news",
    "notifications",
    "person",
    "podcast",
    "privacy",
    "pro",
    "register",
    "review",
    "reviews",
    "robots.txt",
    "rss",
    "s",
    "search",
    "settings",
    "showdown",
    "sign-in",
    "signin",
    "stats",
    "studio",
    "support",
    "tags",
    "terms",
    "theme",
    "welcome",
    "watchlist",
    "year-in-review",
];

/// Punctuation stuck to the end of an address (`...`, `,`, `!`) is not part of the profile link.
const URL_TRAILING_PUNCTUATION: [char; 8] = ['.', ',', ';', ':', '!', '?', '"', '\''];

/// Characters that would prematurely close or corrupt the Markdown link the
/// converter wraps these URLs in (`[:](url)` / `[**Platform**](<url>)`).
/// Left unescaped they let a crafted post URL inject arbitrary link text and a
/// second, attacker-chosen link target into a bot-authored message.
const MARKDOWN_UNSAFE: &[u8] = b"()[]<>\"{}|\\^`";

/// Percent-encodes URL characters that are unsafe inside Markdown link syntax.
/// `%` is deliberately passed through so already-encoded links stay intact.
fn encode_markdown_unsafe(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        let byte = ch as u32;
        if byte < 128 && MARKDOWN_UNSAFE.contains(&(byte as u8)) {
            out.push_str(&format!("%{byte:02X}"));
        } else {
            out.push(ch);
        }
    }
    out
}

/// Escapes both URLs of a parsed post so they can be embedded in Markdown safely.
fn sanitize_urls(post: ParsedPost) -> ParsedPost {
    ParsedPost {
        original_url: encode_markdown_unsafe(&post.original_url),
        ..post
    }
}

// Amazon

static AMAZON_DP_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.)?amazon\.com\.tr/(?:[^\s|<>()]*?/)?(?:dp|gp/product)/([A-Z0-9]{10})[^\s|<>()]*")
        .expect("valid Amazon regex")
});
static AMAZON_SHORT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(amzn\.eu/d|amzn\.to)/([A-Za-z0-9]+)[^\s|<>()]*")
        .expect("valid Amazon short link regex")
});

/// Amazon product page: `/dp/ASIN` is reduced to its canonical address without tracking parameters;
/// a short link (`amzn.eu/d/…`) reveals the ASIN only through a redirect and is left as is.
fn parse_amazon(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Amazon, &AMAZON_DP_REGEX, |caps| {
        let asin = caps.get(1)?.as_str().to_ascii_uppercase();
        Some(format!("https://www.amazon.com.tr/dp/{asin}"))
    })
    .or_else(|| {
        match_url(raw_content, Platform::Amazon, &AMAZON_SHORT_REGEX, |caps| {
            let base = caps.get(1)?.as_str().to_ascii_lowercase();
            Some(format!("https://{base}/{}", caps.get(2)?.as_str()))
        })
    })
}

// Trendyol

static TRENDYOL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:www\.|m\.)?trendyol\.com/([a-z0-9-]+/[a-z0-9-]+-p-[0-9]+)[^\s|<>()]*",
    )
    .expect("valid Trendyol regex")
});

/// Trendyol product page (`/{brand}/{name}-p-{id}`): query parameters (`boutiqueId`, tracking) are
/// dropped.
fn parse_trendyol(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Trendyol, &TRENDYOL_REGEX, |caps| {
        let path = caps.get(1)?.as_str().to_ascii_lowercase();
        Some(format!("https://www.trendyol.com/{path}"))
    })
}

// Hepsiburada

static HEPSIBURADA_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:www\.|m\.)?hepsiburada\.com/([a-z0-9-]+-pm?-[a-z0-9]+)[^\s|<>()]*")
        .expect("valid Hepsiburada regex")
});

/// Hepsiburada product page (`/{name}-p-{SKU}`, `/{name}-pm-{SKU}`): query parameters are dropped.
/// SKUs are uppercase (`HBCV0000FFASMJ`): the name is lowercased and the SKU uppercased.
fn parse_hepsiburada(raw_content: &str) -> Option<ParsedPost> {
    match_url(
        raw_content,
        Platform::Hepsiburada,
        &HEPSIBURADA_REGEX,
        |caps| {
            let path = caps.get(1)?.as_str();
            let (name, sku) = path.rsplit_once('-')?;
            Some(format!(
                "https://www.hepsiburada.com/{}-{}",
                name.to_ascii_lowercase(),
                sku.to_ascii_uppercase()
            ))
        },
    )
}

// Steam

static STEAM_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:store\.steampowered\.com|steamcommunity\.com|steamdb\.info)/app/([0-9]{1,10})\b(?:[/?#][^\s|<>()]*)?",
    )
    .expect("valid Steam regex")
});

static STEAM_NEWS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)https?://(?:store\.steampowered\.com/news/app/([0-9]{1,10})/view/([0-9]{1,20})|steamcommunity\.com/games/([0-9]{1,10})/announcements/detail/([0-9]{1,20}))\b(?:[/?#][^\s|<>()]*)?",
    )
    .expect("valid Steam news regex")
});

/// Steam app page: store, community hub or SteamDB (`/app/{id}`), all reduced to the canonical
/// `https://store.steampowered.com/app/{id}/`. Store news (`/news/app/{id}/view/{event}`) and
/// community announcements (`/games/{id}/announcements/detail/{announcement}`) keep their form
/// without the query: the two ids are resolved by different endpoints.
fn parse_steam(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Steam, &STEAM_NEWS_REGEX, |caps| {
        if let (Some(app), Some(gid)) = (caps.get(1), caps.get(2)) {
            return Some(format!(
                "https://store.steampowered.com/news/app/{}/view/{}",
                app.as_str(),
                gid.as_str()
            ));
        }
        Some(format!(
            "https://steamcommunity.com/games/{}/announcements/detail/{}",
            caps.get(3)?.as_str(),
            caps.get(4)?.as_str()
        ))
    })
    .or_else(|| {
        match_url(raw_content, Platform::Steam, &STEAM_REGEX, |caps| {
            let id: u64 = caps.get(1)?.as_str().parse().ok().filter(|id| *id > 0)?;
            Some(format!("https://store.steampowered.com/app/{id}/"))
        })
    })
}

const BIT_TWITTER: u32 = 1 << 0;
const BIT_TIKTOK: u32 = 1 << 1;
const BIT_INSTAGRAM: u32 = 1 << 2;
const BIT_REDDIT: u32 = 1 << 3;
const BIT_BLUESKY: u32 = 1 << 4;
const BIT_SPOTIFY: u32 = 1 << 5;
const BIT_TWITCH: u32 = 1 << 6;
const BIT_XBOX: u32 = 1 << 7;
const BIT_PIXIV: u32 = 1 << 8;
const BIT_TUMBLR: u32 = 1 << 9;
const BIT_FACEBOOK: u32 = 1 << 10;
const BIT_YOUTUBE: u32 = 1 << 11;
const BIT_LETTERBOXD: u32 = 1 << 12;
const BIT_MINIFLUX: u32 = 1 << 13;
const BIT_AMAZON: u32 = 1 << 14;
const BIT_TRENDYOL: u32 = 1 << 15;
const BIT_HEPSIBURADA: u32 = 1 << 16;
const BIT_STEAM: u32 = 1 << 17;
const BIT_ARTSTATION: u32 = 1 << 18;
const BIT_KICK: u32 = 1 << 19;

/// Scans the domains of all `http(s)://` links in the message in one pass, without allocating, and
/// returns a bit mask of the platforms that can match.
fn candidate_platform_mask(raw: &str) -> u32 {
    let bytes = raw.as_bytes();
    let mut mask = 0u32;
    let mut pos = 0;

    while let Some(rel) = memchr::memchr(b':', &bytes[pos..]) {
        let colon = pos + rel;
        pos = colon + 1;
        if colon < 4 || bytes.get(colon + 1..colon + 3) != Some(b"//") {
            continue;
        }
        let is_http = bytes[colon - 4..colon].eq_ignore_ascii_case(b"http")
            || (colon >= 5 && bytes[colon - 5..colon].eq_ignore_ascii_case(b"https"));
        if !is_http {
            continue;
        }
        let host_start = colon + 3;
        let mut host_end = host_start;
        while host_end < bytes.len()
            && !matches!(
                bytes[host_end],
                b'/' | b'?' | b'#' | b' ' | b'\t' | b'\n' | b'\r' | b'|' | b'<' | b'>' | b')'
            )
        {
            host_end += 1;
        }
        if host_end == host_start {
            continue;
        }
        // Strip the port, if any
        let host_bytes = &bytes[host_start..host_end];
        let host_no_port = match memchr::memchr(b':', host_bytes) {
            Some(c) => &host_bytes[..c],
            None => host_bytes,
        };
        let mut lower = [0u8; 64];
        let len = host_no_port.len();
        if len == 0 || len > lower.len() {
            // A very long custom domain can only be Miniflux
            mask |= BIT_MINIFLUX;
            continue;
        }
        for (dst, &src) in lower[..len].iter_mut().zip(host_no_port) {
            *dst = src.to_ascii_lowercase();
        }
        let host = &lower[..len];

        if host == b"x.com"
            || host == b"twitter.com"
            || host.ends_with(b".x.com")
            || host.ends_with(b".twitter.com")
        {
            mask |= BIT_TWITTER;
        } else if host == b"tiktok.com" || host.ends_with(b".tiktok.com") {
            mask |= BIT_TIKTOK;
        } else if host == b"instagram.com" || host.ends_with(b".instagram.com") {
            mask |= BIT_INSTAGRAM;
        } else if host == b"reddit.com" || host.ends_with(b".reddit.com") || host == b"redd.it" {
            mask |= BIT_REDDIT;
        } else if host == b"bsky.app" || host.ends_with(b".bsky.app") {
            mask |= BIT_BLUESKY;
        } else if host == b"open.spotify.com" || host == b"spotify.link" {
            mask |= BIT_SPOTIFY;
        } else if host == b"twitch.tv" || host.ends_with(b".twitch.tv") {
            mask |= BIT_TWITCH;
        } else if host == b"kick.com" || host == b"www.kick.com" {
            mask |= BIT_KICK;
        } else if host == b"xbox.com" || host.ends_with(b".xbox.com") {
            mask |= BIT_XBOX;
        } else if host == b"pixiv.net" || host.ends_with(b".pixiv.net") {
            mask |= BIT_PIXIV;
        } else if host == b"artstation.com" || host.ends_with(b".artstation.com") {
            mask |= BIT_ARTSTATION;
        } else if host == b"tumblr.com" || host.ends_with(b".tumblr.com") {
            mask |= BIT_TUMBLR;
        } else if host == b"facebook.com" || host.ends_with(b".facebook.com") {
            mask |= BIT_FACEBOOK;
        } else if host == b"youtube.com" || host.ends_with(b".youtube.com") || host == b"youtu.be" {
            mask |= BIT_YOUTUBE;
        } else if host == b"letterboxd.com"
            || host.ends_with(b".letterboxd.com")
            || host == b"boxd.it"
        {
            mask |= BIT_LETTERBOXD;
        } else if host == b"amazon.com.tr"
            || host == b"www.amazon.com.tr"
            || host == b"amzn.eu"
            || host == b"amzn.to"
        {
            mask |= BIT_AMAZON;
        } else if host == b"trendyol.com" || host.ends_with(b".trendyol.com") {
            mask |= BIT_TRENDYOL;
        } else if host == b"hepsiburada.com" || host.ends_with(b".hepsiburada.com") {
            mask |= BIT_HEPSIBURADA;
        } else if host == b"store.steampowered.com"
            || host == b"steamcommunity.com"
            || host == b"steamdb.info"
        {
            mask |= BIT_STEAM;
        }

        // Miniflux: `miniflux.<host>` or custom installs with `/share/` in the path.
        if host.starts_with(b"miniflux.")
            || (host_end < bytes.len() && bytes[host_end..].windows(7).any(|w| w == b"/share/"))
        {
            mask |= BIT_MINIFLUX;
        }
    }

    mask
}

/// Checks the message content against all supported platforms. For links the user names explicitly
/// (commands); shared messages go through [`shared_links`].
pub fn parse_message(raw_content: &str) -> Option<ParsedPost> {
    parse_except(raw_content, &[])
}

/// Links of one message that become cards; more stay as text on the first card.
pub const MAX_LINKS: usize = 4;

/// The links a user shared for others to see, in card order. The rest of the message is the comment
/// of the first one. Links of platforms in `skip` stay in that text, and so do links the user
/// marked as not to be touched ([`mute`]).
pub fn shared_links(raw_content: &str, skip: &[Platform]) -> Vec<ParsedPost> {
    let mut text = mute(raw_content);
    let mut posts: Vec<ParsedPost> = Vec::new();
    while posts.len() < MAX_LINKS
        && let Some(mut post) = parse_except(&text, skip)
    {
        text = post.user_comment.take().unwrap_or_default();
        if !posts
            .iter()
            .any(|known| known.original_url == post.original_url)
        {
            posts.push(post);
        }
    }
    if let Some(first) = posts.first_mut() {
        first.user_comment = Some(text.replace(MUTED, "://")).filter(|text| !text.is_empty());
    }
    posts
}

/// Stands in for `://` of a muted link, so that no pattern matches it.
const MUTED: &str = "\u{E000}";

/// Mutes the links a user does not want converted: in code (`` `...` ``), in `<...>` (Discord's
/// own syntax for "no preview") and after a `$`.
fn mute(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find(['`', ':']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.starts_with('`') {
            let ticks = rest.len() - rest.trim_start_matches('`').len();
            let body = &rest[ticks..];
            // An unclosed run is plain text.
            let end = closing_ticks(body, ticks).map_or(ticks, |close| 2 * ticks + close);
            out.push_str(&rest[..end].replace("://", MUTED));
            rest = &rest[end..];
        } else if let Some(address) = rest.strip_prefix("://") {
            let before = out.trim_end_matches(|c: char| c.is_ascii_alphabetic());
            let quiet = before.ends_with('$')
                || before.ends_with('<')
                    && address
                        .find(|c: char| c == '>' || c.is_whitespace())
                        .is_some_and(|end| address[end..].starts_with('>'));
            out.push_str(if quiet { MUTED } else { "://" });
            rest = address;
        } else {
            out.push(':');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Start of the next run of exactly `ticks` backticks.
fn closing_ticks(body: &str, ticks: usize) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = body[from..].find('`') {
        let start = from + at;
        let run = body[start..].len() - body[start..].trim_start_matches('`').len();
        if run == ticks {
            return Some(start);
        }
        from = start + run;
    }
    None
}

fn parse_except(raw_content: &str, skip: &[Platform]) -> Option<ParsedPost> {
    let mask = candidate_platform_mask(raw_content);
    if mask == 0 {
        return None;
    }

    type PlatformParser = fn(&str) -> Option<ParsedPost>;
    let parsers: &[(u32, PlatformParser)] = &[
        (BIT_TWITTER, parse_twitter),
        (BIT_TIKTOK, parse_tiktok),
        (BIT_INSTAGRAM, parse_instagram),
        (BIT_REDDIT, parse_reddit),
        (BIT_BLUESKY, parse_bluesky),
        (BIT_SPOTIFY, parse_spotify),
        (BIT_TWITCH, parse_twitch),
        (BIT_XBOX, parse_xbox),
        (BIT_PIXIV, parse_pixiv),
        (BIT_TUMBLR, parse_tumblr),
        (BIT_FACEBOOK, parse_facebook),
        (BIT_YOUTUBE, parse_youtube),
        (BIT_LETTERBOXD, parse_letterboxd),
        (BIT_MINIFLUX, parse_miniflux),
        (BIT_AMAZON, parse_amazon),
        (BIT_TRENDYOL, parse_trendyol),
        (BIT_HEPSIBURADA, parse_hepsiburada),
        (BIT_STEAM, parse_steam),
        (BIT_ARTSTATION, parse_artstation),
        (BIT_KICK, parse_kick),
    ];

    for &(bit, parse) in parsers {
        if (mask & bit) != 0
            && let Some(post) = parse(raw_content)
            && !skip.contains(&post.platform)
        {
            return Some(sanitize_urls(post));
        }
    }

    None
}

/// Removes the link at `start..end` from the text and returns the rest as the comment.
///
/// `<url>` is Discord's syntax to suppress the preview; it is stripped only as a matching `<` `>`
/// pair. A masked link (`[text](url)`) leaves its text.
fn extract_user_comment_span(
    raw_content: &str,
    mut start: usize,
    mut end: usize,
) -> Option<String> {
    if raw_content[..start].ends_with('<') && raw_content[end..].starts_with('>') {
        start -= 1;
        end += 1;
    }
    let mut label = "";
    if let Some(before) = raw_content[..start].strip_suffix("](")
        && let Some(open) = before.rfind('[')
    {
        // Some link patterns take the closing bracket along with the query.
        if raw_content[end..].starts_with(')') {
            end += 1;
        }
        if raw_content[..end].ends_with(')') {
            label = &before[open + 1..];
            start = open;
        }
    }
    let cleaned = format!("{}{label}{}", &raw_content[..start], &raw_content[end..])
        .trim()
        .to_string();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Counts `||` separators outside inline/block code (`...` or ` ```...``` `).
fn count_spoiler_pipes(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut count = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
            i += ticks;
            let mut j = i;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
                    if run == ticks {
                        i = j + run;
                        break;
                    }
                    j += run;
                } else {
                    j += 1;
                }
            }
        } else if bytes[i..].starts_with(b"||") {
            count += 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    count
}

/// Detects whether the link is wrapped in `||...||` spoiler marks.
///
/// Covers two cases:
/// 1. Directly `||url||`, `|| url ||`, `||<url>||`: the marks are removed from the comment.
/// 2. A wider block `||note url||`: the link is a spoiler if it is inside an odd number of opened
///    `||`.
fn detect_spoiler_span(
    raw_content: &str,
    mut start: usize,
    mut end: usize,
) -> (bool, usize, usize) {
    // Include the `<url>` brackets first, if any, so `||<url>||` is recognized.
    if raw_content[..start].ends_with('<') && raw_content[end..].starts_with('>') {
        start -= 1;
        end += 1;
    }
    // The link is in a spoiler only with an odd number of `||` before it (outside code blocks) and
    // a `||` after it; `||a|| url ||b||` is not matched, `` `||` ||url|| `` is.
    let pipes_before = count_spoiler_pipes(&raw_content[..start]);
    if pipes_before.is_multiple_of(2) {
        return (false, start, end);
    }
    let before = raw_content[..start].trim_end();
    let after = raw_content[end..].trim_start();
    if before.ends_with("||") && after.starts_with("||") {
        let new_start = before.len() - 2;
        let new_end = raw_content.len() - after.len() + 2;
        return (true, new_start, new_end);
    }
    if count_spoiler_pipes(&raw_content[end..]) > 0 {
        return (true, start, end);
    }
    (false, start, end)
}

/// Matches the link with a single plain pattern and extracts spoiler state and user comment in the
/// same pass.
fn match_url(
    raw_content: &str,
    platform: Platform,
    regex: &Regex,
    build: impl Fn(&Captures<'_>) -> Option<String>,
) -> Option<ParsedPost> {
    let caps = regex.captures(raw_content)?;
    let original_url = build(&caps)?;
    let matched = caps.get(0)?;
    let (is_spoiler, start, end) = detect_spoiler_span(raw_content, matched.start(), matched.end());
    Some(ParsedPost {
        platform,
        is_spoiler,
        user_comment: extract_user_comment_span(raw_content, start, end),
        original_url,
    })
}

/// Returns the whole match.
fn whole_link<'h>(caps: &Captures<'h>) -> Option<&'h str> {
    caps.get(0).map(|m| m.as_str())
}

/// Twitter/X.
fn parse_twitter(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Twitter, &TWITTER_REGEX, |caps| {
        let username = caps.get(1).map_or("i", |m| m.as_str());
        let tweet_id = caps.get(2)?.as_str();
        let extra = caps
            .get(3)
            .map(|m| format!("/{}", m.as_str()))
            .unwrap_or_default();
        Some(format!("https://x.com/{username}/status/{tweet_id}{extra}"))
    })
}

fn parse_tiktok(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::TikTok, &TIKTOK_VIDEO_REGEX, |caps| {
        let (user, kind, id) = (
            caps.get(1)?.as_str(),
            caps.get(2)?.as_str(),
            caps.get(3)?.as_str(),
        );
        Some(format!("https://www.tiktok.com/@{user}/{kind}/{id}"))
    })
    .or_else(|| {
        match_url(raw_content, Platform::TikTok, &TIKTOK_T_REGEX, |caps| {
            let id = caps.get(1)?.as_str();
            Some(format!("https://www.tiktok.com/t/{id}"))
        })
    })
    .or_else(|| {
        match_url(raw_content, Platform::TikTok, &TIKTOK_SHORT_REGEX, |caps| {
            let sub = caps.get(1)?.as_str().to_ascii_lowercase();
            let id = caps.get(2)?.as_str();
            Some(format!("https://{sub}.tiktok.com/{id}"))
        })
    })
}

/// Instagram.
fn parse_instagram(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Instagram, &INSTAGRAM_REGEX, |caps| {
        let kind = caps.get(1)?.as_str();
        let id = caps.get(2)?.as_str();
        Some(format!("https://www.instagram.com/{kind}/{id}"))
    })
}

/// Reddit.
fn parse_reddit(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Reddit, &REDDIT_POST_REGEX, |caps| {
        let prefix = caps.get(1)?.as_str();
        let target = caps.get(2)?.as_str();
        let id = caps.get(3)?.as_str();
        let section = if prefix == "u" { "user" } else { prefix };
        let comment = caps
            .get(4)
            .map(|comment| format!("/_/{}", comment.as_str()))
            .unwrap_or_default();
        Some(format!(
            "https://www.reddit.com/{section}/{target}/comments/{id}{comment}"
        ))
    })
    .or_else(|| {
        match_url(raw_content, Platform::Reddit, &REDDIT_SHARE_REGEX, |caps| {
            let sub = caps.get(1)?.as_str();
            let share_id = caps.get(2)?.as_str();
            Some(format!("https://www.reddit.com/r/{sub}/s/{share_id}"))
        })
    })
    .or_else(|| {
        match_url(raw_content, Platform::Reddit, &REDDIT_SHORT_REGEX, |caps| {
            let id = caps.get(1).or_else(|| caps.get(2))?.as_str();
            Some(format!("https://redd.it/{id}"))
        })
    })
}

fn parse_bluesky(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Bluesky, &BLUESKY_REGEX, |caps| {
        let handle = caps.get(1)?.as_str();
        let rkey = caps.get(2)?.as_str();
        Some(format!("https://bsky.app/profile/{handle}/post/{rkey}"))
    })
}

fn parse_spotify(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Spotify, &SPOTIFY_REGEX, |caps| {
        let kind = caps.get(1)?.as_str();
        let id = caps.get(2)?.as_str();
        Some(format!("https://open.spotify.com/{kind}/{id}"))
    })
    .or_else(|| {
        match_url(
            raw_content,
            Platform::Spotify,
            &SPOTIFY_SHORT_REGEX,
            |caps| {
                let token = caps.get(1)?.as_str();
                Some(format!("https://spotify.link/{token}"))
            },
        )
    })
}

fn canonical_clip_url(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches(['.', ',', '!', ';']);
    let path = raw.split(['?', '#']).next()?.trim_end_matches('/');
    let slug = path.rsplit('/').next()?;
    (!slug.is_empty()).then(|| format!("https://clips.twitch.tv/{slug}"))
}

fn parse_twitch(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Twitch, &TWITCH_CLIP_REGEX, |caps| {
        canonical_clip_url(whole_link(caps)?)
    })
}

fn parse_kick(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Kick, &KICK_CLIP_REGEX, |caps| {
        let channel = caps.get(1)?.as_str().to_ascii_lowercase();
        let id = caps.get(2)?.as_str();
        Some(format!("https://kick.com/{channel}/clips/{id}"))
    })
}

/// Xbox share link; the language prefix (`/tr-TR/`) is dropped and the id's case is kept.
fn parse_xbox(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Xbox, &XBOX_CLIP_REGEX, |caps| {
        Some(format!(
            "https://www.xbox.com/play/media/{}",
            caps.get(1)?.as_str()
        ))
    })
}

fn canonical_path_url(raw: &str, host: &str) -> Option<String> {
    let raw = raw.trim_end_matches(['.', ',', '!', ';']);
    let parsed = url::Url::parse(raw).ok()?;
    let path = parsed.path().trim_end_matches('/');
    (!path.is_empty()).then(|| format!("https://{host}{path}"))
}

/// `artstation.com/artwork/{hash}` and `{user}.artstation.com/projects/{hash}` → canonical artwork
/// address.
fn parse_artstation(raw_content: &str) -> Option<ParsedPost> {
    match_url(
        raw_content,
        Platform::ArtStation,
        &ARTSTATION_REGEX,
        |caps| {
            Some(format!(
                "https://www.artstation.com/artwork/{}",
                caps.get(1)?.as_str()
            ))
        },
    )
}

fn parse_pixiv(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Pixiv, &PIXIV_ARTWORK_REGEX, |caps| {
        canonical_path_url(whole_link(caps)?, "www.pixiv.net")
    })
}

fn tumblr_canonical(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches(['.', ',', '!', ';']);
    let parsed = url::Url::parse(raw).ok()?;
    let path = parsed.path().trim_end_matches('/');
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let host = parsed.host_str()?.to_ascii_lowercase();
    let is_subdomain = host.ends_with(".tumblr.com") && host != "www.tumblr.com";
    let blog = if is_subdomain {
        host.strip_suffix(".tumblr.com")?
    } else {
        *segments.first()?
    };
    let id_index = if is_subdomain {
        1
    } else if segments.get(1) == Some(&"post") {
        2
    } else {
        1
    };
    let id = segments
        .get(id_index)
        .filter(|id| id.chars().all(|c| c.is_ascii_digit()))?;
    if !is_subdomain {
        return Some(format!("https://www.tumblr.com/{blog}/{id}"));
    }
    Some(format!("https://{blog}.tumblr.com/post/{id}"))
}

fn parse_tumblr(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Tumblr, &TUMBLR_POST_REGEX, |caps| {
        tumblr_canonical(whole_link(caps)?)
    })
}

fn parse_facebook(raw_content: &str) -> Option<ParsedPost> {
    match_url(
        raw_content,
        Platform::Facebook,
        &FACEBOOK_POST_REGEX,
        |caps| {
            let raw = whole_link(caps)?.trim_end_matches(['.', ',', '!', ';']);
            let parsed = url::Url::parse(raw).ok()?;
            let mut original_url = format!("https://www.facebook.com{}", parsed.path());
            if let Some(query) = parsed.query()
                && parsed.path() == "/watch/"
            {
                original_url.push('?');
                original_url.push_str(query);
            }
            Some(original_url)
        },
    )
}

fn parse_youtube(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::YouTube, &YOUTUBE_REGEX, |caps| {
        canonical_path_url(whole_link(caps)?, "www.youtube.com")
    })
}

/// Miniflux share link. The canonical form is `{scheme}://{host}{subfolder}/share/{code}`
/// (lowercase host and code; the subfolder stays as is because paths are case-sensitive).
fn parse_miniflux(raw_content: &str) -> Option<ParsedPost> {
    match_url(raw_content, Platform::Miniflux, &MINIFLUX_REGEX, |caps| {
        let first = if caps.get(1).is_some() { 1 } else { 5 };
        let part = |i: usize| caps.get(first + i).map(|m| m.as_str());
        let scheme = part(0)?.to_ascii_lowercase();
        let host = part(1)?.to_ascii_lowercase();
        let code = part(3)?.to_ascii_lowercase();
        Some(format!("{scheme}://{host}{}/share/{code}", part(2)?))
    })
}

/// Letterboxd: user profiles, user reviews and film pages are supported; short links (`boxd.it`)
/// are resolved in the native engine.
fn parse_letterboxd(raw_content: &str) -> Option<ParsedPost> {
    match_url(
        raw_content,
        Platform::Letterboxd,
        &LETTERBOXD_REVIEW_REGEX,
        |caps| {
            let user = caps.get(1)?.as_str();
            let slug = caps.get(2)?.as_str();
            let entry = caps
                .get(3)
                .map(|n| format!("{}/", n.as_str()))
                .unwrap_or_default();
            Some(format!("https://letterboxd.com/{user}/film/{slug}/{entry}"))
        },
    )
    .or_else(|| {
        match_url(
            raw_content,
            Platform::Letterboxd,
            &LETTERBOXD_FILM_REGEX,
            |caps| {
                Some(format!(
                    "https://letterboxd.com/film/{}/",
                    caps.get(1)?.as_str()
                ))
            },
        )
    })
    .or_else(|| {
        match_url(
            raw_content,
            Platform::Letterboxd,
            &LETTERBOXD_SHORT_REGEX,
            |caps| Some(format!("https://boxd.it/{}", caps.get(1)?.as_str())),
        )
    })
    .or_else(|| parse_letterboxd_profile(raw_content))
}

/// Is the link a Letterboxd user profile with a single path segment? (`/{user}/`)
///
/// Film/review/list subpages, fixed top-level paths and addresses that are not usernames return
/// `None`. The address must be trimmed (the caller strips trailing punctuation).
pub(crate) fn letterboxd_profile_user(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !matches!(
            url.host_str(),
            Some("letterboxd.com" | "www.letterboxd.com")
        )
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let mut segments = url.path_segments()?.filter(|segment| !segment.is_empty());
    let user = segments.next()?;
    if segments.next().is_some()
        || user.len() > 30
        || !user
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    let lower = user.to_ascii_lowercase();
    if LETTERBOXD_RESERVED_PROFILE_SEGMENTS.contains(&lower.as_str()) {
        return None;
    }
    Some(user.to_string())
}

/// Finds the first valid Letterboxd profile link in the message.
///
/// Candidates are checked one by one: if the first match is a subpage (`/u/films/`), the search
/// goes on to the next. The spoiler form (`||url||`) is detected from the marks right around the
/// link.
fn parse_letterboxd_profile(raw_content: &str) -> Option<ParsedPost> {
    for candidate in LETTERBOXD_PROFILE_CANDIDATE_REGEX.find_iter(raw_content) {
        let token = candidate.as_str();
        let trimmed = token.trim_end_matches(URL_TRAILING_PUNCTUATION);
        let Some(user) = letterboxd_profile_user(trimmed) else {
            continue;
        };
        let (is_spoiler, start, end) = detect_spoiler_span(
            raw_content,
            candidate.start(),
            candidate.start() + trimmed.len(),
        );
        let url = format!("https://letterboxd.com/{user}/");
        return Some(ParsedPost {
            platform: Platform::Letterboxd,
            is_spoiler,
            user_comment: extract_user_comment_span(raw_content, start, end),
            original_url: url,
        });
    }
    None
}

#[cfg(test)]
mod trendyol_tests {
    use super::*;

    #[test]
    fn trendyol_product_link_drops_query_and_keeps_spoiler() {
        let p = parse_message(
            "see https://www.trendyol.com/apple/iphone-16-pro-max-p-857296077?boutiqueId=61&merchantId=451060",
        )
        .unwrap();
        assert_eq!(p.platform, Platform::Trendyol);
        assert_eq!(
            p.original_url,
            "https://www.trendyol.com/apple/iphone-16-pro-max-p-857296077"
        );
        let s = parse_message("|| https://m.trendyol.com/ahir-zaman/dil-belasi-p-939327587 ||")
            .unwrap();
        assert!(s.is_spoiler);
        assert_eq!(
            s.original_url,
            "https://www.trendyol.com/ahir-zaman/dil-belasi-p-939327587"
        );
    }

    #[test]
    fn non_product_trendyol_link_is_ignored() {
        assert!(parse_message("https://www.trendyol.com/sr?q=kitap").is_none());
        assert!(parse_message("https://www.trendyol.com/apple-x-b101470").is_none());
    }
}

#[cfg(test)]
mod steam_tests {
    use super::*;

    #[test]
    fn steam_app_links_from_store_community_and_steamdb_share_one_canonical_url() {
        for raw in [
            "see https://store.steampowered.com/app/1145360/Hades/?snr=1_7_15",
            "https://steamcommunity.com/app/1145360/reviews/",
            "https://steamdb.info/app/1145360/charts/",
            "https://store.steampowered.com/app/1145360",
        ] {
            let p = parse_message(raw).unwrap();
            assert_eq!(p.platform, Platform::Steam, "{raw}");
            assert_eq!(
                p.original_url,
                "https://store.steampowered.com/app/1145360/"
            );
        }
        let s = parse_message("|| https://store.steampowered.com/app/730/ ||").unwrap();
        assert!(s.is_spoiler);
    }

    #[test]
    fn steam_news_and_announcement_links_keep_their_ids() {
        let p = parse_message(
            "https://store.steampowered.com/news/app/700330/view/685271070563894457?l=english",
        )
        .unwrap();
        assert_eq!(p.platform, Platform::Steam);
        assert_eq!(
            p.original_url,
            "https://store.steampowered.com/news/app/700330/view/685271070563894457"
        );
        let c = parse_message(
            "see https://steamcommunity.com/games/730/announcements/detail/694279538276829776 nice",
        )
        .unwrap();
        assert_eq!(
            c.original_url,
            "https://steamcommunity.com/games/730/announcements/detail/694279538276829776"
        );
    }

    #[test]
    fn non_app_steam_links_are_ignored() {
        assert!(parse_message("https://store.steampowered.com/search/?term=hades").is_none());
        assert!(parse_message("https://store.steampowered.com/app/0/").is_none());
        assert!(parse_message("https://store.steampowered.com/app/12x/").is_none());
        assert!(parse_message("https://steamcommunity.com/id/gaben").is_none());
    }
}

#[cfg(test)]
mod hepsiburada_tests {
    use super::*;

    #[test]
    fn hepsiburada_product_links_drop_query_and_keep_sku_case() {
        let p = parse_message(
            "https://www.hepsiburada.com/asus-tuf-gaming-a16-p-HBCV0000FFASMJ?magaza=Hepsiburada&wt_gl=x",
        )
        .unwrap();
        assert_eq!(p.platform, Platform::Hepsiburada);
        assert_eq!(
            p.original_url,
            "https://www.hepsiburada.com/asus-tuf-gaming-a16-p-HBCV0000FFASMJ"
        );
        let s =
            parse_message("|| https://m.hepsiburada.com/apple-macbook-air-m5-pm-HBC0000D5X0MD ||")
                .unwrap();
        assert!(s.is_spoiler);
        assert_eq!(
            s.original_url,
            "https://www.hepsiburada.com/apple-macbook-air-m5-pm-HBC0000D5X0MD"
        );
    }

    #[test]
    fn non_product_hepsiburada_link_is_ignored() {
        assert!(parse_message("https://www.hepsiburada.com/ara?q=laptop").is_none());
        assert!(parse_message("https://www.hepsiburada.com/kampanyalar").is_none());
    }
}

#[cfg(test)]
mod amazon_tests {
    use super::*;

    #[test]
    fn amazon_dp_link_is_canonicalized_without_tracking() {
        let p = parse_message(
            "see https://www.amazon.com.tr/MSI-Cyborg-Dizustu/dp/B0GHR4L88D/ref=sr_1_1?tag=x&th=1",
        )
        .unwrap();
        assert_eq!(p.platform, Platform::Amazon);
        assert_eq!(p.original_url, "https://www.amazon.com.tr/dp/B0GHR4L88D");
        assert!(!p.is_spoiler);
    }

    #[test]
    fn amazon_short_link_and_spoiler() {
        let p = parse_message("https://amzn.eu/d/04JNI9Sx").unwrap();
        assert_eq!(p.platform, Platform::Amazon);
        assert_eq!(p.original_url, "https://amzn.eu/d/04JNI9Sx");
        let s = parse_message("|| https://www.amazon.com.tr/dp/B0GHR4L88D ||").unwrap();
        assert!(s.is_spoiler);
        assert_eq!(s.original_url, "https://www.amazon.com.tr/dp/B0GHR4L88D");
    }

    #[test]
    fn non_product_amazon_link_is_ignored() {
        assert!(parse_message("https://www.amazon.com.tr/gp/bestsellers/computers").is_none());
        // The card can read only the Turkish page (TL price, Turkish fields).
        assert!(parse_message("https://www.amazon.com/dp/B0GHR4L88D").is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// YouTube videos other than Shorts are not converted: Discord's own player stays.
    #[test]
    fn links_the_user_marked_are_left_alone() {
        let x = "https://x.com/a/status/1";
        for quiet in [
            format!("`{x}`"),
            format!("```\n{x}\n```"),
            format!("look: <{x}>"),
            format!("[text](<{x}>)"),
            format!("${x}"),
        ] {
            assert!(shared_links(&quiet, &[]).is_empty(), "{quiet}");
            assert!(
                parse_message(&quiet).is_some(),
                "a command still converts it"
            );
        }
        // An open backtick, a lone `<` or a price are not marks.
        for loud in [format!("` {x}"), format!("a < {x} >"), format!("5$ {x}")] {
            assert_eq!(shared_links(&loud, &[]).len(), 1, "{loud}");
        }
        let mixed = shared_links(&format!("<{x}> and https://x.com/b/status/2 `x://y`"), &[]);
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].original_url, "https://x.com/b/status/2");
        assert_eq!(
            mixed[0].user_comment.as_deref(),
            Some(format!("<{x}> and  `x://y`").as_str())
        );
    }

    #[test]
    fn every_link_of_a_message_becomes_a_post() {
        let text = "first https://x.com/a/status/1 ||https://x.com/b/status/2|| \
                    https://www.reddit.com/r/a/comments/abc/x/ https://x.com/a/status/1";
        let posts = shared_links(text, &[]);
        let urls: Vec<&str> = posts.iter().map(|p| p.original_url.as_str()).collect();
        assert_eq!(
            urls[..2],
            ["https://x.com/a/status/1", "https://x.com/b/status/2"]
        );
        assert_eq!(posts.len(), 3, "a repeated link gives one card: {urls:?}");
        assert_eq!(
            posts.iter().map(|p| p.is_spoiler).collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(posts[0].user_comment.as_deref(), Some("first"));
        assert!(posts[1..].iter().all(|p| p.user_comment.is_none()));

        // A link that gets no card stays readable on the card of the other one.
        let kept = shared_links(text, &[Platform::Reddit]);
        assert_eq!(kept.len(), 2);
        assert!(
            kept[0]
                .user_comment
                .as_deref()
                .unwrap()
                .contains("reddit.com")
        );

        let many = [1, 2, 3, 4, 5, 6]
            .map(|n| format!("https://x.com/a/status/{n}"))
            .join(" ");
        let posts = shared_links(&many, &[]);
        assert_eq!(posts.len(), MAX_LINKS);
        assert!(
            posts[0]
                .user_comment
                .as_deref()
                .unwrap()
                .contains("status/6")
        );
    }

    #[test]
    fn a_masked_link_leaves_its_text() {
        for link in ["https://x.com/a/status/1", "https://x.com/a/status/1?s=20"] {
            let post = parse_message(&format!("see [this one]({link}) now")).unwrap();
            assert_eq!(post.user_comment.as_deref(), Some("see this one now"));
            assert_eq!(post.original_url, "https://x.com/a/status/1");
        }
    }

    #[test]
    fn youtube_videos_are_left_to_discord() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ?si=abc",
        ] {
            assert_eq!(parse_message(url), None, "{url}");
        }
        let short = parse_message("see https://youtube.com/shorts/a-B_c1d2e3f?si=abc").unwrap();
        assert_eq!(short.platform, Platform::YouTube);
        assert_eq!(
            short.original_url,
            "https://www.youtube.com/shorts/a-B_c1d2e3f"
        );
    }

    #[test]
    fn miniflux_share_links_are_canonicalized() {
        let code = "5bf90f5776eaa9139d02f9a9a5d964d20a472f59";
        let parsed =
            parse_message(&format!("read https://Miniflux.Turta.us/share/{code}?x=1")).unwrap();
        assert_eq!(parsed.platform, Platform::Miniflux);
        assert_eq!(
            parsed.original_url,
            format!("https://miniflux.turta.us/share/{code}")
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(parsed.user_comment.as_deref(), Some("read"));
        assert!(
            parse_message(&format!("||https://miniflux.example.com/share/{code}||"))
                .unwrap()
                .is_spoiler
        );
        assert!(parse_miniflux("https://miniflux.example.com/share/abc").is_none());
        assert!(parse_miniflux(&format!("https://miniflux.site/share/{code}")).is_none());
        assert!(parse_miniflux(&format!("https://wiki.example.com/share/{code}")).is_none());
        assert!(parse_miniflux(&format!("https://site.com/feeds/share/{code}")).is_none());

        // Hosts using http or a subfolder.
        let url = |raw: String| parse_miniflux(&raw).unwrap().original_url;
        assert_eq!(
            url(format!("http://Miniflux.Example.com/share/{code}")),
            format!("http://miniflux.example.com/share/{code}")
        );
        assert_eq!(
            url(format!(
                "read https://Site.com/Apps/miniflux/share/{code}?x"
            )),
            format!("https://site.com/Apps/miniflux/share/{code}")
        );
        assert_eq!(
            url(format!("https://miniflux.example.com/rss/share/{code}")),
            format!("https://miniflux.example.com/rss/share/{code}")
        );
        assert!(
            parse_message(&format!("||http://site.com/miniflux/share/{code}||"))
                .unwrap()
                .is_spoiler
        );
    }

    #[test]
    fn letterboxd_links_are_canonicalized() {
        let parse =
            |text: &str| parse_letterboxd(text).map(|post| (post.original_url, post.is_spoiler));
        assert_eq!(
            parse("see https://letterboxd.com/film/parasite-2019/reviews/by/activity/?x=1"),
            Some(("https://letterboxd.com/film/parasite-2019/".into(), false))
        );
        assert_eq!(
            parse("https://www.letterboxd.com/hollieamanda/film/parasite-2019/"),
            Some((
                "https://letterboxd.com/hollieamanda/film/parasite-2019/".into(),
                false
            ))
        );
        assert_eq!(
            parse("||https://letterboxd.com/biri_1/film/heat-1995/2/||"),
            Some((
                "https://letterboxd.com/biri_1/film/heat-1995/2/".into(),
                true
            ))
        );
        assert_eq!(
            parse("https://boxd.it/2bg8"),
            Some(("https://boxd.it/2bg8".into(), false))
        );
        // A profile with a single path segment is converted; film, list and search subpages and
        // Letterboxd's fixed top-level paths are not profiles.
        assert_eq!(
            parse("https://letterboxd.com/hollieamanda/"),
            Some(("https://letterboxd.com/hollieamanda/".into(), false))
        );
        assert_eq!(
            parse("profile: https://letterboxd.com/hollieamanda"),
            Some(("https://letterboxd.com/hollieamanda/".into(), false))
        );
        assert_eq!(
            parse("||https://letterboxd.com/hollieamanda/?ref=spoiler||"),
            Some(("https://letterboxd.com/hollieamanda/".into(), true))
        );
        assert_eq!(parse("https://letterboxd.com/hollieamanda/films/"), None);
        assert_eq!(
            parse("https://letterboxd.com/hollieamanda/film/parasite-2019/"),
            Some((
                "https://letterboxd.com/hollieamanda/film/parasite-2019/".into(),
                false
            ))
        );
        assert_eq!(parse("https://letterboxd.com/films/"), None);
        assert_eq!(parse("https://letterboxd.com/about/"), None);
        assert_eq!(parse("https://letterboxd.com/someone/list/the-best/"), None);
        // A valid profile in the message is found even if a subpage is the first candidate.
        assert_eq!(
            parse("https://letterboxd.com/someone/films/ and https://letterboxd.com/hollieamanda/"),
            Some(("https://letterboxd.com/hollieamanda/".into(), false))
        );
        // No spoiler marks are left in the comment.
        let spoiler = parse_letterboxd("||https://letterboxd.com/hollieamanda/||").unwrap();
        assert!(spoiler.is_spoiler);
        assert_eq!(spoiler.user_comment, None);
        let spoiler =
            parse_letterboxd("see || https://letterboxd.com/hollieamanda/ || this").unwrap();
        assert_eq!(spoiler.user_comment.as_deref(), Some("see  this"));
        // The profile link is removed from the comment and the remaining text becomes the comment.
        let with_comment =
            parse_letterboxd("see https://letterboxd.com/hollieamanda/ so nice").unwrap();
        assert_eq!(with_comment.user_comment.as_deref(), Some("see  so nice"));
        let parsed = parse_message("https://letterboxd.com/film/heat-1995/").unwrap();
        assert_eq!(parsed.platform, Platform::Letterboxd);
    }

    #[test]
    fn test_twitter_parsing() {
        let content = "Great video https://x.com/elonmusk/status/123456789?s=20 watch this";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Twitter);
        assert_eq!(
            parsed.original_url,
            "https://x.com/elonmusk/status/123456789"
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(
            parsed.user_comment.as_deref(),
            Some("Great video  watch this")
        );
    }

    #[test]
    fn test_twitter_spoiler() {
        let content = "Hidden: ||https://twitter.com/jack/status/20||";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Twitter);
        assert!(parsed.is_spoiler);
        assert_eq!(parsed.user_comment.as_deref(), Some("Hidden:"));
    }

    #[test]
    fn test_tiktok_video() {
        let content = "https://www.tiktok.com/@scout2015/video/6718335390845095173";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::TikTok);
        assert_eq!(
            parsed.original_url,
            "https://www.tiktok.com/@scout2015/video/6718335390845095173"
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(parsed.user_comment, None);
    }

    #[test]
    fn test_tiktok_short() {
        let content = "Look at this https://vm.tiktok.com/ZM8abc123/ so funny";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::TikTok);
        assert_eq!(parsed.original_url, "https://vm.tiktok.com/ZM8abc123");
        assert_eq!(
            parsed.user_comment.as_deref(),
            Some("Look at this  so funny")
        );
    }

    #[test]
    fn test_instagram_reel() {
        let content = "https://www.instagram.com/reel/C3abcXYZ123/?igsh=abcdef";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Instagram);
        assert_eq!(
            parsed.original_url,
            "https://www.instagram.com/reel/C3abcXYZ123"
        );
    }

    #[test]
    fn test_reddit_post() {
        let content = "https://reddit.com/r/rust/comments/123456/why_rust_is_great/";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Reddit);
        assert_eq!(
            parsed.original_url,
            "https://www.reddit.com/r/rust/comments/123456"
        );
        assert!(!parsed.is_spoiler);
    }

    /// Without the comment id the card would show only the post instead of the comment.
    #[test]
    fn reddit_comment_links_keep_the_comment_id() {
        for (content, spoiler) in [
            (
                "https://www.reddit.com/r/rust/comments/abc123/baslik/def456/?context=3",
                false,
            ),
            (
                "||https://old.reddit.com/r/rust/comments/abc123/baslik/def456/||",
                true,
            ),
        ] {
            let parsed = parse_message(content).unwrap();
            assert_eq!(parsed.is_spoiler, spoiler);
            assert_eq!(
                parsed.original_url,
                "https://www.reddit.com/r/rust/comments/abc123/_/def456"
            );
        }
        // A post link that ends with the title is not mistaken for a comment.
        let parsed =
            parse_message("https://www.reddit.com/r/rust/comments/abc123/baslik/").unwrap();
        assert_eq!(
            parsed.original_url,
            "https://www.reddit.com/r/rust/comments/abc123"
        );
    }

    #[test]
    fn test_reddit_mobile_share() {
        let content = "Look at this https://www.reddit.com/r/pcmasterrace/s/AbCdEf1234 great";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Reddit);
        assert_eq!(
            parsed.original_url,
            "https://www.reddit.com/r/pcmasterrace/s/AbCdEf1234"
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(parsed.user_comment.as_deref(), Some("Look at this  great"));
    }

    #[test]
    fn test_reddit_shortlink() {
        let content = "https://redd.it/123456";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Reddit);
        assert_eq!(parsed.original_url, "https://redd.it/123456");
        assert!(!parsed.is_spoiler);
    }

    #[test]
    fn test_reddit_user_post() {
        let content = "https://www.reddit.com/u/someone/comments/abcdef12/";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Reddit);
        assert_eq!(
            parsed.original_url,
            "https://www.reddit.com/user/someone/comments/abcdef12"
        );
    }

    #[test]
    fn test_reddit_spoiler() {
        let content = "||https://old.reddit.com/r/news/comments/789xyz/breaking/||";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Reddit);
        assert_eq!(
            parsed.original_url,
            "https://www.reddit.com/r/news/comments/789xyz"
        );
        assert!(parsed.is_spoiler);
    }

    #[test]
    fn crafted_url_cannot_break_out_of_markdown_link() {
        // Attempt to break the [:](...) ending with a closing parenthesis and inject a second link
        // target
        let content = "https://www.reddit.com/r/x)y[sahte]/comments/abc";
        let parsed = parse_message(content).unwrap();

        let url = &parsed.original_url;
        assert!(!url.contains(')'), "Unescaped parenthesis: {url}");
        assert!(!url.contains('('), "Unescaped parenthesis: {url}");
        assert!(!url.contains('['), "Unescaped bracket: {url}");
        assert!(!url.contains(']'), "Unescaped bracket: {url}");
    }

    #[test]
    fn already_encoded_urls_are_left_intact() {
        let content = "https://x.com/a%20b/status/123";
        let parsed = parse_message(content).unwrap();
        assert_eq!(parsed.original_url, "https://x.com/a%20b/status/123");
    }

    #[test]
    fn test_bluesky_post() {
        let content = "||https://bsky.app/profile/alice.bsky.social/post/3k6abc123||";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Bluesky);
        assert_eq!(
            parsed.original_url,
            "https://bsky.app/profile/alice.bsky.social/post/3k6abc123"
        );
        assert!(parsed.is_spoiler);
    }

    #[test]
    fn test_spotify_track() {
        let content =
            "Listen to this https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc great";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Spotify);
        assert_eq!(
            parsed.original_url,
            "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT"
        );
        assert!(!parsed.is_spoiler);
        assert_eq!(
            parsed.user_comment.as_deref(),
            Some("Listen to this  great")
        );
    }

    #[test]
    fn test_spotify_intl_and_spoiler() {
        let content = "||https://open.spotify.com/intl-tr/album/1DFixLWuPkv3KT3TnV35m3||";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Spotify);
        assert_eq!(
            parsed.original_url,
            "https://open.spotify.com/album/1DFixLWuPkv3KT3TnV35m3"
        );
        assert!(parsed.is_spoiler);
    }

    #[test]
    fn test_spotify_short_link() {
        let content = "https://spotify.link/AbCdEf1234";
        let parsed = parse_message(content).unwrap();

        assert_eq!(parsed.platform, Platform::Spotify);
        assert_eq!(parsed.original_url, "https://spotify.link/AbCdEf1234");
    }

    #[test]
    fn new_platform_urls_have_canonical_forms_and_comments() {
        let cases = [
            (
                "see https://www.twitch.tv/channel/clip/Ab_C-123 not",
                Platform::Twitch,
                "https://clips.twitch.tv/Ab_C-123",
            ),
            (
                "klip https://www.xbox.com/tr-TR/play/media/esVuDv4Lyv?x=1",
                Platform::Xbox,
                "https://www.xbox.com/play/media/esVuDv4Lyv",
            ),
            (
                "||https://www.pixiv.net/en/artworks/12345||",
                Platform::Pixiv,
                "https://www.pixiv.net/en/artworks/12345",
            ),
            (
                "see https://www.artstation.com/artwork/41aq9k?x=1",
                Platform::ArtStation,
                "https://www.artstation.com/artwork/41aq9k",
            ),
            (
                "https://dardostudios.artstation.com/projects/41aq9k",
                Platform::ArtStation,
                "https://www.artstation.com/artwork/41aq9k",
            ),
            (
                "not https://artist.tumblr.com/post/987654321?x=1",
                Platform::Tumblr,
                "https://artist.tumblr.com/post/987654321",
            ),
            (
                "https://www.tumblr.com/ballots/829790623215321088?source=share",
                Platform::Tumblr,
                "https://www.tumblr.com/ballots/829790623215321088",
            ),
            (
                "https://www.facebook.com/example/posts/123456?comment_id=2",
                Platform::Facebook,
                "https://www.facebook.com/example/posts/123456",
            ),
            (
                "https://www.facebook.com/NASA/posts/pfbid02yLSD4sQr4mcpEEKwHR3jVmJmRMk6ReLukg697i5a731BXyY8mZ4hwwTT8s49852bl",
                Platform::Facebook,
                "https://www.facebook.com/NASA/posts/pfbid02yLSD4sQr4mcpEEKwHR3jVmJmRMk6ReLukg697i5a731BXyY8mZ4hwwTT8s49852bl",
            ),
            (
                "hello https://m.youtube.com/post/UCabc_123",
                Platform::YouTube,
                "https://www.youtube.com/post/UCabc_123",
            ),
        ];
        for (input, platform, url) in cases {
            let parsed = parse_message(input).expect("the new platform link must be found");
            assert_eq!(parsed.platform, platform);
            assert_eq!(parsed.original_url, url);
        }
        assert!(
            parse_message("||https://www.pixiv.net/en/artworks/12345||")
                .expect("spoiler")
                .is_spoiler
        );
    }

    #[test]
    fn kick_clip_links_are_canonicalized() {
        let clip = "https://kick.com/mertgunhan/clips/clip_01HV54NQ1YQ65DSM3JRKZ1CBFX";
        for input in [
            clip.to_string(),
            format!("bak {clip}?utm=x not"),
            "https://www.kick.com/MertGunhan?clip=clip_01HV54NQ1YQ65DSM3JRKZ1CBFX".into(),
        ] {
            let parsed = parse_message(&input).expect("the Kick clip must be found");
            assert_eq!(parsed.platform, Platform::Kick);
            assert_eq!(parsed.original_url, clip, "{input}");
        }
        assert!(parse_message(&format!("||{clip}||")).unwrap().is_spoiler);
    }

    #[test]
    fn non_canonical_new_platform_pages_are_ignored() {
        for input in [
            "https://www.twitch.tv/channel",
            "https://kick.com/mertgunhan",
            "https://kick.com/mertgunhan/videos/123",
            "https://www.xbox.com/tr-TR/play",
            "https://www.pixiv.net/users/123",
            "https://artist.tumblr.com/",
            "https://www.facebook.com/example",
            "https://www.youtube.com/channel/abc",
        ] {
            assert!(parse_message(input).is_none(), "{input}");
        }
    }

    #[test]
    fn mobile_web_and_uppercase_host_forms_are_canonicalized() {
        let cases = [
            (
                "https://mobile.twitter.com/jack/status/20",
                Platform::Twitter,
                "https://x.com/jack/status/20",
            ),
            (
                "https://x.com/i/web/status/1234567890",
                Platform::Twitter,
                "https://x.com/i/status/1234567890",
            ),
            (
                "https://X.COM/Jack/status/20?s=1",
                Platform::Twitter,
                "https://x.com/Jack/status/20",
            ),
            (
                "https://www.instagram.com/some.user.name/p/C3abcXYZ123/?igsh=x",
                Platform::Instagram,
                "https://www.instagram.com/p/C3abcXYZ123",
            ),
            (
                "https://www.instagram.com/some.user_1/reel/C3abcXYZ123/",
                Platform::Instagram,
                "https://www.instagram.com/reel/C3abcXYZ123",
            ),
            (
                "https://WWW.Instagram.com/p/C3abc",
                Platform::Instagram,
                "https://www.instagram.com/p/C3abc",
            ),
            (
                "https://m.reddit.com/r/rust/comments/abc123/baslik/",
                Platform::Reddit,
                "https://www.reddit.com/r/rust/comments/abc123",
            ),
            (
                "https://sh.reddit.com/r/rust/comments/abc123",
                Platform::Reddit,
                "https://www.reddit.com/r/rust/comments/abc123",
            ),
            (
                "https://Reddit.com/r/rust/s/AbC123",
                Platform::Reddit,
                "https://www.reddit.com/r/rust/s/AbC123",
            ),
        ];
        for (input, platform, url) in cases {
            let parsed = parse_message(input).unwrap_or_else(|| panic!("{input}"));
            assert_eq!(parsed.platform, platform, "{input}");
            assert_eq!(parsed.original_url, url, "{input}");
        }

        let tiktok = parse_message("https://VM.TikTok.com/ZM8abc123/").unwrap();
        assert_eq!(tiktok.original_url, "https://vm.tiktok.com/ZM8abc123");
    }

    #[test]
    fn instagram_profile_pages_are_still_ignored() {
        for input in [
            "https://www.instagram.com/some.user/",
            "https://www.instagram.com/some.user/reels/",
        ] {
            assert!(parse_message(input).is_none(), "{input}");
        }
    }

    #[test]
    fn embed_suppressed_links_leave_no_angle_bracket_residue() {
        for (input, comment) in [
            ("<https://x.com/jack/status/20>", None),
            (
                "see <https://x.com/jack/status/20?s=20> this",
                Some("see  this"),
            ),
            ("<https://www.instagram.com/p/C3abc/>", None),
            ("<https://www.reddit.com/r/rust/comments/abc123/>", None),
            ("not <https://www.pixiv.net/artworks/12345>", Some("not")),
            ("a < b https://x.com/jack/status/20", Some("a < b")),
        ] {
            let parsed = parse_message(input).unwrap_or_else(|| panic!("{input}"));
            assert_eq!(parsed.user_comment.as_deref(), comment, "{input}");
        }
    }
}
