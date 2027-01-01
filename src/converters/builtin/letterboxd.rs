//! Letterboxd film, user review and user profile cards (native, Components V2).
//!
//! Data comes from public pages that need no login or API key:
//! - **Film page** (`/film/{slug}/`): the JSON-LD `Movie` object has the title, poster, director,
//!   cast, genres, country, runtime, description and Letterboxd average (`aggregateRating`);
//!   tagline, original title, year, trailer and IMDb/TMDB links come from the HTML.
//! - **Review page** (`/{user}/film/{slug}/`): the JSON-LD `Review` object has the author, rating,
//!   text (with paragraphs) and date; likes, heart, rewatch, watch date and spoiler warning come
//!   from the HTML.
//! - **Profile page** (`/{user}/`): no JSON-LD. Display name, avatar, badge (Pro/Patron/HQ), bio,
//!   statistics (films, this year, lists, following, followers), location, favorite films and
//!   recent activity come from the HTML.
//!
//! Cloudflare answers 403 to ordinary User-Agents on Letterboxd's profile and numbered review
//! pages. Discord's link bot identifier is exempt; since the bot's output is a Discord card too, it
//! uses that identifier with its own name appended (see [`LETTERBOXD_USER_AGENT`]). If the page is
//! still unreadable, a review falls back to the film card with a linked note about whose review it
//! is. `boxd.it` short links are resolved to their target; the final address identifies it even
//! when the response is blocked.

use crate::locale::Lang;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use tracing::debug;

use super::components::{self, expandable, row, separator, text, thumbnail};
use super::render::{escape_markdown, format_count};
use super::v2::COMPONENTS_V2_FLAG;
use super::{Author, BuiltinPost, CustomCard, REQUEST_TIMEOUT, USER_AGENT, unescape_html};
use crate::converters::parser::{ParsedPost, Platform, letterboxd_profile_user, parse_message};
use crate::utils::truncate_chars;

const LETTERBOXD: &str = "https://letterboxd.com";
/// Letterboxd green (from the three dots of the logo): film card.
const LETTERBOXD_GREEN: u32 = 0x00E054;
/// Letterboxd orange: user review card.
const LETTERBOXD_ORANGE: u32 = 0xFF8000;
/// Letterboxd blue (from the three dots of the logo): user profile card.
const LETTERBOXD_BLUE: u32 = 0x40BCF4;

/// The bot's own (application) emoji, visible in every server. The card is cached source data,
/// independent of sending, so icons are constants rather than settings (like the Spotify logos).
#[derive(Debug, Clone, Copy)]
struct Emoji {
    name: &'static str,
    id: &'static str,
}

impl Emoji {
    /// Form used in text: `<:name:id>`.
    fn tag(self) -> String {
        format!("<:{}:{}>", self.name, self.id)
    }

    /// Button `emoji` field.
    fn json(self) -> Value {
        json!({ "name": self.name, "id": self.id })
    }
}

// Icons made from Letterboxd's own sprite.
const EMOJI_LOGO: Emoji = Emoji {
    name: "letterboxd",
    id: "1563865506841362505",
};
const EMOJI_STAR: Emoji = Emoji {
    name: "lb_star",
    id: "1563865502881808486",
};
const EMOJI_HALF: Emoji = Emoji {
    name: "lb_half",
    id: "1563865487144914995",
};
const EMOJI_LIKE: Emoji = Emoji {
    name: "lb_like",
    id: "1563865488831029358",
};
const EMOJI_REWATCH: Emoji = Emoji {
    name: "lb_rewatch",
    id: "1563865499153072229",
};
const EMOJI_REVIEW: Emoji = Emoji {
    name: "lb_review",
    id: "1563865497492131860",
};
const EMOJI_SPOILER: Emoji = Emoji {
    name: "lb_spoiler",
    id: "1563865500931330179",
};
const EMOJI_LIKES: Emoji = Emoji {
    name: "lb_likes",
    id: "1563865490441506826",
};
const EMOJI_PLAY: Emoji = Emoji {
    name: "lb_play",
    id: "1563865496019927101",
};
const EMOJI_FILMS: Emoji = Emoji {
    name: "lb_films",
    id: "1563865484900962304",
};
const EMOJI_THIS_YEAR: Emoji = Emoji {
    name: "lb_thisyear",
    id: "1563865504420986910",
};
const EMOJI_LISTS: Emoji = Emoji {
    name: "lb_lists",
    id: "1563865491725099060",
};
const EMOJI_PEOPLE: Emoji = Emoji {
    name: "lb_people",
    id: "1563865494522437662",
};
const EMOJI_PRO: Emoji = Emoji {
    name: "lb_pro",
    id: "1572272240416784535",
};
const EMOJI_PATRON: Emoji = Emoji {
    name: "lb_patron",
    id: "1563865493029257216",
};

/// Cloudflare answers 403 to ordinary User-Agents on profile and numbered review pages. Discord's
/// link bot identifier passes; the bot's own name is appended so its requests are not anonymous and
/// can be told apart on the server side.
static LETTERBOXD_USER_AGENT: LazyLock<String> = LazyLock::new(|| {
    format!("Mozilla/5.0 (compatible; Discordbot/2.0; +https://discordapp.com) {USER_AGENT}")
});

/// Limits of the description and review text on the card; anything past `PREVIEW_CHARS` sits
/// collapsed under "Show more".
const SYNOPSIS_LIMIT: usize = 1_500;
const REVIEW_LIMIT: usize = 2_500;
/// The follow feed's embed has no collapsible section, so its review is shorter.
const EMBED_REVIEW_LIMIT: usize = 1_500;
const PREVIEW_CHARS: usize = 500;
/// Hidden text is just a black bar while closed; keep it short.
const SPOILER_LIMIT: usize = 280;
/// Long film names in recent activity are shortened to fit one line with stars and icons.
const ACTIVITY_TITLE_LIMIT: usize = 36;
/// Card limits for the profile bio and lists.
const BIO_LIMIT: usize = 1_200;
const MAX_CAST: usize = 3;
const MAX_GENRES: usize = 4;
const MAX_FAVORITES: usize = 4;
const MAX_RECENT: usize = 4;
const MAX_PROFILE_LINKS: usize = 2;

static TARGET_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^https://letterboxd\.com/(?:film/([a-z0-9-]+)/|([A-Za-z0-9_]+)/film/([a-z0-9-]+)/(?:([0-9]{1,6})/)?)")
        .expect("valid Letterboxd target regex")
});
static JSON_LD_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<script type="application/ld\+json">(.*?)</script>"#)
        .expect("valid JSON-LD regex")
});
static CDATA_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/").expect("valid comment regex"));
static YEAR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<span class="releasedate"><a href="/films/year/([0-9]{4})/">"#)
        .expect("valid year regex")
});
static TAGLINE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h4 class="tagline">(.*?)</h4>"#).expect("valid tagline regex")
});
static ORIGINAL_NAME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h2 class="originalname"[^>]*>(.*?)</h2>"#)
        .expect("valid original title regex")
});
static RUNTIME_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"text-footer">\s*([0-9]{1,4})(?:&nbsp;|\s)mins"#).expect("valid runtime regex")
});
static IMDB_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"href="https?://www\.imdb\.com/title/(tt[0-9]{5,10})/"#).expect("valid IMDb regex")
});
static TMDB_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"href="https://www\.themoviedb\.org/(movie|tv)/([0-9]{1,10})/?""#)
        .expect("valid TMDB regex")
});
static TRAILER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"class="[^"]*js-video-zoom[^"]*"[^>]*?\bhref="//www\.youtube(?:-nocookie)?\.com/embed/([A-Za-z0-9_-]{6,20})"#)
        .expect("valid trailer regex")
});
static TAG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").expect("valid tag regex"));
static WATCHED_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)class="view-date">\s*Watched\s*<a href="/[^/"]+/diary/for/([0-9]{4})/([0-9]{2})/([0-9]{2})/""#)
        .expect("valid watch date regex")
});
static LIKES_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)review-like".{0,800}?data-count="([0-9]{1,12})""#).expect("valid like regex")
});
/// Poster data that the poster component resolves (JSON with HTML entities). Contains
/// `preferredAlternativePosterId` if the owner chose a custom poster.
static RESOLVABLE_POSTER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"data-resolvable-poster-path='([^']{1,2000})'")
        .expect("valid resolvable poster regex")
});
static AVATAR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<a class="avatar[^"]*" href="/([A-Za-z0-9_]+)/"\s*>\s*<img src="(https://(?:a\.ltrbxd\.com|secure\.gravatar\.com)/[^"]+)""#)
        .expect("valid avatar regex")
});
/// Size part of a resized image on the CDN (`-0-230-0-345-crop`).
static CROP_SIZE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-0-\d{1,4}-0-\d{1,4}-crop").expect("valid size regex"));

// Profile page
static PROFILE_HEADER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<(?:div|section) class="profile-header[^"]*"[^>]*>"#)
        .expect("valid profile header regex")
});
static PROFILE_H1_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<h1 class="person-display-name[^"]*"[^>]*>(.*?)</h1>"#)
        .expect("valid profile name regex")
});
static PROFILE_LABEL_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<span class="label">(.*?)</span>"#).expect("valid profile label regex")
});
/// The block with the "Review by" heading on a review page. It contains only the reviewer's badge;
/// other users' badges are outside it.
static REVIEW_HEADER_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<div class="person-summary.*?</h1>"#).expect("valid review heading regex")
});
static PROFILE_BADGE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<span class="badge[^"]*">(.*?)</span>"#).expect("valid badge regex")
});
static PROFILE_AVATAR_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<div class="profile-avatar">.*?<img src="([^"]+)""#)
        .expect("valid profile avatar regex")
});
static PROFILE_BIO_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<div class="[^"]*js-bio-content[^"]*"[^>]*>(.*?)</div>"#)
        .expect("valid profile bio regex")
});
static PROFILE_STAT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<h4 class="profile-statistic[^"]*"[^>]*>.*?<span class="value">([^<]+)</span><span[^>]*>([^<]+)</span>"#,
    )
    .expect("valid profile statistic regex")
});
static PROFILE_METADATUM_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<(?:div|a) class="metadatum[^"]*"[^>]*>(.*?)</(?:div|a)>"#)
        .expect("valid profile meta regex")
});
static PROFILE_HREF_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)<a [^>]*href="(https?://[^"]+)""#).expect("valid profile link regex")
});
static PROFILE_ITEM_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)data-item-name="([^"]+)"[^>]*?data-item-link="([^"]+)""#)
        .expect("valid profile item regex")
});
static PROFILE_TARGET_LINK_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"data-target-link="([^"]+)""#).expect("valid profile activity link regex")
});
static PROFILE_RATED_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"class="rating rated-([0-9]{1,2})""#).expect("valid profile rating regex")
});
/// Tags that break blocks and lines when the bio HTML is turned into paragraphs.
static PROFILE_PARAGRAPH_BREAK_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)</p\s*>|</div\s*>").expect("valid paragraph break regex"));
static PROFILE_BR_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<br\s*/?>").expect("valid line break regex"));
static RSS_ITEM_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<item>(.*?)</item>").expect("valid RSS item regex"));
static RSS_IMAGE_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"<img src="([^"]+)""#).expect("valid RSS image regex"));
static OG_IMAGE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta\s+property="og:image"\s+content="([^"]+)""#)
        .expect("valid og:image regex")
});

static OG_TITLE_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta\s+property="og:title"\s+content="([^"]+)""#)
        .expect("valid og:title regex")
});
static SEARCH_RESULT_REGEX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"data-item-slug="([a-z0-9-]+)""#).expect("valid search result regex")
});

/// Card target: a film, a user review (with the entry number for a rewatch) or a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Film {
        slug: String,
    },
    Review {
        user: String,
        slug: String,
        entry: Option<u32>,
    },
    Profile {
        user: String,
    },
}

impl Target {
    fn from_url(url: &str) -> Option<Self> {
        // A profile path has a single segment; `letterboxd_profile_user` rejects film/review
        // subpaths, fixed pages (`/films/`, `/about/` …) and invalid names.
        if let Some(user) = letterboxd_profile_user(url) {
            return Some(Self::Profile { user });
        }
        let caps = TARGET_REGEX.captures(url)?;
        if let Some(slug) = caps.get(1) {
            return Some(Self::Film {
                slug: slug.as_str().to_string(),
            });
        }
        Some(Self::Review {
            user: caps.get(2)?.as_str().to_string(),
            slug: caps.get(3)?.as_str().to_string(),
            entry: caps.get(4).and_then(|n| n.as_str().parse().ok()),
        })
    }

    fn slug(&self) -> Option<&str> {
        match self {
            Self::Film { slug } | Self::Review { slug, .. } => Some(slug),
            Self::Profile { .. } => None,
        }
    }

    /// The film's page; a profile target has no film.
    fn film_url(&self) -> Option<String> {
        self.slug().map(film_page_url)
    }

    fn url(&self) -> String {
        match self {
            Self::Film { slug } => film_page_url(slug),
            Self::Review { user, slug, entry } => {
                let entry = entry.map(|n| format!("{n}/")).unwrap_or_default();
                format!("{LETTERBOXD}/{user}/film/{slug}/{entry}")
            }
            Self::Profile { user } => format!("{LETTERBOXD}/{user}/"),
        }
    }
}

fn film_page_url(slug: &str) -> String {
    format!("{LETTERBOXD}/film/{slug}/")
}

/// A Letterboxd page: the final address and (only on 2xx) the body.
struct Page {
    url: String,
    status: u16,
    body: Option<String>,
}

/// Turns a Letterboxd link into a card.
pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    let (target, page) = resolve(client, &parsed.original_url).await?;
    match &target {
        Target::Film { slug } => {
            let film_url = film_page_url(slug);
            let html = page
                .body
                .as_deref()
                .ok_or_else(|| format!("Letterboxd film page could not be fetched: {film_url}"))?;
            let film = parse_film(html, &film_url)?;
            Ok(film_post(&film, None, lang))
        }
        Target::Review { user, slug, .. } => {
            if let Some(html) = page.body.as_deref()
                && let Some(mut review) = parse_review(html, &target)
            {
                if let Some(poster) = custom_poster(client, html, slug).await {
                    review.poster = Some(poster);
                }
                return Ok(review_post(&review, lang));
            }
            // The review page was blocked or unreadable: film card + review note.
            debug!(
                "Letterboxd review page unreadable, falling back to the film card: {}",
                target.url()
            );
            let film_url = film_page_url(slug);
            let film_page = get_page(client, &film_url).await?;
            let html = film_page
                .body
                .ok_or_else(|| format!("Letterboxd film page could not be fetched: {film_url}"))?;
            let film = parse_film(&html, &film_url)?;
            Ok(film_post(
                &film,
                Some(&ReviewLink {
                    user: user.clone(),
                    url: target.url(),
                }),
                lang,
            ))
        }
        Target::Profile { .. } => {
            let html = page.body.as_deref().ok_or_else(|| {
                format!(
                    "Letterboxd profile page could not be fetched (possibly blocked by Cloudflare): {}",
                    target.url()
                )
            })?;
            let profile = parse_profile(html, &target)?;
            Ok(profile_post(&profile, lang))
        }
    }
}

/// Resolves the link to its target and page. A `boxd.it` short link is resolved and downloaded in
/// one request; the final address, not the body, decides the target (a blocked page still yields
/// one).
async fn resolve(client: &reqwest::Client, original_url: &str) -> Result<(Target, Page), String> {
    let page = get_page(client, original_url).await?;
    let target = Target::from_url(&page.url)
        .or_else(|| Target::from_url(original_url))
        .ok_or_else(|| format!("Letterboxd target could not be resolved: {original_url}"))?;
    Ok((target, page))
}

/// Downloads the page. On a non-2xx status the body is not read but the final address is still
/// returned (used by short links and the blocked-review fallback). Only `letterboxd.com` may be
/// reached.
///
/// The User-Agent is Discord's link bot identifier on purpose: Cloudflare stops ordinary ones with
/// 403 on profile and numbered review pages.
async fn get_page(client: &reqwest::Client, url: &str) -> Result<Page, String> {
    let response = client
        .get(url)
        .header("user-agent", LETTERBOXD_USER_AGENT.as_str())
        .header("accept", "text/html,application/xhtml+xml;q=0.9,*/*;q=0.8")
        .header("accept-language", "en-US,en;q=0.9")
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Letterboxd request failed ({url}): {e}"))?;
    let final_url = response.url().clone();
    if final_url.scheme() != "https" || final_url.host_str() != Some("letterboxd.com") {
        return Err(format!(
            "Letterboxd link led to an unexpected address: {final_url}"
        ));
    }
    let status = response.status();
    let body = if status.is_success() {
        Some(super::read_limited_text(response, url).await?)
    } else {
        debug!("Letterboxd page returned {status}: {final_url}");
        None
    };
    Ok(Page {
        url: final_url.to_string(),
        status: status.as_u16(),
        body,
    })
}

/// Custom poster chosen by the reviewer (Patron/Pro): replaces the default.
async fn custom_poster(client: &reqwest::Client, html: &str, slug: &str) -> Option<String> {
    resolve_poster(client, &custom_poster_path(html, slug)?).await
}

/// Letterboxd's poster resolver (`…/poster/std/{id}/600/`) returns the CDN address of the custom
/// poster; the page does this in the browser. `None` on error: the card keeps the default poster.
async fn resolve_poster(client: &reqwest::Client, path: &str) -> Option<String> {
    let url = format!("{LETTERBOXD}{path}");
    let body = match get_page(client, &url).await {
        Ok(page) => page.body?,
        Err(error) => {
            debug!("Letterboxd custom poster could not be resolved: {error}");
            return None;
        }
    };
    let value: Value = serde_json::from_str(&body).ok()?;
    text_of(&value, "url")
        .filter(|url| url.starts_with("https://a.ltrbxd.com/"))
        .map(|url| large_poster(&url))
}

// Parsing

/// Resolver path of the reviewed film's custom poster. Other posters on the page (the user's other
/// films) are skipped: only an entry whose `posteredBaseLink` points at this film counts.
fn custom_poster_path(html: &str, slug: &str) -> Option<String> {
    let base = format!("/film/{slug}/");
    RESOLVABLE_POSTER_REGEX
        .captures_iter(html)
        .find_map(|caps| {
            let value: Value = serde_json::from_str(&unescape_html(&caps[1])).ok()?;
            if value.get("posteredBaseLink").and_then(Value::as_str) != Some(base.as_str()) {
                return None;
            }
            let id = match value.get("preferredAlternativePosterId")? {
                Value::String(id) => id.clone(),
                Value::Number(id) => id.to_string(),
                _ => return None,
            };
            if id.is_empty() || id.len() > 12 || !id.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let mut path = format!("{base}poster/std/{id}/600/");
            if let Some(key) = value
                .get("cacheBustingKey")
                .and_then(Value::as_str)
                .filter(|key| key.len() <= 16 && key.bytes().all(|b| b.is_ascii_alphanumeric()))
            {
                path.push_str(&format!("?k={key}"));
            }
            Some(path)
        })
}

/// The page's first JSON-LD object with a matching `@type` (Letterboxd wraps it in `/* <![CDATA[
/// */`).
fn json_ld(html: &str, kind: &str) -> Option<Value> {
    JSON_LD_REGEX.captures_iter(html).find_map(|caps| {
        let raw = CDATA_REGEX.replace_all(caps.get(1)?.as_str(), "");
        let value: Value = serde_json::from_str(raw.trim()).ok()?;
        (value.get("@type").and_then(Value::as_str) == Some(kind)).then_some(value)
    })
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// Names in a `[{"name": …}]` array (a single object is accepted too).
fn names_of(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| text_of(item, "name"))
            .collect(),
        Some(item @ Value::Object(_)) => text_of(item, "name").into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Plain string array (`genre`); a single string is accepted too.
fn strings_of(value: &Value, key: &str) -> Vec<String> {
    match value.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(text)) if !text.trim().is_empty() => vec![text.trim().to_string()],
        _ => Vec::new(),
    }
}

fn first_capture(regex: &Regex, html: &str) -> Option<String> {
    regex
        .captures(html)
        .and_then(|caps| caps.get(1))
        .map(|m| {
            unescape_html(&TAG_REGEX.replace_all(m.as_str(), ""))
                .trim()
                .to_string()
        })
        .filter(|text| !text.is_empty())
}

/// ISO 8601 duration (`PT2H13M`) → minutes.
fn iso_minutes(duration: &str) -> Option<u32> {
    let rest = duration.strip_prefix("PT")?;
    let (hours, rest) = match rest.split_once('H') {
        Some((hours, rest)) => (hours.parse::<u32>().ok()?, rest),
        None => (0, rest),
    };
    let minutes = match rest.strip_suffix('M') {
        Some(minutes) if !minutes.is_empty() => minutes.parse::<u32>().ok()?,
        _ => 0,
    };
    Some(hours * 60 + minutes).filter(|total| *total > 0)
}

/// Turns a poster variant into the CDN's largest one, 1000×1500 (same file; larger sizes return the
/// same bytes).
fn large_poster(url: &str) -> String {
    CROP_SIZE_REGEX
        .replace(url, "-0-1000-0-1500-crop")
        .into_owned()
}

fn https_image(url: Option<String>) -> Option<String> {
    url.filter(|url| url.starts_with("https://"))
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Film {
    url: String,
    title: String,
    year: Option<String>,
    original_title: Option<String>,
    tagline: Option<String>,
    synopsis: Option<String>,
    poster: Option<String>,
    directors: Vec<String>,
    cast: Vec<String>,
    genres: Vec<String>,
    countries: Vec<String>,
    runtime: Option<u32>,
    /// Letterboxd average (0.5–5).
    rating: Option<f64>,
    rating_count: Option<u64>,
    imdb: Option<String>,
    tmdb: Option<String>,
    trailer: Option<String>,
}

fn parse_film(html: &str, url: &str) -> Result<Film, String> {
    let movie =
        json_ld(html, "Movie").ok_or_else(|| format!("Letterboxd film data not found: {url}"))?;
    let title = text_of(&movie, "name")
        .ok_or_else(|| format!("Letterboxd film title unreadable: {url}"))?;
    let rating = movie.get("aggregateRating");
    let original_title = first_capture(&ORIGINAL_NAME_REGEX, html)
        .filter(|original| !original.eq_ignore_ascii_case(&title));

    Ok(Film {
        url: url.to_string(),
        year: first_capture(&YEAR_REGEX, html),
        original_title,
        tagline: first_capture(&TAGLINE_REGEX, html),
        synopsis: text_of(&movie, "description"),
        poster: https_image(text_of(&movie, "image").map(|url| large_poster(&url))),
        directors: names_of(&movie, "director"),
        cast: names_of(&movie, "actor"),
        genres: strings_of(&movie, "genre"),
        countries: names_of(&movie, "countryOfOrigin"),
        runtime: text_of(&movie, "duration")
            .and_then(|duration| iso_minutes(&duration))
            .or_else(|| first_capture(&RUNTIME_REGEX, html)?.parse().ok()),
        rating: rating
            .and_then(|r| r.get("ratingValue"))
            .and_then(Value::as_f64)
            .filter(|value| (0.5..=5.0).contains(value)),
        rating_count: rating
            .and_then(|r| r.get("ratingCount"))
            .and_then(Value::as_u64)
            .filter(|count| *count > 0),
        imdb: first_capture(&IMDB_REGEX, html)
            .map(|id| format!("https://www.imdb.com/title/{id}/")),
        tmdb: TMDB_REGEX
            .captures(html)
            .map(|caps| format!("https://www.themoviedb.org/{}/{}/", &caps[1], &caps[2])),
        trailer: first_capture(&TRAILER_REGEX, html)
            .map(|id| format!("https://www.youtube.com/watch?v={id}")),
        title,
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Review {
    url: String,
    author: String,
    profile_url: String,
    avatar: Option<String>,
    /// The author's badge (`Patron`, `Pro`, `HQ`); `None` without one.
    badge: Option<String>,
    /// The user's rating (0.5–5); `None` for an unrated entry.
    rating: Option<f64>,
    body: Option<String>,
    spoiler: bool,
    liked: bool,
    rewatch: bool,
    /// Watch day (year, month, day); the publication date if it is not in the diary.
    watched: Option<(u32, u32, u32)>,
    published: Option<(u32, u32, u32)>,
    likes: Option<u64>,
    film_title: String,
    film_year: Option<String>,
    film_url: String,
    poster: Option<String>,
    director: Option<String>,
}

fn parse_date(raw: &str) -> Option<(u32, u32, u32)> {
    let mut parts = raw.get(..10)?.split('-');
    let date = (
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    );
    (1..=12).contains(&date.1).then_some(date)
}

/// Only the reactions in the entry's top strip are read: the rest of the page has other users'
/// reviews (and their hearts).
fn reaction_strip(html: &str) -> &str {
    let Some(start) = html.find("content-reactions-strip") else {
        return "";
    };
    let rest = &html[start..];
    let end = rest.find("view-date").unwrap_or(rest.len().min(8_000));
    &rest[..end]
}

/// Avatar of the entry's owner (the page has other users' avatars too).
fn reviewer_avatar(html: &str, user: &str) -> Option<String> {
    AVATAR_REGEX
        .captures_iter(html)
        .find(|caps| &caps[1] == user)
        // The address is HTML-escaped and 48 pixels; ask for a size that looks sharp on the card.
        .map(|caps| large_avatar(&unescape_html(&caps[2])))
}

/// Author badge in the heading of the entry page (`Patron`, `Pro`, `HQ`).
fn review_badge(html: &str) -> Option<String> {
    REVIEW_HEADER_REGEX
        .find(html)
        .and_then(|header| first_capture(&PROFILE_BADGE_REGEX, header.as_str()))
        .map(|badge| badge.trim().to_string())
        .filter(|badge| !badge.is_empty())
}

fn parse_review(html: &str, target: &Target) -> Option<Review> {
    let Target::Review { user, .. } = target else {
        return None;
    };
    let review = json_ld(html, "Review")?;
    let item = review.get("itemReviewed")?;
    let author = review
        .get("author")
        .and_then(|authors| match authors {
            Value::Array(items) => items.first(),
            other => Some(other),
        })
        .and_then(|author| text_of(author, "name"))
        .unwrap_or_else(|| user.clone());
    let strip = reaction_strip(html);
    let watched = WATCHED_REGEX.captures(html).and_then(|caps| {
        Some((
            caps[1].parse().ok()?,
            caps[2].parse().ok()?,
            caps[3].parse().ok()?,
        ))
    });

    Some(Review {
        url: target.url(),
        author,
        profile_url: format!("{LETTERBOXD}/{user}/"),
        avatar: reviewer_avatar(html, user),
        badge: review_badge(html),
        rating: review
            .get("reviewRating")
            .and_then(|rating| rating.get("ratingValue"))
            .and_then(Value::as_f64)
            .filter(|value| (0.5..=5.0).contains(value)),
        body: text_of(&review, "reviewBody"),
        // Only this entry's meta description: other reviews on the page carry the same warning.
        spoiler: html.contains(r#"og:description" content="This review may contain spoilers"#),
        liked: strip.contains(r#"aria-label="Liked""#),
        rewatch: strip.contains(r#"aria-label="Rewatch"#) || strip.contains("icon-rewatch"),
        watched,
        published: text_of(&review, "datePublished").and_then(|date| parse_date(&date)),
        likes: LIKES_REGEX
            .captures(html)
            .and_then(|caps| caps[1].parse().ok())
            .filter(|count| *count > 0),
        film_title: text_of(item, "name")?,
        film_year: first_capture(&YEAR_REGEX, html),
        film_url: target.film_url()?,
        poster: https_image(text_of(item, "image").map(|url| large_poster(&url))),
        director: names_of(item, "director").into_iter().next(),
    })
}

// Profile parsing

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ProfileStats {
    films: Option<u64>,
    this_year: Option<u64>,
    lists: Option<u64>,
    following: Option<u64>,
    followers: Option<u64>,
}

impl ProfileStats {
    /// Plain-text summary (fallback post text).
    fn line(&self, lang: Lang) -> Option<String> {
        self.render(false, lang)
    }

    /// Card lines: each number is preceded by Letterboxd's icon for that profile tab.
    fn card_line(&self, lang: Lang) -> Option<String> {
        self.render(true, lang)
    }

    /// Two lines: watch counters, then followers/following, so nothing breaks mid-line. The person
    /// icon appears once, at the start of the second line.
    fn render(&self, icons: bool, lang: Lang) -> Option<String> {
        let part = |count: Option<u64>, icon: Option<Emoji>, tr: &str, en: &str| {
            count.map(|count| {
                // English singular: "1 film", "1 follower".
                let en = if count == 1 {
                    en.trim_end_matches('s')
                } else {
                    en
                };
                let label = lang.pick(tr, en);
                let count = format_count(count);
                match icon.filter(|_| icons) {
                    Some(icon) => format!("{} **{count}** {label}", icon.tag()),
                    None => format!("**{count}** {label}"),
                }
            })
        };
        let rows = [
            vec![
                part(self.films, Some(EMOJI_FILMS), "film", "films"),
                part(
                    self.this_year,
                    Some(EMOJI_THIS_YEAR),
                    "bu yıl izlenen",
                    "watched this year",
                ),
                part(self.lists, Some(EMOJI_LISTS), "liste", "lists"),
            ],
            vec![
                part(self.followers, Some(EMOJI_PEOPLE), "takipçi", "followers"),
                part(self.following, None, "takip ediyor", "following"),
            ],
        ];
        let lines: Vec<String> = rows
            .into_iter()
            .map(|row| row.into_iter().flatten().collect::<Vec<_>>().join(" · "))
            .filter(|line| !line.is_empty())
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileLink {
    label: String,
    url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileFilm {
    title: String,
    url: String,
}

#[derive(Debug, Clone, PartialEq)]
struct ProfileActivity {
    title: String,
    url: String,
    rating: Option<f64>,
    liked: bool,
    rewatch: bool,
    review: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Profile {
    url: String,
    user: String,
    name: String,
    badge: Option<String>,
    avatar: Option<String>,
    bio: Option<String>,
    location: Option<String>,
    links: Vec<ProfileLink>,
    stats: ProfileStats,
    favorites: Vec<ProfileFilm>,
    recent: Vec<ProfileActivity>,
}

/// Reads the profile page from HTML. Returns `Err` if the page is not really a profile
/// (404/block/other page); no card is made then.
fn parse_profile(html: &str, target: &Target) -> Result<Profile, String> {
    let Target::Profile { user } = target else {
        return Err(format!(
            "Expected a Letterboxd profile target: {}",
            target.url()
        ));
    };
    let url = target.url();
    if !PROFILE_HEADER_REGEX.is_match(html) {
        return Err(format!("Letterboxd profile data not found: {url}"));
    }

    let h1 = PROFILE_H1_REGEX
        .captures(html)
        .and_then(|caps| caps.get(1))
        .map(|inner| inner.as_str())
        .unwrap_or_default();
    let name = first_capture(&PROFILE_LABEL_REGEX, h1).unwrap_or_else(|| user.clone());
    let badge = first_capture(&PROFILE_BADGE_REGEX, h1);
    let avatar = first_capture(&PROFILE_AVATAR_REGEX, html)
        .or_else(|| first_capture(&OG_IMAGE_REGEX, html))
        .map(|url| large_avatar(&url))
        .filter(|url| url.starts_with("https://"));
    let bio = PROFILE_BIO_REGEX
        .captures(html)
        .and_then(|caps| caps.get(1))
        .map(|inner| html_to_text(inner.as_str()))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());

    let mut stats = ProfileStats::default();
    for caps in PROFILE_STAT_REGEX.captures_iter(html) {
        let Some(value) = parse_stat_count(&caps[1]) else {
            continue;
        };
        match caps[2].trim().to_ascii_lowercase().as_str() {
            "films" => stats.films = Some(value),
            "this year" => stats.this_year = Some(value),
            "lists" => stats.lists = Some(value),
            "following" => stats.following = Some(value),
            "followers" => stats.followers = Some(value),
            _ => {}
        }
    }

    let (location, links) = profile_metadata(html);
    let favorites = profile_favorites(html);
    let recent = profile_recent(html);

    Ok(Profile {
        url,
        user: user.clone(),
        name,
        badge,
        avatar,
        bio,
        location,
        links,
        stats,
        favorites,
        recent,
    })
}

/// Location and external links in the profile header (`profile-metadata`).
fn profile_metadata(html: &str) -> (Option<String>, Vec<ProfileLink>) {
    let mut location = None;
    let mut links = Vec::new();
    for caps in PROFILE_METADATUM_REGEX.captures_iter(html) {
        let whole = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
        // `-has-no-label` carries only an icon; a link without a label is meaningless on the card.
        if whole.contains("-has-no-label") {
            continue;
        }
        let inner = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
        let Some(label) = first_capture(&PROFILE_LABEL_REGEX, inner) else {
            continue;
        };
        let href = PROFILE_HREF_REGEX
            .captures(whole)
            .and_then(|caps| caps.get(1))
            .and_then(|url| safe_external_link(url.as_str()));
        match href {
            Some(url) => {
                if links.len() < MAX_PROFILE_LINKS {
                    links.push(ProfileLink { label, url });
                }
            }
            None => {
                if location.is_none() {
                    location = Some(label);
                }
            }
        }
    }
    (location, links)
}

/// Only external `https` links are accepted; characters that could break a Markdown link target
/// (`(`, `)`, space) are rejected.
fn safe_external_link(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return None;
    }
    let text = url.to_string();
    (!text
        .chars()
        .any(|ch| ch.is_whitespace() || matches!(ch, '(' | ')' | '<' | '>' | '|')))
    .then_some(text)
}

/// Cuts out a section of the profile page by its `id` (favorites, recent activity).
fn profile_section<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let marker = format!("<section id=\"{id}\"");
    let start = html.find(&marker)?;
    let end = html[start..].find("</section>")?;
    Some(&html[start..start + end])
}

/// Converts Letterboxd body HTML to plain text: paragraphs are kept, tags and entities are
/// resolved.
fn html_to_text(raw: &str) -> String {
    let blocks = PROFILE_PARAGRAPH_BREAK_REGEX.replace_all(raw, "\n\n");
    let breaks = PROFILE_BR_REGEX.replace_all(&blocks, "\n");
    let stripped = TAG_REGEX.replace_all(&breaks, "");
    unescape_html(&stripped)
}

/// Converts profile counters such as `2,590`, `16.7K`, `1.2M` to integers (HTML entities are
/// decoded).
fn parse_stat_count(raw: &str) -> Option<u64> {
    super::parse_compact_count(&unescape_html(raw))
}

/// Turns a small avatar variant (48, 80, 110, 220…) into 1000×1000, which looks sharp on the card
/// (same file); asks Gravatar for 256 pixels instead of 48.
fn large_avatar(url: &str) -> String {
    CROP_SIZE_REGEX
        .replace(url, "-0-1000-0-1000-crop")
        .replace("size=48", "size=256")
}

/// Turns a path inside Letterboxd (or an absolute `letterboxd.com` address) into a safe address;
/// other domains are rejected.
fn letterboxd_url(path: &str) -> Option<String> {
    let path = path.trim();
    let url = if path.starts_with("http://") || path.starts_with("https://") {
        url::Url::parse(path).ok()?
    } else {
        url::Url::parse(LETTERBOXD).ok()?.join(path).ok()?
    };
    (url.scheme() == "https" && url.host_str() == Some("letterboxd.com")).then(|| url.to_string())
}

/// Favorite films on the profile (at most four posters).
fn profile_favorites(html: &str) -> Vec<ProfileFilm> {
    let Some(section) = profile_section(html, "favourites") else {
        return Vec::new();
    };
    PROFILE_ITEM_REGEX
        .captures_iter(section)
        .filter_map(|caps| {
            let title = unescape_html(&caps[1]).trim().to_string();
            let url = letterboxd_url(&caps[2])?;
            (!title.is_empty()).then_some(ProfileFilm { title, url })
        })
        .take(MAX_FAVORITES)
        .collect()
}

/// Recent activity on the profile (film, rating, heart, rewatch, review).
fn profile_recent(html: &str) -> Vec<ProfileActivity> {
    let Some(section) = profile_section(html, "recent-activity") else {
        return Vec::new();
    };
    section
        .split("<li class=\"griditem\">")
        .skip(1)
        .filter_map(|chunk| {
            let caps = PROFILE_ITEM_REGEX.captures(chunk)?;
            let title = unescape_html(&caps[1]).trim().to_string();
            let film_url = letterboxd_url(&caps[2])?;
            let url = PROFILE_TARGET_LINK_REGEX
                .captures(chunk)
                .and_then(|caps| letterboxd_url(&caps[1]))
                .unwrap_or_else(|| film_url.clone());
            let rating = PROFILE_RATED_REGEX
                .captures(chunk)
                .and_then(|caps| caps[1].parse::<u32>().ok())
                .filter(|score| (1..=10).contains(score))
                .map(|score| f64::from(score) / 2.0);
            (!title.is_empty()).then_some(ProfileActivity {
                title,
                url,
                rating,
                liked: chunk.contains(r#"class="rating liked""#),
                rewatch: chunk.contains("icon-rewatch"),
                review: chunk.contains("icon-review"),
            })
        })
        .take(MAX_RECENT)
        .collect()
}

// Cards

/// Writes the rating with Letterboxd's green stars, rounded to the nearest half (`★★★★½` → four
/// stars and the `½` emoji).
fn stars(rating: f64) -> String {
    let halves = (rating * 2.0).round().clamp(1.0, 10.0) as usize;
    let mut out = EMOJI_STAR.tag().repeat(halves / 2);
    if halves % 2 == 1 {
        out.push_str(&EMOJI_HALF.tag());
    }
    out
}

/// Letterboxd's fixed genre list is translated for Turkish; an unknown genre stays as is.
fn genre_label(genre: &str, lang: Lang) -> &str {
    if lang == Lang::En {
        return genre;
    }
    match genre {
        "Action" => "Aksiyon",
        "Adventure" => "Macera",
        "Animation" => "Animasyon",
        "Comedy" => "Komedi",
        "Crime" => "Suç",
        "Documentary" => "Belgesel",
        "Drama" => "Dram",
        "Family" => "Aile",
        "Fantasy" => "Fantastik",
        "History" => "Tarih",
        "Horror" => "Korku",
        "Music" => "Müzik",
        "Mystery" => "Gizem",
        "Romance" => "Romantik",
        "Science Fiction" => "Bilim kurgu",
        "Thriller" => "Gerilim",
        "TV Movie" => "TV filmi",
        "War" => "Savaş",
        "Western" => "Western",
        other => other,
    }
}

fn runtime_label(minutes: u32, lang: Lang) -> String {
    let (hour, minute) = lang.pick(("sa", "dk"), ("h", "min"));
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} {minute}"),
        (h, 0) => format!("{h} {hour}"),
        (h, m) => format!("{h} {hour} {m} {minute}"),
    }
}

fn date_label((year, month, day): (u32, u32, u32), lang: Lang) -> String {
    const MONTHS_TR: [&str; 12] = [
        "Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara",
    ];
    const MONTHS_EN: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = lang
        .pick(MONTHS_TR, MONTHS_EN)
        .get(month.saturating_sub(1) as usize)
        .copied()
        .unwrap_or("?");
    format!("{day} {month} {year}")
}

/// Letterboxd's logo for a badge: Patron crown, Pro badge. A badge without a logo (HQ) is not
/// shown.
fn badge_icon(badge: &str) -> Option<String> {
    match badge.to_ascii_lowercase().as_str() {
        "patron" => Some(EMOJI_PATRON.tag()),
        "pro" => Some(EMOJI_PRO.tag()),
        _ => None,
    }
}

/// A day of the current year is written without the year (`13 Nov`), older entries with it (`9 Aug
/// 2019`).
fn short_date_label(date: (u32, u32, u32), lang: Lang) -> String {
    let full = date_label(date, lang);
    if i64::from(date.0) == i64::from(time::OffsetDateTime::now_utc().year()) {
        full.rsplit_once(' ')
            .map_or(full.clone(), |(day_month, _)| day_month.to_string())
    } else {
        full
    }
}

/// Link button, with a Letterboxd icon left of the label if one is given.
fn link_button(label: &str, url: &str, icon: Option<Emoji>) -> Value {
    components::link_button(label, url, icon.map(Emoji::json))
}

fn poster_alt(title: &str, lang: Lang) -> String {
    format!("{title} {}", lang.pick("posteri", "poster"))
}

/// Section with a poster; without one the accessory is a link button.
fn poster_section(
    children: Vec<Value>,
    poster: Option<&str>,
    fallback_url: &str,
    alt: &str,
) -> Value {
    let accessory = match poster {
        Some(url) => thumbnail(url, alt),
        None => link_button("Letterboxd", fallback_url, Some(EMOJI_LOGO)),
    };
    components::section(children, accessory)
}

/// Shortens text while keeping paragraphs; if shortened, a note pointing to Letterboxd is appended.
/// The text is escaped, the note is not, so Discord shows it in italics.
fn bounded(body: &str, limit: usize, lang: Lang) -> String {
    let normalized = body.replace("\r\n", "\n");
    let mut lines: Vec<&str> = Vec::new();
    let mut blank = false;
    for line in normalized.lines().map(str::trim_end) {
        if line.trim().is_empty() {
            if !blank && !lines.is_empty() {
                lines.push("");
            }
            blank = true;
        } else {
            lines.push(line);
            blank = false;
        }
    }
    let text = lines.join("\n").trim().to_string();
    if text.chars().count() > limit {
        format!(
            "{} *({})*",
            escape_markdown(&truncate_chars(&text, limit)),
            lang.pick("devamı Letterboxd'da", "continues on Letterboxd")
        )
    } else {
        escape_markdown(&text)
    }
}

/// Hidden text is only black bars while closed: paragraphs are joined into one short line, so a
/// long text does not become a wall. `true`: the text was shortened.
fn spoiler_body(body: &str) -> (String, bool) {
    let joined = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() > SPOILER_LIMIT {
        (truncate_chars(&joined, SPOILER_LIMIT), true)
    } else {
        (joined, false)
    }
}

/// Note added to the film card for a blocked review.
struct ReviewLink {
    user: String,
    url: String,
}

/// Title, rating, director, cast and genre line of the film card.
fn film_header(film: &Film, lang: Lang) -> String {
    // Order and size: large title (`##`), smaller rating (`###`), then the details (`-#`: original
    // title, director, cast), genre line and tagline; summary and buttons go below the section.
    let mut header = format!("## [{}]({})", escape_markdown(&film.title), film.url);
    if let Some(year) = &film.year {
        header.push_str(&format!(" ({year})"));
    }
    if let Some(rating) = film.rating {
        header.push_str(&format!("\n### {} **{rating:.1}**/5", stars(rating)));
        if let Some(count) = film.rating_count {
            let votes = lang.pick("oy", if count == 1 { "rating" } else { "ratings" });
            header.push_str(&format!(" · {} {votes}", format_count(count)));
        }
    }
    let mut byline: Vec<String> = Vec::new();
    if let Some(original) = &film.original_title {
        byline.push(format!("*{}*", escape_markdown(original)));
    }
    if !film.directors.is_empty() {
        byline.push(format!(
            "{} {}",
            lang.pick("Yönetmen:", "Directed by"),
            escape_markdown(&film.directors.join(", "))
        ));
    }
    if !byline.is_empty() {
        header.push_str(&format!("\n-# {}", byline.join(" · ")));
    }
    // Details stay together: the cast sits right below the director.
    if !film.cast.is_empty() {
        let mut cast = film
            .cast
            .iter()
            .take(MAX_CAST)
            .map(|name| escape_markdown(name))
            .collect::<Vec<_>>()
            .join(", ");
        if film.cast.len() > MAX_CAST {
            cast.push_str(" …");
        }
        header.push_str(&format!("\n-# {}: {cast}", lang.pick("Oyuncular", "Cast")));
    }
    let mut facts: Vec<String> = film
        .genres
        .iter()
        .take(MAX_GENRES)
        .map(|genre| escape_markdown(genre_label(genre, lang)))
        .collect();
    if let Some(runtime) = film.runtime {
        facts.push(runtime_label(runtime, lang));
    }
    if let Some(country) = film.countries.first() {
        facts.push(escape_markdown(country));
    }
    if !facts.is_empty() {
        // The genre line uses the normal text size so it does not get lost among the dimmed
        // details.
        header.push_str(&format!("\n{}", facts.join(" · ")));
    }
    header
}

fn film_card(film: &Film, review: Option<&ReviewLink>, lang: Lang) -> CustomCard {
    let header = film_header(film, lang);
    let mut section_children = vec![text(header)];
    if let Some(tagline) = &film.tagline {
        section_children.push(text(format!("-# *“{}”*", escape_markdown(tagline))));
    }

    let mut components = Vec::new();
    if let Some(review) = review {
        let icon = EMOJI_REVIEW.tag();
        let user = format!("[{}]({})", escape_markdown(&review.user), review.url);
        components.push(text(lang.pick(
            format!("-# {icon} {user} adlı kullanıcının incelemesi · Letterboxd bu sayfayı botlara kapattığı için yalnızca film kartı gösteriliyor"),
            format!("-# {icon} Review by {user} · Letterboxd blocks bots on this page, so only the film card is shown"),
        )));
    }
    components.push(poster_section(
        section_children,
        film.poster.as_deref(),
        &film.url,
        &poster_alt(&film.title, lang),
    ));
    if let Some(synopsis) = &film.synopsis {
        components.extend(expandable(
            bounded(synopsis, SYNOPSIS_LIMIT, lang),
            PREVIEW_CHARS,
            lang,
        ));
    }

    let mut buttons = Vec::new();
    if let Some(review) = review {
        buttons.push(link_button(
            lang.pick("İncelemeyi aç", "Open review"),
            &review.url,
            Some(EMOJI_REVIEW),
        ));
    }
    buttons.push(link_button("Letterboxd", &film.url, Some(EMOJI_LOGO)));
    if let Some(trailer) = &film.trailer {
        buttons.push(link_button(
            lang.pick("Fragman", "Trailer"),
            trailer,
            Some(EMOJI_PLAY),
        ));
    }
    let external: Vec<(&str, &str)> = [("IMDb", &film.imdb), ("TMDB", &film.tmdb)]
        .into_iter()
        .filter_map(|(label, url)| Some((label, url.as_deref()?)))
        .collect();
    // More than three buttons is crowded: external database links go into the "⋯" menu.
    if buttons.len() + external.len() > 3 && external.len() > 1 {
        buttons.push(components::overflow_links(external));
    } else {
        buttons.extend(
            external
                .into_iter()
                .map(|(label, url)| link_button(label, url, None)),
        );
    }
    components.push(separator(true, 1));
    components.push(row(buttons));

    CustomCard {
        embed: None,
        buttons: Vec::new(),
        components,
        accent_color: Some(LETTERBOXD_GREEN),
        video_components: None,
    }
}

/// "reviewed" with a review text, "watched" for a plain entry.
fn review_verb(review: &Review, lang: Lang) -> &'static str {
    if review.body.is_some() {
        lang.pick("inceledi", "reviewed")
    } else {
        lang.pick("izledi", "watched")
    }
}

fn review_card(review: &Review, lang: Lang) -> CustomCard {
    // One section, one image (poster): who did what, film, day + rating. No further detail.
    let verb = review_verb(review, lang);
    let badge = review.badge.as_deref().and_then(badge_icon);
    let who = format!(
        "**[{}]({})**{} {verb}",
        escape_markdown(&review.author),
        review.profile_url,
        badge.map(|icon| format!(" {icon}")).unwrap_or_default()
    );
    let mut film = escape_markdown(&review.film_title);
    if let Some(year) = &review.film_year {
        film.push_str(&format!(" ({year})"));
    }
    let title = format!("### [{film}]({})", review.film_url);
    let mut header = format!("{who}\n{title}");
    if let Some(verdict) = verdict_line(review, lang) {
        header.push_str(&format!("\n{verdict}"));
    }

    let mut components = vec![poster_section(
        vec![text(header)],
        review.poster.as_deref(),
        &review.url,
        &poster_alt(&review.film_title, lang),
    )];
    if review.body.is_some() {
        components.push(separator(true, 1));
    }
    if let Some(body) = review_body(review, REVIEW_LIMIT, lang) {
        components.extend(expandable(body, PREVIEW_CHARS, lang));
    }
    if let Some(likes) = likes_line(review, lang) {
        components.push(text(likes));
    }

    CustomCard {
        embed: None,
        components,
        accent_color: Some(LETTERBOXD_ORANGE),
        video_components: None,
        buttons: vec![review_buttons(review, lang)],
    }
}

/// The entry's day + rating + rewatch + heart line; `None` if it has none of them.
fn verdict_line(review: &Review, lang: Lang) -> Option<String> {
    let mut verdict: Vec<String> = Vec::new();
    // The day links to the entry itself: the card has no other button.
    if let Some(date) = review.watched.or(review.published) {
        verdict.push(format!(
            "**[{}]({})**",
            short_date_label(date, lang),
            review.url
        ));
    }
    if let Some(rating) = review.rating {
        verdict.push(stars(rating));
    }
    if review.rewatch {
        verdict.push(EMOJI_REWATCH.tag());
    }
    if review.liked {
        verdict.push(EMOJI_LIKE.tag());
    }
    (!verdict.is_empty()).then(|| verdict.join(" "))
}

/// Review text: hidden and short with a spoiler, otherwise limited with paragraphs kept.
fn review_body(review: &Review, limit: usize, lang: Lang) -> Option<String> {
    match review.body.as_deref() {
        Some(body) if review.spoiler => {
            let (body, cut) = spoiler_body(body);
            if body.is_empty() {
                None
            } else {
                let mut content = format!(
                    "{} **{}**\n||{}||",
                    EMOJI_SPOILER.tag(),
                    lang.pick("Spoiler içerir", "Contains spoilers"),
                    escape_markdown(&body)
                );
                if cut {
                    content.push_str(&format!(
                        " [{}]({})",
                        lang.pick("Devamını oku", "Read more"),
                        review.url
                    ));
                }
                Some(content)
            }
        }
        Some(body) => {
            let body = bounded(body, limit, lang);
            (!body.is_empty()).then_some(body)
        }
        None => None,
    }
}

/// On Letterboxd the like count sits below the review text.
fn likes_line(review: &Review, lang: Lang) -> Option<String> {
    review.likes.map(|likes| {
        format!(
            "-# {} {} {}",
            EMOJI_LIKES.tag(),
            format_count(likes),
            lang.pick(
                "kişi incelemeyi beğendi",
                if likes == 1 { "like" } else { "likes" }
            )
        )
    })
}

fn review_buttons(review: &Review, lang: Lang) -> Value {
    json!({
        "type": components::ACTION_ROW,
        "components": [
            // A diary entry without a review (watch only) is not labelled as a review.
            link_button(
                if review.body.is_some() {
                    lang.pick("İncelemeyi aç", "Open review")
                } else {
                    lang.pick("Kaydı aç", "Open entry")
                },
                &review.url,
                Some(EMOJI_REVIEW),
            ),
            link_button(lang.pick("Filmi aç", "Open film"), &review.film_url, Some(EMOJI_LOGO)),
        ],
    })
}

/// Classic (v1) embed message of the follow feed: avatar in the author line, poster as a thumbnail
/// on the right in its own (tall) ratio. The square accessory of Components V2 crops posters.
fn review_embed_message(review: &Review, lang: Lang) -> Value {
    let verb = review_verb(review, lang);
    let mut author =
        json!({ "name": format!("{} {verb}", review.author), "url": review.profile_url });
    if let Some(avatar) = &review.avatar {
        author["icon_url"] = json!(avatar);
    }
    // Embed titles also render bold/italics: keep `M*A*S*H` intact.
    let mut title = escape_markdown(&review.film_title);
    if let Some(year) = &review.film_year {
        title.push_str(&format!(" ({year})"));
    }
    let description = [
        verdict_line(review, lang),
        review_body(review, EMBED_REVIEW_LIMIT, lang),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n\n");
    let mut embed = json!({
        "author": author,
        "title": truncate_chars(&title, 256),
        "url": review.film_url,
        "color": LETTERBOXD_ORANGE,
    });
    if !description.is_empty() {
        embed["description"] = json!(description);
    }
    if let Some(poster) = &review.poster {
        embed["thumbnail"] = json!({ "url": poster });
    }
    json!({
        "embeds": [embed],
        // @everyone or a role mention in the review text must not notify anyone.
        "allowed_mentions": { "parse": [] },
    })
}

/// Recent activity line: film link, stars and, if any, heart/rewatch marks.
fn activity_line(activity: &ProfileActivity) -> String {
    // Name first, so the start of the names does not shift with the number of stars.
    let mut line = format!(
        "[{}]({})",
        keep_year(&escape_markdown(&short_title(&activity.title))),
        activity.url
    );
    if let Some(rating) = activity.rating {
        line.push(' ');
        line.push_str(&stars(rating));
    }
    for (flag, icon) in [
        (activity.liked, EMOJI_LIKE),
        (activity.rewatch, EMOJI_REWATCH),
        (activity.review, EMOJI_REVIEW),
    ] {
        if flag {
            line.push(' ');
            line.push_str(&icon.tag());
        }
    }
    line
}

/// `A Long Film Name (1972)` → title with the name shortened and the year kept.
fn short_title(title: &str) -> String {
    let (name, year) = match title.rfind(" (") {
        Some(index) => (&title[..index], &title[index..]),
        None => (title, ""),
    };
    if name.chars().count() <= ACTIVITY_TITLE_LIMIT {
        return title.to_string();
    }
    format!("{}{year}", truncate_chars(name, ACTIVITY_TITLE_LIMIT))
}

/// No-break space between the film name and `(year)`: the year must not wrap onto its own line.
fn keep_year(title: &str) -> String {
    match title.rfind(" (") {
        Some(index) => format!("{}\u{a0}{}", &title[..index], &title[index + 1..]),
        None => title.to_string(),
    }
}

/// Legend for the icons that appear in recent activity; no icons, no line.
fn activity_legend(recent: &[ProfileActivity], lang: Lang) -> Option<String> {
    let parts: Vec<String> = [
        (
            recent.iter().any(|a| a.liked),
            EMOJI_LIKE,
            lang.pick("beğendi", "liked"),
        ),
        (
            recent.iter().any(|a| a.rewatch),
            EMOJI_REWATCH,
            lang.pick("yeniden izledi", "rewatched"),
        ),
        (
            recent.iter().any(|a| a.review),
            EMOJI_REVIEW,
            lang.pick("inceleme yazdı", "reviewed"),
        ),
    ]
    .into_iter()
    .filter(|(shown, ..)| *shown)
    .map(|(_, icon, label)| format!("{} {label}", icon.tag()))
    .collect();
    (!parts.is_empty()).then(|| format!("-# {}", parts.join(" · ")))
}

/// The label of a Twitter/X link is a bare username; make clear where it leads.
fn link_label(link: &ProfileLink) -> String {
    let host = url::Url::parse(&link.url).ok().and_then(|url| {
        url.host_str()
            .map(|host| host.trim_start_matches("www.").to_string())
    });
    match host.as_deref() {
        Some("twitter.com" | "x.com") => format!("X: @{}", link.label.trim_start_matches('@')),
        _ => link.label.clone(),
    }
}

fn profile_subpage(user: &str, page: &str) -> String {
    format!("{LETTERBOXD}/{user}/{page}/")
}

fn profile_card(profile: &Profile, lang: Lang) -> CustomCard {
    let mut header = format!("### [{}]({})", escape_markdown(&profile.name), profile.url);
    let mut byline = format!("@{}", escape_markdown(&profile.user));
    if let Some(badge) = &profile.badge {
        // Patron and Pro badges come with their logos; a badge without one (HQ) is text only.
        let icon = badge_icon(badge)
            .map(|icon| format!("{icon} "))
            .unwrap_or_default();
        byline.push_str(&format!(" · {icon}{}", escape_markdown(badge)));
    }
    header.push_str(&format!("\n-# {byline}"));

    let mut section_children = vec![text(header)];
    if let Some(stats) = profile.stats.card_line(lang) {
        section_children.push(text(stats));
    }
    let mut meta = Vec::new();
    if let Some(location) = &profile.location {
        meta.push(format!("📍 {}", escape_markdown(location)));
    }
    for link in &profile.links {
        meta.push(format!(
            "[{}]({})",
            escape_markdown(&link_label(link)),
            link.url
        ));
    }
    if !meta.is_empty() {
        section_children.push(text(format!("-# {}", meta.join(" · "))));
    }

    // Discord requires a Section accessory: without an avatar, use a profile link button.
    let mut components = vec![poster_section(
        section_children,
        profile.avatar.as_deref(),
        &profile.url,
        &format!("{}{}", profile.name, lang.pick(" avatarı", "'s avatar")),
    )];

    if let Some(bio) = &profile.bio {
        components.extend(expandable(
            bounded(bio, BIO_LIMIT, lang),
            PREVIEW_CHARS,
            lang,
        ));
    }
    if !profile.favorites.is_empty() {
        let favorites = profile
            .favorites
            .iter()
            .map(|film| {
                format!(
                    "[{}]({})",
                    keep_year(&escape_markdown(&film.title)),
                    film.url
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        components.push(text(format!(
            "**{}**\n{favorites}",
            lang.pick("Favori filmler", "Favorite films")
        )));
    }
    if !profile.recent.is_empty() {
        let mut lines = vec![format!(
            "**{}**",
            lang.pick("Son etkinlik", "Recent activity")
        )];
        lines.extend(profile.recent.iter().map(activity_line));
        lines.extend(activity_legend(&profile.recent, lang));
        components.push(text(lines.join("\n")));
    }

    let buttons = vec![
        link_button("Letterboxd", &profile.url, Some(EMOJI_LOGO)),
        link_button(
            lang.pick("Filmler", "Films"),
            &profile_subpage(&profile.user, "films"),
            Some(EMOJI_FILMS),
        ),
        link_button(
            lang.pick("Günlük", "Diary"),
            &profile_subpage(&profile.user, "diary"),
            Some(EMOJI_THIS_YEAR),
        ),
        link_button(
            lang.pick("Listeler", "Lists"),
            &profile_subpage(&profile.user, "lists"),
            Some(EMOJI_LISTS),
        ),
    ];
    components.push(separator(true, 1));
    components.push(row(buttons));

    CustomCard {
        embed: None,
        buttons: Vec::new(),
        components,
        accent_color: Some(LETTERBOXD_BLUE),
        video_components: None,
    }
}

fn profile_post(profile: &Profile, lang: Lang) -> BuiltinPost {
    let mut author = Author::new(profile.name.clone(), "");
    author.avatar.clone_from(&profile.avatar);
    author.profile_url = Some(profile.url.clone());
    let mut post = BuiltinPost::new(Platform::Letterboxd, profile.url.clone(), author);
    post.title = Some(format!("{} (@{})", profile.name, profile.user));
    post.text = profile
        .bio
        .clone()
        .filter(|bio| !bio.is_empty())
        .or_else(|| profile.stats.line(lang))
        .unwrap_or_default();
    post.extra_label = Some("Letterboxd".to_string());
    post.custom_card = Some(profile_card(profile, lang));
    post
}

fn film_post(film: &Film, review: Option<&ReviewLink>, lang: Lang) -> BuiltinPost {
    let url = review.map_or_else(|| film.url.clone(), |review| review.url.clone());
    let mut post = BuiltinPost::new(Platform::Letterboxd, url, Author::new("Letterboxd", ""));
    post.title = Some(match &film.year {
        Some(year) => format!("{} ({year})", film.title),
        None => film.title.clone(),
    });
    post.text = film.synopsis.clone().unwrap_or_default();
    post.extra_label = Some("Letterboxd".to_string());
    post.custom_card = Some(film_card(film, review, lang));
    post
}

fn review_post(review: &Review, lang: Lang) -> BuiltinPost {
    let mut author = Author::new(review.author.clone(), "");
    author.avatar.clone_from(&review.avatar);
    author.profile_url = Some(review.profile_url.clone());
    let mut post = BuiltinPost::new(Platform::Letterboxd, review.url.clone(), author);
    post.title = Some(format!(
        "{} {}",
        review.film_title,
        lang.pick("incelemesi", "review")
    ));
    post.text = review.body.clone().unwrap_or_default();
    post.extra_label = Some("Letterboxd".to_string());
    post.custom_card = Some(review_card(review, lang));
    post
}

// Diary feed (RSS)

/// A diary entry (watch or review) from the user's RSS feed, with its review card.
pub struct DiaryEntry {
    /// Letterboxd entry id; newer entries get larger ids.
    pub id: u64,
    review: Review,
}

impl DiaryEntry {
    /// Classic embed message of the entry. RSS has no avatar and only the default poster; the
    /// avatar and the user's custom poster come from the entry page (only for an entry being sent,
    /// 1-2 extra requests). If the page is unreadable the message goes out without an avatar and
    /// with the RSS poster.
    pub async fn message(&self, client: &reqwest::Client, lang: Lang) -> Value {
        let mut review = self.review.clone();
        if let Some(Target::Review { slug, user, .. }) = Target::from_url(&review.url)
            && let Ok(Page {
                body: Some(html), ..
            }) = get_page(client, &review.url).await
        {
            review.avatar = reviewer_avatar(&html, &user);
            if let Some(poster) = custom_poster(client, &html, &slug).await {
                review.poster = Some(poster);
            }
        }
        review_embed_message(&review, lang)
    }

    #[cfg(test)]
    pub fn stub(id: u64) -> Self {
        Self {
            id,
            review: Review::default(),
        }
    }
}

/// The diary feed could not be read.
#[derive(Debug)]
pub enum DiaryError {
    /// No such account (404).
    NotFound,
    /// Rate limit or Cloudflare block (429, 403, 503): the caller should slow down.
    Throttled,
    Failed(String),
}

/// Diary entries of the `/{user}/rss/` feed; shared lists are skipped. The feed carries every field
/// of the entries, so no extra page is requested.
pub async fn diary(client: &reqwest::Client, user: &str) -> Result<Vec<DiaryEntry>, DiaryError> {
    let url = format!("{LETTERBOXD}/{user}/rss/");
    let page = get_page(client, &url).await.map_err(DiaryError::Failed)?;
    match (page.status, page.body) {
        (_, Some(body)) => Ok(parse_diary(&body)),
        (404, None) => Err(DiaryError::NotFound),
        (403 | 429 | 503, None) => Err(DiaryError::Throttled),
        (status, None) => Err(DiaryError::Failed(format!(
            "Letterboxd feed returned {status}: {url}"
        ))),
    }
}

/// The film of a server query (title and poster of the `/whowatched` card).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilmRef {
    pub slug: String,
    pub title: String,
    pub year: Option<String>,
    pub url: String,
    pub poster: Option<String>,
}

/// Film link (`letterboxd.com/film/…`, an entry link, `boxd.it`) or film name → film. A name
/// resolves to the first Letterboxd search result. `Ok(None)` if not found.
pub async fn find_film(client: &reqwest::Client, query: &str) -> Result<Option<FilmRef>, String> {
    let query = query.trim();
    let slug = match film_link(query) {
        // A link that is not a film (list, other site) is not searched: it would return a random
        // film.
        None if looks_like_link(query) => return Ok(None),
        None => search_film(client, query).await?,
        Some(link) => match Target::from_url(&link) {
            Some(target) => target.slug().map(str::to_string),
            // The only non-canonical link is a `boxd.it` short link: the final address gives the
            // target.
            None => Target::from_url(&get_page(client, &link).await?.url)
                .and_then(|target| target.slug().map(str::to_string)),
        },
    };
    let Some(slug) = slug else {
        return Ok(None);
    };
    let url = film_page_url(&slug);
    let html = found_body(get_page(client, &url).await?)?;
    Ok(html.map(|html| film_ref(&html, slug)))
}

/// Film page → title, year, poster. If the JSON-LD is unreadable the title is `og:title` (or the
/// slug).
fn film_ref(html: &str, slug: String) -> FilmRef {
    let url = film_page_url(&slug);
    match parse_film(html, &url) {
        Ok(film) => FilmRef {
            slug,
            title: film.title,
            year: film.year,
            url,
            poster: film.poster,
        },
        Err(_) => FilmRef {
            title: first_capture(&OG_TITLE_REGEX, html)
                .map_or_else(|| slug.clone(), |title| unescape_html(&title)),
            slug,
            year: None,
            url,
            poster: None,
        },
    }
}

fn looks_like_link(query: &str) -> bool {
    let lower = query.to_ascii_lowercase();
    lower.contains("://")
        || ["letterboxd.com/", "www.letterboxd.com/", "boxd.it/"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
}

/// The Letterboxd link in the input, in the preview parser's canonical form (trailing `/`, `www`,
/// subpage and query string normalized), or `boxd.it`. `None` if it is not a link.
fn film_link(query: &str) -> Option<String> {
    let text = if query.contains("://") {
        query.to_string()
    } else {
        format!("https://{query}")
    };
    parse_message(&text)
        .filter(|post| post.platform == Platform::Letterboxd)
        .map(|post| post.original_url)
}

/// Slug of the first film in the search results.
async fn search_film(client: &reqwest::Client, query: &str) -> Result<Option<String>, String> {
    let mut url =
        url::Url::parse(&format!("{LETTERBOXD}/s/search/films/")).expect("constant address");
    url.path_segments_mut()
        .expect("constant address")
        .pop_if_empty()
        .push(query)
        .push("");
    let html = found_body(get_page(client, url.as_str()).await?)?;
    Ok(html
        .as_deref()
        .and_then(|html| first_capture(&SEARCH_RESULT_REGEX, html)))
}

/// 404 means "none"; other error statuses (block, rate limit) are `Err`, so "not found" is not
/// reported.
fn found_body(page: Page) -> Result<Option<String>, String> {
    match (page.status, page.body) {
        (_, Some(body)) => Ok(Some(body)),
        (404, None) => Ok(None),
        (status, None) => Err(format!("Letterboxd page returned {status}: {}", page.url)),
    }
}

/// An account's record of a film: rating (0.5–5) and heart.
#[derive(Debug, Clone, PartialEq)]
pub struct Viewing {
    pub rating: Option<f64>,
    pub liked: bool,
}

/// `/{user}/film/{slug}/` opens if the account watched the film and returns 404 otherwise. With
/// several entries this page shows the oldest one, so the diary page is read too for the latest
/// rating and heart. If the diary is empty or unreadable, the main page's entry is used; without
/// any entry (only marked as watched) rating and heart stay empty.
pub async fn viewing(
    client: &reqwest::Client,
    user: &str,
    slug: &str,
) -> Result<Option<Viewing>, DiaryError> {
    let url = format!("{LETTERBOXD}/{user}/film/{slug}/");
    let page = get_page(client, &url).await.map_err(DiaryError::Failed)?;
    let html = match (page.status, page.body) {
        (_, Some(html)) => html,
        (404, None) => return Ok(None),
        (403 | 429 | 503, None) => return Err(DiaryError::Throttled),
        (status, None) => {
            return Err(DiaryError::Failed(format!(
                "Letterboxd entry returned {status}: {url}"
            )));
        }
    };
    let latest = match get_page(client, &format!("{url}diary/")).await {
        Ok(Page {
            body: Some(diary), ..
        }) => latest_diary_viewing(&diary),
        // When rate limited, falling back to the old entry would present an old rating as current.
        Ok(Page {
            status: 403 | 429 | 503,
            ..
        }) => return Err(DiaryError::Throttled),
        Ok(Page { status, .. }) => {
            debug!("Letterboxd diary returned {status} ({user}, {slug})");
            None
        }
        Err(error) => {
            debug!("Letterboxd diary unreadable: {error}");
            None
        }
    };
    Ok(Some(
        latest.unwrap_or_else(|| parse_viewing(&html, user, slug)),
    ))
}

/// The film's diary page lists entries newest first. The rating comes from the newest rated entry:
/// an unrated rewatch does not erase it. The heart belongs to an entry and comes from the newest
/// one. `None` without entries.
fn latest_diary_viewing(html: &str) -> Option<Viewing> {
    let rows: Vec<&str> = html
        .split("diary-entry-row")
        .skip(1)
        .map(|row| &row[..row.find("</tr>").unwrap_or(row.len())])
        .collect();
    Some(Viewing {
        liked: rows.first()?.contains("icon-liked"),
        rating: rows.iter().find_map(|row| {
            first_capture(&PROFILE_RATED_REGEX, row)
                .and_then(|halves| halves.parse::<u8>().ok())
                .filter(|halves| (1..=10).contains(halves))
                .map(|halves| f64::from(halves) / 2.0)
        }),
    })
}

fn parse_viewing(html: &str, user: &str, slug: &str) -> Viewing {
    let target = Target::Review {
        user: user.to_string(),
        slug: slug.to_string(),
        entry: None,
    };
    parse_review(html, &target).map_or(
        Viewing {
            rating: None,
            liked: false,
        },
        |review| Viewing {
            rating: review.rating,
            liked: review.liked,
        },
    )
}

/// Components V2 text limit (4000 in total); overflowing lines become "and N more".
const WHO_WATCHED_TEXT_LIMIT: usize = 3_800;

/// `/whowatched` card (interaction response body): title, watcher count and server average beside
/// the poster; below, rated entries from high to low, then unrated ones (ties by name).
pub fn who_watched_card(
    film: &FilmRef,
    mut watched: Vec<(String, Viewing)>,
    total: usize,
    failed: usize,
    lang: Lang,
) -> Value {
    watched.sort_by(|(a_name, a), (b_name, b)| {
        b.rating
            .unwrap_or(0.0)
            .total_cmp(&a.rating.unwrap_or(0.0))
            .then_with(|| a_name.cmp(b_name))
    });
    let mut header = format!("## [{}]({})", escape_markdown(&film.title), film.url);
    if let Some(year) = &film.year {
        header.push_str(&format!(" ({year})"));
    }
    let ratings: Vec<f64> = watched.iter().filter_map(|(_, v)| v.rating).collect();
    if !ratings.is_empty() {
        let average = ratings.iter().sum::<f64>() / ratings.len() as f64;
        let count = ratings.len();
        header.push_str(&format!("\n{} **{average:.1}**/5 ", stars(average)));
        header.push_str(&lang.pick(
            format!("sunucu ortalaması · {count} puan"),
            format!(
                "server average · {count} rating{}",
                if count == 1 { "" } else { "s" }
            ),
        ));
    }

    let mut list = String::new();
    let mut used = header.chars().count();
    for (index, (user, viewing)) in watched.iter().enumerate() {
        // A username has only letters, digits and `_`: no escaping needed in the link text.
        let mut line = format!(
            "{}. [{user}]({LETTERBOXD}/{user}/film/{}/)",
            index + 1,
            film.slug
        );
        if let Some(rating) = viewing.rating {
            line.push(' ');
            line.push_str(&stars(rating));
        }
        if viewing.liked {
            line.push(' ');
            line.push_str(&EMOJI_LIKE.tag());
        }
        if used + line.chars().count() + 40 > WHO_WATCHED_TEXT_LIMIT {
            let rest = watched.len() - index;
            list.push_str(&lang.pick(
                format!("-# … ve {rest} kişi daha\n"),
                format!("-# … and {rest} more\n"),
            ));
            break;
        }
        used += line.chars().count() + 1;
        list.push_str(&line);
        list.push('\n');
    }
    // Footer: how many watched it (and unreadable accounts) on a dimmed line below the list.
    let mut footer = match (watched.len(), lang) {
        (0, Lang::Tr) => format!("Takip edilen {total} hesaptan kimse izlemedi"),
        (count, Lang::Tr) => format!("Takip edilen {total} hesaptan {count} kişi izledi"),
        (count, Lang::En) => format!("{count} of {total} followed accounts watched it"),
    };
    if failed > 0 {
        footer.push_str(&lang.pick(
            format!(" · {failed} hesap şu an okunamadı"),
            format!(" · {failed} could not be read right now"),
        ));
    }
    list.push_str(&format!("-# {footer}"));

    let alt = poster_alt(&film.title, lang);
    json!({
        "flags": COMPONENTS_V2_FLAG,
        "allowed_mentions": { "parse": [] },
        "components": [components::container(
            Some(LETTERBOXD_GREEN),
            vec![
                poster_section(vec![text(header)], film.poster.as_deref(), &film.url, &alt),
                separator(true, 1),
                text(list.trim_end()),
            ],
        )],
    })
}

fn parse_diary(xml: &str) -> Vec<DiaryEntry> {
    RSS_ITEM_REGEX
        .captures_iter(xml)
        .filter_map(|caps| diary_entry(&caps[1]))
        .collect()
}

/// First `<name ...>value</name>` value in an RSS item (trimmed, XML-escaped).
fn rss_tag<'a>(item: &'a str, name: &str) -> Option<&'a str> {
    let rest = &item[item.find(&format!("<{name}"))?..];
    let start = rest.find('>')? + 1;
    let end = rest.find(&format!("</{name}>"))?;
    Some(rest.get(start..end)?.trim())
}

fn diary_entry(item: &str) -> Option<DiaryEntry> {
    let (kind, id) = rss_tag(item, "guid")?
        .strip_prefix("letterboxd-")?
        .split_once('-')?;
    let reviewed = match kind {
        "review" => true,
        "watch" => false,
        _ => return None,
    };
    let target = Target::from_url(&unescape_html(rss_tag(item, "link")?))?;
    let Target::Review { user, .. } = &target else {
        return None;
    };
    let description = rss_tag(item, "description")
        .unwrap_or_default()
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("]]>");
    let spoiler_note = "This review may contain spoilers.";
    let body = reviewed
        .then(|| {
            html_to_text(description)
                .replacen(spoiler_note, "", 1)
                .trim()
                .to_string()
        })
        .filter(|body| !body.is_empty());
    let flag = |name| rss_tag(item, name) == Some("Yes");

    let review = Review {
        url: target.url(),
        author: rss_tag(item, "dc:creator")
            .map(unescape_html)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| user.clone()),
        profile_url: format!("{LETTERBOXD}/{user}/"),
        rating: rss_tag(item, "letterboxd:memberRating")
            .and_then(|rating| rating.parse().ok())
            .filter(|rating| (0.5..=5.0).contains(rating)),
        body,
        spoiler: reviewed && description.contains(spoiler_note),
        liked: flag("letterboxd:memberLike"),
        rewatch: flag("letterboxd:rewatch"),
        watched: rss_tag(item, "letterboxd:watchedDate").and_then(parse_date),
        film_title: unescape_html(rss_tag(item, "letterboxd:filmTitle")?),
        film_year: rss_tag(item, "letterboxd:filmYear").map(str::to_string),
        film_url: target.film_url()?,
        poster: https_image(
            first_capture(&RSS_IMAGE_REGEX, description).map(|url| large_poster(&url)),
        ),
        ..Review::default()
    };
    Some(DiaryEntry {
        id: id.parse().ok()?,
        review,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shortened from a live film page (JSON-LD + title fields).
    const FILM_HTML: &str = r#"<html><head>
        <meta property="og:title" content="Parasite (2019)">
        <script type="application/ld+json">
        /* <![CDATA[ */
        {"image":"https://a.ltrbxd.com/resized/film-poster/4/2/6/4/0/6/426406-parasite-0-600-0-900-crop.jpg?v=8f5653f710","@type":"Movie","director":[{"@type":"Person","name":"Bong Joon Ho"}],"description":"All unemployed, Ki-taek's family takes peculiar interest in the wealthy and glamorous Parks.","url":"https://letterboxd.com/film/parasite-2019/","duration":"PT2H13M","actor":[{"name":"Song Kang-ho"},{"name":"Lee Sun-kyun"},{"name":"Cho Yeo-jeong"},{"name":"Choi Woo-shik"},{"name":"Park So-dam"},{"name":"Lee Jung-eun"}],"name":"Parasite","genre":["Thriller","Comedy","Drama"],"countryOfOrigin":[{"@type":"Country","name":"South Korea"}],"aggregateRating":{"bestRating":5,"reviewCount":803421,"@type":"AggregateRating","ratingValue":4.51,"ratingCount":5965596,"worstRating":0.5}}
        /* ]]> */
        </script></head><body>
        <div class="topline"><h1 class="headline-1 primaryname">Parasite</h1><span class="releasedate"><a href="/films/year/2019/">2019</a></span></div>
        <h2 class="originalname" lang="ko"><em class="quoted-creative-work-title">기생충</em></h2>
        <h4 class="tagline">Act like you own the place.</h4>
        <p class="text-link text-footer"> 133&nbsp;mins &nbsp; More at
        <a href="http://www.imdb.com/title/tt6751668/maindetails" class="micro-button track-event" data-track-action="IMDb">IMDb</a>
        <a href="https://www.themoviedb.org/movie/496243/" class="micro-button track-event" data-track-action="TMDB">TMDB</a></p>
        <p class="trailer-link js-watch-panel-trailer"><a class="play js-video-zoom" href="//www.youtube-nocookie.com/embed/PhPROyE0OaM?rel=0&amp;wmode=transparent">Trailer</a></p>
        </body></html>"#;

    /// Shortened from a live review page (spoiler warning, likes).
    const REVIEW_HTML: &str = r##"<html><head>
        <meta property="og:description" content="This review may contain spoilers. Visit the page to bypass this warning and read the review.">
        <script type="application/ld+json">
        /* <![CDATA[ */
        {"datePublished":"2019-08-10","@type":"Review","author":[{"@type":"Person","name":"hollie amanda","sameAs":"https://letterboxd.com/hollieamanda/"}],"reviewBody":"call me by your name’s peach walked\r\n\r\nso parasite’s peach could run","itemReviewed":{"image":"https://a.ltrbxd.com/resized/film-poster/4/2/6/4/0/6/426406-parasite-0-230-0-345-crop.jpg?v=8f5653f710","@type":"Movie","director":[{"@type":"Person","name":"Bong Joon Ho"}],"name":"Parasite","sameAs":"https://letterboxd.com/film/parasite-2019/"},"@context":"https://schema.org","reviewRating":{"bestRating":5,"@type":"Rating","ratingValue":4.5,"worstRating":0.5},"url":"https://letterboxd.com/hollieamanda/film/parasite-2019/"}
        /* ]]> */
        </script></head><body>
        <div class="person-summary -inline"><h1 class="title-4"><small class="context">Review by</small><a href="/hollieamanda/" class="name"> <span>hollie amanda</span> </a><span class="badge -patron ">Patron</span></h1></div>
        <a class="avatar -a24" href="/hollieamanda/" > <img src="https://a.ltrbxd.com/resized/avatar/upload/1/8/3/shard/avtr-0-48-0-48-crop.jpg?v=6791db69be" alt="hollie amanda"/></a>
        <div class="topline"><h2 class="primaryname prettify"><a href="/film/parasite-2019/">Parasite</a></h2><span class="releasedate"><a href="/films/year/2019/">2019</a></span></div>
        <div class="content-reactions-strip -viewing -single"><span class="inline-rating"><svg aria-label="★★★★½"></svg></span>
        <span class="inline-symbol"><svg class="glyph inline-liked -like" aria-label="Liked"><title>Liked</title></svg></span></div>
        <div><p class="view-date"> Watched <a href="/hollieamanda/diary/for/2019/08/09/">09</a> <a href="/hollieamanda/diary/for/2019/08/">Aug</a></p></div>
        <div class="js-spoiler-container"><p>This review may contain spoilers. <a href="#">I can handle the truth.</a></p></div>
        <p class="like-link-target react-component review-like" data-component-class="LikeComponent" data-format="count" data-count="43627" data-owner="hollieamanda"></p>
        <a class="avatar -a40" href="/baskasi/" > <img src="https://a.ltrbxd.com/resized/avatar/upload/9/shard/avtr-0-80-0-80-crop.jpg?v=1"/></a>
        <svg aria-label="Liked"></svg>
        </body></html>"##;

    /// Shortened from a live profile page (badge, bio, statistics, favorites, activity).
    const PROFILE_HTML: &str = r#"<html><head>
        <meta property="og:image" content="https://a.ltrbxd.com/resized/avatar/upload/1/8/3/2/2/6/shard/avtr-0-1000-0-1000-crop.jpg?v=6791db69be">
        </head><body>
        <div class="profile-header js-profile-header -is-not-mini-nav" data-person="hollieamanda">
            <div class="profile-summary js-profile-summary -pending">
                <div class="profile-avatar">
                    <span class="avatar -a110 -large" > <img src="https://a.ltrbxd.com/resized/avatar/upload/1/8/3/2/2/6/shard/avtr-0-220-0-220-crop.jpg?v=6791db69be" alt="hollie amanda" width="110" height="110" /> </span>
                </div>
                <div class="profile-name-and-actions js-profile-name-and-actions">
                    <h1 class="person-display-name js-display-name">
                        <span class="displayname tooltip" title="hollieamanda"><span class="label">hollie amanda</span></span><span class="_inline-tail tail">&nbsp;<span class="badge -patron ">Patron</span></span>
                    </h1>
                </div>
            </div>
            <div class="profile-info js-profile-info">
                <div class="profile-stats js-profile-stats">
                    <h4 class="profile-statistic statistic"><a href="/hollieamanda/films/" class="thousands"><span class="value">2,590</span><span class="definition title-all-caps -small">Films</span></a></h4>
                    <h4 class="profile-statistic statistic"><a href="/hollieamanda/diary/for/2026/"><span class="value">64</span><span class="definition title-all-caps -small">This year</span></a></h4>
                    <h4 class="profile-statistic statistic"><a href="/hollieamanda/lists/"><span class="value">14</span><span class="definition title-all-caps -small">Lists</span></a></h4>
                    <h4 class="profile-statistic statistic"><a href="/hollieamanda/following/"><span class="value">396</span><span class="definition title-all-caps -small">Following</span></a></h4>
                    <h4 class="profile-statistic statistic"><a href="/hollieamanda/followers/" class="thousands"><span class="value">16,700</span><span class="definition title-all-caps -small">Followers</span></a></h4>
                </div>
                <div class="bio js-bio">
                    <div class="js-collapsible-text body-text -small -reset js-bio-content" data-full-text-url="/s/full-text/person:183226/">
                        <p>i watch movie, i have an epiphany, i forget about it the next day. that&#039;s just who i am</p>
                    </div>
                </div>
                <div class="profile-metadata js-profile-metadata">
                    <div class="metadatum -has-label"><svg role="presentation" width="8" height="16"><path d="M4 2"/></svg><span class="label">halifax, ns</span></div>
                    <a class="metadatum -has-label" href="https://instagram.com/hollie.amanda" rel="me nofollow noopener noreferrer" target="_blank"><svg role="presentation" width="14" height="16"><path d="M8 7"/></svg><span class="label">instagram.com</span></a>
                </div>
            </div>
        </div>
        <div class="cols-2"><div class="col-16">
        <section id="favourites" class="section"><h2 class="section-heading">Favorite films</h2><div class="poster-grid"><ul class="grid -p150">
            <li class="griditem"><div class="favourite-production-poster-container"><div class="react-component" data-item-name="Her (2013)" data-item-slug="her" data-item-link="/film/her/" data-item-full-display-name="Her (2013)"></div></div></li>
            <li class="griditem"><div class="favourite-production-poster-container"><div class="react-component" data-item-name="Harold and Maude (1971)" data-item-slug="harold-and-maude" data-item-link="/film/harold-and-maude/"></div></div></li>
            <li class="griditem"><div class="favourite-production-poster-container"><div class="react-component" data-item-name="Twin Peaks: Fire Walk with Me (1992)" data-item-slug="twin-peaks-fire-walk-with-me" data-item-link="/film/twin-peaks-fire-walk-with-me/"></div></div></li>
            <li class="griditem"><div class="favourite-production-poster-container"><div class="react-component" data-item-name="Suspiria (1977)" data-item-slug="suspiria" data-item-link="/film/suspiria/"></div></div></li>
        </ul></div></section>
        <section id="recent-activity" class="section -tinyicons"><h2 class="section-heading"><a href="/hollieamanda/activity/">Recent activity</a></h2><div class="poster-grid"><ul class="grid -p150">
            <li class="griditem"><div class="viewing-poster-container" data-owner="hollieamanda"><div class="react-component" data-item-name="Over the Garden Wall (2014)" data-item-slug="over-the-garden-wall-2014" data-item-link="/film/over-the-garden-wall-2014/" data-target-link="/hollieamanda/film/over-the-garden-wall-2014/"></div><p class="poster-viewingdata"><span class="rating rated-8"> ★★★★ </span><span class="rating liked"> </span></p></div></li>
            <li class="griditem"><div class="viewing-poster-container" data-owner="hollieamanda"><div class="react-component" data-item-name="The Devils (1971)" data-item-slug="the-devils" data-item-link="/film/the-devils/" data-target-link="/hollieamanda/film/the-devils/1/"></div><p class="poster-viewingdata"><span class="rating rated-8"> ★★★★ </span><span class="rating liked"> </span><span class="has-icon icon-rewatch rewatch-small icon-16"></span></p></div></li>
            <li class="griditem"><div class="viewing-poster-container" data-owner="hollieamanda"><div class="react-component" data-item-name="You Can See Everything (2026)" data-item-slug="you-can-see-everything" data-item-link="/film/you-can-see-everything/" data-target-link="/hollieamanda/film/you-can-see-everything/"></div><p class="poster-viewingdata"><span class="rating rated-9"> ★★★★½ </span><a href="/hollieamanda/film/you-can-see-everything/" class="has-icon icon-review review-small icon-16 tooltip" title="Review"></a></p></div></li>
        </ul></div></section>
        </div></div>
        </body></html>"#;

    /// Minimal profile without bio, statistics, favorites or activity.
    const MINIMAL_PROFILE_HTML: &str = r#"<html><head></head><body>
        <div class="profile-header js-profile-header" data-person="newmember">
            <h1 class="person-display-name js-display-name"><span class="displayname tooltip" title="newmember"><span class="label">New Member</span></span></h1>
        </div>
        </body></html>"#;

    fn review_target() -> Target {
        Target::Review {
            user: "hollieamanda".into(),
            slug: "parasite-2019".into(),
            entry: None,
        }
    }

    fn profile_target() -> Target {
        Target::Profile {
            user: "hollieamanda".into(),
        }
    }

    fn contents(card: &CustomCard) -> String {
        fn walk(value: &Value, out: &mut String) {
            match value {
                Value::Object(map) => {
                    if let Some(content) = map.get("content").and_then(Value::as_str) {
                        out.push_str(content);
                        out.push('\n');
                    }
                    map.values().for_each(|child| walk(child, out));
                }
                Value::Array(items) => items.iter().for_each(|child| walk(child, out)),
                _ => {}
            }
        }
        let mut out = String::new();
        card.components
            .iter()
            .for_each(|component| walk(component, &mut out));
        readable(&out)
    }

    /// Turns emoji tags into readable marks so tests can check the layout as `★★★★½ ♥` (the tags
    /// themselves are covered by `icons_are_bot_emojis`).
    fn readable(text: &str) -> String {
        [
            (EMOJI_LOGO, "LB"),
            (EMOJI_STAR, "★"),
            (EMOJI_HALF, "½"),
            (EMOJI_LIKE, "♥"),
            (EMOJI_REWATCH, "🔁"),
            (EMOJI_REVIEW, "📝"),
            (EMOJI_SPOILER, "⚠️"),
            (EMOJI_LIKES, "♡"),
            (EMOJI_PLAY, "▶"),
            (EMOJI_FILMS, "🎞"),
            (EMOJI_THIS_YEAR, "📅"),
            (EMOJI_LISTS, "▦"),
            (EMOJI_PEOPLE, "👤"),
            (EMOJI_PATRON, "👑"),
            (EMOJI_PRO, "PRO"),
        ]
        .iter()
        .fold(text.to_string(), |acc, (emoji, mark)| {
            acc.replace(&emoji.tag(), mark)
        })
    }

    /// Icon names of the buttons in the row and of the "⋯" menu items, in display order (empty
    /// without an icon).
    fn row_items(card: &CustomCard) -> Vec<Value> {
        card.components
            .iter()
            .chain(&card.buttons)
            .filter(|component| component["type"] == components::ACTION_ROW)
            .flat_map(|row| row["components"].as_array().cloned().unwrap_or_default())
            .flat_map(|item| match item["type"].as_u64() {
                Some(components::OVERFLOW_MENU) => item["groups"][0]["components"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
                _ => vec![item],
            })
            .collect()
    }

    fn button_icons(card: &CustomCard) -> Vec<String> {
        row_items(card)
            .into_iter()
            .map(|button| {
                button["emoji"]["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect()
    }

    fn buttons(card: &CustomCard) -> Vec<(String, String)> {
        row_items(card)
            .into_iter()
            .map(|button| {
                (
                    button["label"].as_str().unwrap_or_default().to_string(),
                    button["url"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn targets_are_read_from_canonical_urls() {
        assert_eq!(
            Target::from_url("https://letterboxd.com/film/parasite-2019/"),
            Some(Target::Film {
                slug: "parasite-2019".into()
            })
        );
        let rewatch =
            Target::from_url("https://letterboxd.com/someone_1/film/heat-1995/2/").unwrap();
        assert_eq!(
            rewatch,
            Target::Review {
                user: "someone_1".into(),
                slug: "heat-1995".into(),
                entry: Some(2)
            }
        );
        assert_eq!(
            rewatch.url(),
            "https://letterboxd.com/someone_1/film/heat-1995/2/"
        );
        assert_eq!(
            rewatch.film_url().as_deref(),
            Some("https://letterboxd.com/film/heat-1995/")
        );
        assert_eq!(
            Target::from_url("https://letterboxd.com/hollieamanda/"),
            Some(Target::Profile {
                user: "hollieamanda".into()
            })
        );
        assert_eq!(
            Target::from_url("https://letterboxd.com/hollieamanda/?utm_source=profile"),
            Some(Target::Profile {
                user: "hollieamanda".into()
            })
        );
        assert_eq!(
            Target::from_url("https://letterboxd.com/hollieamanda/")
                .unwrap()
                .url(),
            "https://letterboxd.com/hollieamanda/"
        );
        assert!(
            Target::from_url("https://letterboxd.com/hollieamanda/")
                .unwrap()
                .film_url()
                .is_none()
        );
        assert_eq!(
            Target::from_url("https://letterboxd.com/hollieamanda/films/"),
            None
        );
        assert_eq!(Target::from_url("https://letterboxd.com/films/"), None);
        assert_eq!(Target::from_url("https://letterboxd.com/about/"), None);
        assert_eq!(Target::from_url("https://boxd.it/2bg8"), None);
        assert_eq!(Target::from_url("https://evil.test/film/x/"), None);
    }

    #[test]
    fn profile_page_is_parsed() {
        let profile = parse_profile(PROFILE_HTML, &profile_target()).unwrap();
        assert_eq!(profile.user, "hollieamanda");
        assert_eq!(profile.name, "hollie amanda");
        assert_eq!(profile.badge.as_deref(), Some("Patron"));
        assert_eq!(profile.url, "https://letterboxd.com/hollieamanda/");
        assert!(
            profile
                .avatar
                .as_deref()
                .unwrap()
                .contains("-0-1000-0-1000-crop")
        );
        assert_eq!(
            profile.bio.as_deref(),
            Some(
                "i watch movie, i have an epiphany, i forget about it the next day. that's just who i am"
            )
        );
        assert_eq!(profile.location.as_deref(), Some("halifax, ns"));
        assert_eq!(
            profile.links,
            vec![ProfileLink {
                label: "instagram.com".into(),
                url: "https://instagram.com/hollie.amanda".into()
            }]
        );
        assert_eq!(
            profile.stats,
            ProfileStats {
                films: Some(2_590),
                this_year: Some(64),
                lists: Some(14),
                following: Some(396),
                followers: Some(16_700),
            }
        );
        assert_eq!(
            profile.stats.line(Lang::Tr).as_deref(),
            Some(
                "**2.6K** film · **64** bu yıl izlenen · **14** liste\n**16.7K** takipçi · **396** takip ediyor"
            )
        );
        assert_eq!(profile.favorites.len(), 4);
        assert_eq!(profile.favorites[0].title, "Her (2013)");
        assert_eq!(profile.favorites[0].url, "https://letterboxd.com/film/her/");
        assert_eq!(profile.recent.len(), 3);
        assert_eq!(profile.recent[0].rating, Some(4.0));
        assert!(profile.recent[0].liked);
        assert_eq!(
            profile.recent[0].url,
            "https://letterboxd.com/hollieamanda/film/over-the-garden-wall-2014/"
        );
        assert!(profile.recent[1].rewatch);
        assert_eq!(
            profile.recent[1].url,
            "https://letterboxd.com/hollieamanda/film/the-devils/1/"
        );
        assert!(profile.recent[2].review);
        assert_eq!(profile.recent[2].rating, Some(4.5));
        assert!(parse_profile("<html></html>", &profile_target()).is_err());
    }

    #[test]
    fn profile_card_shows_stats_bio_favourites_and_activity() {
        let profile = parse_profile(PROFILE_HTML, &profile_target()).unwrap();
        let card = profile_card(&profile, Lang::Tr);
        assert_eq!(card.accent_color, Some(LETTERBOXD_BLUE));
        assert!(card.components.iter().any(|c| {
            c["type"] == components::TEXT_DISPLAY
                && c["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("**Son etkinlik**\n"))
        }));
        assert_eq!(card.components[0]["type"], components::SECTION);
        assert_eq!(
            card.components[0]["accessory"]["type"],
            components::THUMBNAIL
        );
        let text = contents(&card);
        assert!(
            text.contains("### [hollie amanda](https://letterboxd.com/hollieamanda/)"),
            "{text}"
        );
        assert!(text.contains("-# @hollieamanda · 👑 Patron"), "{text}");
        assert!(
            text.contains(
                "🎞 **2.6K** film · 📅 **64** bu yıl izlenen · ▦ **14** liste\n👤 **16.7K** takipçi · **396** takip ediyor"
            ),
            "{text}"
        );
        assert!(text.contains("📍 halifax, ns"), "{text}");
        assert!(
            text.contains("[instagram.com](https://instagram.com/hollie.amanda)"),
            "{text}"
        );
        assert!(
            text.contains(
                "**Favori filmler**\n[Her\u{a0}(2013)](https://letterboxd.com/film/her/)"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[Over the Garden Wall\u{a0}(2014)](https://letterboxd.com/hollieamanda/film/over-the-garden-wall-2014/) ★★★★ ♥"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[The Devils\u{a0}(1971)](https://letterboxd.com/hollieamanda/film/the-devils/1/) ★★★★ ♥ 🔁"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[You Can See Everything\u{a0}(2026)](https://letterboxd.com/hollieamanda/film/you-can-see-everything/) ★★★★½ 📝"
            ),
            "{text}"
        );
        let labels: Vec<String> = buttons(&card).into_iter().map(|(label, _)| label).collect();
        assert_eq!(labels, vec!["Letterboxd", "Filmler", "Günlük", "Listeler"]);
        assert_eq!(
            button_icons(&card),
            vec!["letterboxd", "lb_films", "lb_thisyear", "lb_lists"]
        );
        let urls: Vec<String> = buttons(&card).into_iter().map(|(_, url)| url).collect();
        assert_eq!(
            urls,
            vec![
                "https://letterboxd.com/hollieamanda/",
                "https://letterboxd.com/hollieamanda/films/",
                "https://letterboxd.com/hollieamanda/diary/",
                "https://letterboxd.com/hollieamanda/lists/",
            ]
        );
    }

    #[test]
    fn minimal_profile_still_renders_a_base_card() {
        let target = Target::Profile {
            user: "newmember".into(),
        };
        let profile = parse_profile(MINIMAL_PROFILE_HTML, &target).unwrap();
        assert_eq!(profile.name, "New Member");
        assert!(profile.badge.is_none());
        assert!(profile.bio.is_none());
        assert!(profile.stats.line(Lang::Tr).is_none());
        assert!(profile.favorites.is_empty());
        assert!(profile.recent.is_empty());
        let card = profile_card(&profile, Lang::Tr);
        assert!(
            contents(&card).contains("### [New Member](https://letterboxd.com/newmember/)"),
            "{}",
            contents(&card)
        );
        assert!(!contents(&card).contains("Favori"));
        // Discord rejects a message whose Section has no accessory: without an avatar, a link
        // button.
        let accessory = &card.components[0]["accessory"];
        assert_eq!(
            accessory["type"],
            components::BUTTON,
            "without an avatar the accessory must be a button"
        );
        assert_eq!(accessory["url"], "https://letterboxd.com/newmember/");
    }

    #[test]
    fn profile_requests_carry_the_cloudflare_safe_user_agent() {
        assert!(
            LETTERBOXD_USER_AGENT.starts_with("Mozilla/5.0 (compatible; Discordbot/2.0;"),
            "{}",
            *LETTERBOXD_USER_AGENT
        );
        assert!(
            LETTERBOXD_USER_AGENT.ends_with(USER_AGENT),
            "the bot identity must stay at the end of the User-Agent: {}",
            *LETTERBOXD_USER_AGENT
        );
    }

    #[test]
    fn profile_counts_accept_letterboxd_suffixes() {
        assert_eq!(parse_stat_count("2,590"), Some(2_590));
        assert_eq!(parse_stat_count("16.7K"), Some(16_700));
        assert_eq!(parse_stat_count("1.2M"), Some(1_200_000));
        assert_eq!(parse_stat_count("0"), Some(0));
        assert_eq!(parse_stat_count("bilinmeyen"), None);
    }

    #[test]
    fn untrusted_profile_text_cannot_break_out_of_the_card_markdown() {
        let mut profile = parse_profile(PROFILE_HTML, &profile_target()).unwrap();
        profile.name = "Bad](https://evil.test)".into();
        profile.bio = Some("bio ](https://evil.test) | after".into());
        profile.favorites[0].title = "Film](https://evil.test)".into();
        let text = contents(&profile_card(&profile, Lang::Tr));
        assert!(!text.contains("[Bad](https://evil.test)"), "{text}");
        assert!(!text.contains("[Film](https://evil.test)"), "{text}");
        assert!(!text.contains("bio ](https://evil.test)"), "{text}");
    }

    #[test]
    fn film_page_is_parsed() {
        let film = parse_film(FILM_HTML, "https://letterboxd.com/film/parasite-2019/").unwrap();
        assert_eq!(film.title, "Parasite");
        assert_eq!(film.year.as_deref(), Some("2019"));
        assert_eq!(film.original_title.as_deref(), Some("기생충"));
        assert_eq!(film.tagline.as_deref(), Some("Act like you own the place."));
        assert_eq!(film.directors, vec!["Bong Joon Ho"]);
        assert_eq!(film.cast.len(), 6);
        assert_eq!(film.genres, vec!["Thriller", "Comedy", "Drama"]);
        assert_eq!(film.countries, vec!["South Korea"]);
        assert_eq!(film.runtime, Some(133));
        assert_eq!(film.rating, Some(4.51));
        assert_eq!(film.rating_count, Some(5_965_596));
        assert_eq!(
            film.imdb.as_deref(),
            Some("https://www.imdb.com/title/tt6751668/")
        );
        assert_eq!(
            film.tmdb.as_deref(),
            Some("https://www.themoviedb.org/movie/496243/")
        );
        assert_eq!(
            film.trailer.as_deref(),
            Some("https://www.youtube.com/watch?v=PhPROyE0OaM")
        );
        assert!(
            film.poster
                .as_deref()
                .unwrap()
                .contains("-0-1000-0-1500-crop")
        );
        assert!(parse_film("<html></html>", "https://letterboxd.com/film/x/").is_err());
    }

    #[test]
    fn film_card_shows_rating_poster_synopsis_and_links() {
        let film = parse_film(FILM_HTML, "https://letterboxd.com/film/parasite-2019/").unwrap();
        let card = film_card(&film, None, Lang::Tr);
        assert_eq!(card.accent_color, Some(LETTERBOXD_GREEN));
        assert_eq!(card.components[0]["type"], components::SECTION);
        assert_eq!(
            card.components[0]["accessory"]["type"],
            components::THUMBNAIL
        );
        let text = contents(&card);
        assert!(
            text.contains("## [Parasite](https://letterboxd.com/film/parasite-2019/) (2019)")
                || text.contains("### Parasite (2019)"),
            "{text}"
        );
        assert!(text.contains("*기생충* · Yönetmen: Bong Joon Ho"), "{text}");
        assert!(text.contains("### ★★★★½ **4.5**/5 · 6M oy"), "{text}");
        assert!(text.contains("Act like you own the place."), "{text}");
        assert!(
            text.contains("\nGerilim · Komedi · Dram · 2 sa 13 dk · South Korea"),
            "{text}"
        );
        assert!(
            text.contains(
                "Yönetmen: Bong Joon Ho\n-# Oyuncular: Song Kang-ho, Lee Sun-kyun, Cho Yeo-jeong …"
            ),
            "{text}"
        );
        let labels: Vec<String> = buttons(&card).into_iter().map(|(label, _)| label).collect();
        assert_eq!(labels, vec!["Letterboxd", "Fragman", "IMDb", "TMDB"]);
        let row = card.components.last().unwrap();
        assert_eq!(
            row["components"][2]["type"],
            components::OVERFLOW_MENU,
            "IMDb and TMDB go into the ⋯ menu instead of a fourth button"
        );
        // The Letterboxd sprite has no IMDb and TMDB logos: text only.
        assert_eq!(button_icons(&card), vec!["letterboxd", "lb_play", "", ""]);
    }

    fn batman() -> FilmRef {
        FilmRef {
            slug: "the-batman".into(),
            title: "The Batman".into(),
            year: Some("2022".into()),
            url: "https://letterboxd.com/film/the-batman/".into(),
            poster: Some("https://a.ltrbxd.com/poster.jpg".into()),
        }
    }

    #[test]
    fn who_watched_card_links_users_and_orders_by_rating() {
        let seen = |rating, liked| Viewing { rating, liked };
        let card = who_watched_card(
            &batman(),
            vec![
                ("cem".into(), seen(None, false)),
                ("ana_b".into(), seen(Some(3.0), false)),
                ("bob".into(), seen(Some(4.5), true)),
            ],
            5,
            1,
            Lang::Tr,
        );
        assert_eq!(card["flags"], COMPONENTS_V2_FLAG);
        assert_eq!(card["allowed_mentions"]["parse"], json!([]));
        let container = &card["components"][0];
        assert_eq!(container["accent_color"], LETTERBOXD_GREEN);
        let section = &container["components"][0];
        assert_eq!(
            section["accessory"]["media"]["url"],
            "https://a.ltrbxd.com/poster.jpg"
        );
        let header = section["components"][0]["content"].as_str().unwrap();
        let star = EMOJI_STAR.tag();
        assert_eq!(
            header,
            format!(
                "## [The Batman](https://letterboxd.com/film/the-batman/) (2022)\n\
                 {} **3.8**/5 sunucu ortalaması · 2 puan",
                star.repeat(4)
            )
        );
        let list = container["components"][2]["content"].as_str().unwrap();
        assert_eq!(
            list,
            format!(
                "1. [bob](https://letterboxd.com/bob/film/the-batman/) {}{} {}\n\
                 2. [ana_b](https://letterboxd.com/ana_b/film/the-batman/) {}\n\
                 3. [cem](https://letterboxd.com/cem/film/the-batman/)\n\
                 -# Takip edilen 5 hesaptan 3 kişi izledi · 1 hesap şu an okunamadı",
                star.repeat(4),
                EMOJI_HALF.tag(),
                EMOJI_LIKE.tag(),
                star.repeat(3)
            )
        );
    }

    #[test]
    fn who_watched_card_stays_under_the_text_limit() {
        let watched = (0..50)
            .map(|i| {
                (
                    format!("some_user_nm_{i:03}"),
                    Viewing {
                        rating: Some(4.5),
                        liked: true,
                    },
                )
            })
            .collect();
        let card = who_watched_card(&batman(), watched, 50, 0, Lang::Tr);
        let texts = card["components"][0]["components"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                c["content"]
                    .as_str()
                    .or_else(|| c["components"][0]["content"].as_str())
                    .unwrap_or_default()
                    .chars()
                    .count()
            })
            .sum::<usize>();
        assert!(texts <= 4_000, "{texts}");
        let list = card["components"][0]["components"][2]["content"]
            .as_str()
            .unwrap();
        assert!(
            list.contains("kişi daha\n-# Takip edilen 50 hesaptan 50 kişi izledi"),
            "{list}"
        );

        let empty = who_watched_card(&batman(), Vec::new(), 3, 0, Lang::Tr);
        assert_eq!(
            empty["components"][0]["components"][2]["content"],
            "-# Takip edilen 3 hesaptan kimse izlemedi"
        );
    }

    #[test]
    fn latest_diary_entry_gives_the_current_rating() {
        // Shortened from a real diary page: new entry 5 stars + heart, old one 4 stars.
        let html = r#"<table><tr class="diary-entry-row viewing-poster-container" data-viewing-id="1">
            <td class="col-rating"><div class="hide-for-owner"><span class="rating rated-10"> ★★★★★ </span></div></td>
            <td class="col-like"><span class="has-icon icon-16 icon-like"></span>
            <span class="has-icon icon-16 icon-liked hide-for-owner"></span></td></tr>
            <tr class="diary-entry-row viewing-poster-container" data-viewing-id="2">
            <td class="col-rating"><span class="rating rated-8"> ★★★★ </span></td>
            <td class="col-like"><span class="has-icon icon-16 icon-like"></span></td></tr></table>"#;
        assert_eq!(
            latest_diary_viewing(html),
            Some(Viewing {
                rating: Some(5.0),
                liked: true
            })
        );
        // Rewatch without rating or heart: rating from the previous entry, heart only from the
        // latest one.
        let unrated = html
            .replacen("rated-10", "", 1)
            .replacen("icon-liked", "", 1);
        assert_eq!(
            latest_diary_viewing(&unrated),
            Some(Viewing {
                rating: Some(4.0),
                liked: false
            })
        );
        let never_rated = unrated.replacen("rated-8", "", 1);
        assert_eq!(latest_diary_viewing(&never_rated).unwrap().rating, None);
        assert_eq!(latest_diary_viewing("<table></table>"), None);
    }

    #[test]
    fn who_watched_reads_viewing_and_search_result() {
        assert_eq!(
            parse_viewing(REVIEW_HTML, "hollieamanda", "parasite-2019"),
            Viewing {
                rating: Some(4.5),
                liked: true
            }
        );
        // Watched without an entry: the page opens but has no rating or heart.
        assert_eq!(
            parse_viewing("<html></html>", "ana", "x"),
            Viewing {
                rating: None,
                liked: false
            }
        );
        let html = r#"<div data-item-name="Amélie (2001)" data-item-slug="amelie" data-x="1"></div>
            <div data-item-name="Other" data-item-slug="other"></div>"#;
        assert_eq!(
            first_capture(&SEARCH_RESULT_REGEX, html).as_deref(),
            Some("amelie")
        );

        // Hand-typed links are canonicalized too.
        for link in [
            "https://letterboxd.com/film/parasite-2019",
            "letterboxd.com/film/parasite-2019",
            "https://www.letterboxd.com/film/parasite-2019/reviews/?x=1",
        ] {
            assert_eq!(
                film_link(link).and_then(|url| Target::from_url(&url)),
                Some(Target::Film {
                    slug: "parasite-2019".into()
                }),
                "{link}"
            );
        }
        assert_eq!(
            film_link("boxd.it/2bg8").as_deref(),
            Some("https://boxd.it/2bg8")
        );
        assert_eq!(film_link("Face/Off"), None);
        assert_eq!(film_link("the godfather"), None);
        assert!(looks_like_link("https://letterboxd.com/ana/list/x/"));
        assert!(looks_like_link("letterboxd.com/ana/list/x/"));
        assert!(!looks_like_link("Face/Off"));
    }

    #[test]
    fn review_page_is_parsed_without_other_users_reactions() {
        let review = parse_review(REVIEW_HTML, &review_target()).unwrap();
        assert_eq!(review.author, "hollie amanda");
        assert_eq!(review.rating, Some(4.5));
        assert!(review.spoiler);
        assert!(review.liked);
        assert!(!review.rewatch);
        assert_eq!(review.watched, Some((2019, 8, 9)));
        assert_eq!(review.published, Some((2019, 8, 10)));
        assert_eq!(review.likes, Some(43_627));
        assert_eq!(review.film_title, "Parasite");
        assert_eq!(review.film_year.as_deref(), Some("2019"));
        assert_eq!(review.director.as_deref(), Some("Bong Joon Ho"));
        assert!(
            review
                .poster
                .as_deref()
                .unwrap()
                .contains("-0-1000-0-1500-crop"),
            "the small poster is enlarged"
        );
        assert!(
            review
                .avatar
                .as_deref()
                .unwrap()
                .contains("avtr-0-1000-0-1000"),
            "another user's avatar is not used"
        );
        assert!(parse_review("<html></html>", &review_target()).is_none());
    }

    #[test]
    fn review_card_hides_spoilers_in_one_short_block() {
        let review = parse_review(REVIEW_HTML, &review_target()).unwrap();
        let card = review_card(&review, Lang::Tr);
        assert_eq!(card.accent_color, Some(LETTERBOXD_ORANGE));
        let text = contents(&card);
        assert!(
            text.starts_with(
                "**[hollie amanda](https://letterboxd.com/hollieamanda/)** 👑 inceledi\n\
                 ### [Parasite (2019)](https://letterboxd.com/film/parasite-2019/)\n\
                 **[9 Ağu 2019](https://letterboxd.com/hollieamanda/film/parasite-2019/)** ★★★★½ ♥"
            ),
            "{text}"
        );
        assert_eq!(
            card.components[0]["type"],
            components::SECTION,
            "one section with the poster beside it"
        );
        assert!(
            text.contains("-# ♡ 43.6K kişi incelemeyi beğendi"),
            "{text}"
        );
        assert!(
            text.contains("⚠️ **Spoiler içerir**\n||call me by your name’s peach walked so parasite’s peach could run||"),
            "{text}"
        );
        assert!(
            !card
                .components
                .iter()
                .any(|c| c["type"] == components::ACTION_ROW),
            "buttons are outside the card"
        );
        let urls: Vec<String> = buttons(&card).into_iter().map(|(_, url)| url).collect();
        assert_eq!(
            urls,
            vec![
                "https://letterboxd.com/hollieamanda/film/parasite-2019/",
                "https://letterboxd.com/film/parasite-2019/"
            ]
        );

        let mut plain = review.clone();
        plain.spoiler = false;
        let plain_text = contents(&review_card(&plain, Lang::Tr));
        assert!(!plain_text.contains("||"));
        assert!(
            plain_text.contains("walked\n\nso"),
            "text without a spoiler keeps its paragraphs"
        );

        let mut long = review.clone();
        long.body = Some("words ".repeat(200));
        let long_text = contents(&review_card(&long, Lang::Tr));
        assert!(
            long_text.contains(
                "…|| [Devamını oku](https://letterboxd.com/hollieamanda/film/parasite-2019/)"
            ),
            "{long_text}"
        );

        let mut heart_only = review;
        heart_only.rating = None;
        let heart_text = contents(&review_card(&heart_only, Lang::Tr));
        assert!(!heart_text.contains("### ★"), "{heart_text}");
        assert!(heart_text.contains("parasite-2019/)** ♥"), "{heart_text}");
    }

    #[test]
    fn blocked_reviews_fall_back_to_the_film_with_an_attribution() {
        let film = parse_film(FILM_HTML, "https://letterboxd.com/film/parasite-2019/").unwrap();
        let link = ReviewLink {
            user: "someone".into(),
            url: "https://letterboxd.com/someone/film/parasite-2019/2/".into(),
        };
        let post = film_post(&film, Some(&link), Lang::Tr);
        assert_eq!(
            post.url,
            "https://letterboxd.com/someone/film/parasite-2019/2/"
        );
        let card = post.custom_card.unwrap();
        assert!(contents(&card).contains(
            "[someone](https://letterboxd.com/someone/film/parasite-2019/2/) adlı kullanıcının incelemesi"
        ));
        assert_eq!(buttons(&card)[0].0, "İncelemeyi aç");
    }

    #[test]
    fn custom_poster_is_read_only_for_the_reviewed_film() {
        // Another film of the user comes first; an entry with the default poster is not a custom
        // poster.
        let html = r"
            <div data-resolvable-poster-path='{&quot;preferredAlternativePosterId&quot;:&quot;665014&quot;,&quot;posteredBaseLink&quot;:&quot;/film/hoard/&quot;,&quot;hasDefaultPoster&quot;:true,&quot;cacheBustingKey&quot;:&quot;571a9ff2&quot;}'></div>
            <div data-resolvable-poster-path='{&quot;preferredAlternativePosterId&quot;:&quot;333479&quot;,&quot;postered&quot;:{&quot;uid&quot;:&quot;film:710352&quot;},&quot;posteredBaseLink&quot;:&quot;/film/poor-things-2023/&quot;,&quot;hasDefaultPoster&quot;:true,&quot;cacheBustingKey&quot;:&quot;70debc79&quot;}'></div>
        ";
        assert_eq!(
            custom_poster_path(html, "poor-things-2023").as_deref(),
            Some("/film/poor-things-2023/poster/std/333479/600/?k=70debc79")
        );
        assert_eq!(custom_poster_path(html, "barbie"), None);

        let default_only = r"<div data-resolvable-poster-path='{&quot;posteredBaseLink&quot;:&quot;/film/parasite-2019/&quot;,&quot;hasDefaultPoster&quot;:true}'></div>";
        assert_eq!(custom_poster_path(default_only, "parasite-2019"), None);
        assert_eq!(custom_poster_path(REVIEW_HTML, "parasite-2019"), None);

        // The id may only contain digits: path injection is rejected.
        let hostile = r"<div data-resolvable-poster-path='{&quot;preferredAlternativePosterId&quot;:&quot;1/../../x&quot;,&quot;posteredBaseLink&quot;:&quot;/film/barbie/&quot;}'></div>";
        assert_eq!(custom_poster_path(hostile, "barbie"), None);
    }

    #[test]
    fn icons_are_bot_emojis() {
        assert_eq!(EMOJI_STAR.tag(), "<:lb_star:1563865502881808486>");
        assert_eq!(
            stars(1.5),
            "<:lb_star:1563865502881808486><:lb_half:1563865487144914995>"
        );
        let button = link_button("Letterboxd", LETTERBOXD, Some(EMOJI_LOGO));
        assert_eq!(
            button["emoji"],
            json!({ "name": "letterboxd", "id": "1563865506841362505" })
        );
        assert!(link_button("IMDb", LETTERBOXD, None).get("emoji").is_none());
        assert_eq!(
            badge_icon("Pro").as_deref(),
            Some("<:lb_pro:1572272240416784535>")
        );
        assert_eq!(badge_icon("Patron"), Some(EMOJI_PATRON.tag()));
        assert_eq!(badge_icon("HQ"), None);
    }

    #[test]
    fn helpers_format_like_letterboxd() {
        assert_eq!(readable(&stars(4.51)), "★★★★½");
        assert_eq!(readable(&stars(3.0)), "★★★");
        assert_eq!(readable(&stars(0.5)), "½");
        assert_eq!(readable(&stars(4.2)), "★★★★");
        assert_eq!(iso_minutes("PT2H13M"), Some(133));
        assert_eq!(iso_minutes("PT95M"), Some(95));
        assert_eq!(iso_minutes("PT2H"), Some(120));
        assert_eq!(iso_minutes("2 hours"), None);
        assert_eq!(runtime_label(133, Lang::Tr), "2 sa 13 dk");
        assert_eq!(runtime_label(45, Lang::Tr), "45 dk");
        assert_eq!(runtime_label(120, Lang::Tr), "2 sa");
        assert_eq!(date_label((2019, 8, 9), Lang::Tr), "9 Ağu 2019");
        assert_eq!(bounded("a\r\n\r\n\r\nb", 100, Lang::Tr), "a\n\nb");
        assert!(bounded(&"x".repeat(50), 10, Lang::Tr).ends_with(" *(devamı Letterboxd'da)*"));
        assert_eq!(bounded("*a*", 100, Lang::Tr), r"\*a\*");
    }

    #[test]
    fn untrusted_text_cannot_break_out_of_the_card_markdown() {
        let mut review = parse_review(REVIEW_HTML, &review_target()).unwrap();
        review.spoiler = true;
        review.body = Some("end || open [link](https://evil.test)".into());
        review.film_title = "Film](https://evil.test)".into();
        let text = contents(&review_card(&review, Lang::Tr));
        assert!(
            !text.contains("son ||"),
            "the spoiler must not close early: {text}"
        );
        assert!(!text.contains("[link](https://evil.test)"), "{text}");
        assert!(!text.contains("[Film](https://evil.test)"), "{text}");
    }

    /// Live source test: Letterboxd's public pages must return real data.
    #[tokio::test]
    #[ignore = "requires live Letterboxd access; run explicitly"]
    async fn live_film_review_profile_and_short_link() {
        let client = reqwest::Client::builder()
            .tls_backend_rustls()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .unwrap();
        let parsed = |url: &str| ParsedPost {
            platform: Platform::Letterboxd,
            is_spoiler: false,
            user_comment: None,
            original_url: url.to_string(),
        };
        let film = fetch(
            &client,
            &parsed("https://letterboxd.com/film/parasite-2019/"),
            Lang::Tr,
        )
        .await
        .expect("a film card must be produced");
        assert_eq!(film.title.as_deref(), Some("Parasite (2019)"));

        let review = fetch(
            &client,
            &parsed("https://letterboxd.com/hollieamanda/film/parasite-2019/"),
            Lang::Tr,
        )
        .await
        .expect("a review card must be produced");
        assert_eq!(review.author.name, "hollie amanda");

        let profile = fetch(
            &client,
            &parsed("https://letterboxd.com/hollieamanda/"),
            Lang::Tr,
        )
        .await
        .expect("a profile card must be produced");
        assert_eq!(profile.author.name, "hollie amanda");
        assert_eq!(
            profile.author.profile_url.as_deref(),
            Some("https://letterboxd.com/hollieamanda/")
        );
        let profile_text = contents(profile.custom_card.as_ref().unwrap());
        assert!(profile_text.contains("takipçi"), "{profile_text}");

        let short = fetch(&client, &parsed("https://boxd.it/2bg8"), Lang::Tr)
            .await
            .expect("the short link must resolve");
        assert!(short.url.starts_with("https://letterboxd.com/film/"));

        // A short link can resolve to a profile too.
        let short_profile = fetch(&client, &parsed("https://boxd.it/7GEH"), Lang::Tr)
            .await
            .expect("the profile short link must resolve");
        assert_eq!(
            short_profile.author.profile_url.as_deref(),
            Some("https://letterboxd.com/hollieamanda/")
        );

        // A numbered rewatch entry is read with the User-Agent that Cloudflare lets through.
        let rewatch = fetch(
            &client,
            &parsed("https://letterboxd.com/demiadejuyigbe/film/parasite-2019/2/"),
            Lang::Tr,
        )
        .await
        .expect("a numbered review card must be produced");
        assert_eq!(rewatch.author.name, "demi adejuyigbe");

        // A user's custom poster is used for their review; another user gets the default one.
        let poster = |post: &BuiltinPost| {
            post.custom_card.as_ref().unwrap().components[0]["accessory"]["media"]["url"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        let custom = fetch(
            &client,
            &parsed("https://letterboxd.com/ashonfilm/film/poor-things-2023/"),
            Lang::Tr,
        )
        .await
        .expect("a review card with a custom poster must be produced");
        assert!(
            poster(&custom).contains("/alternative-poster/"),
            "{}",
            poster(&custom)
        );
        assert!(
            poster(&review).contains("/film-poster/"),
            "{}",
            poster(&review)
        );
    }

    #[test]
    fn diary_feed_yields_watch_and_review_entries_but_skips_lists() {
        let xml = r#"<rss><channel><title>Letterboxd - ana</title>
            <item> <title>Hershey, 2026 - ★</title> <link>https://letterboxd.com/ana/film/hershey/</link> <guid isPermaLink="false">letterboxd-review-1590626713</guid> <letterboxd:watchedDate>2026-11-16</letterboxd:watchedDate> <letterboxd:rewatch>Yes</letterboxd:rewatch> <letterboxd:filmTitle>Hershey &amp; Co</letterboxd:filmTitle> <letterboxd:filmYear>2026</letterboxd:filmYear> <letterboxd:memberRating>1.0</letterboxd:memberRating> <letterboxd:memberLike>No</letterboxd:memberLike> <description><![CDATA[ <p><img src="https://a.ltrbxd.com/resized/film-poster/1-hershey-0-600-0-900-crop.jpg?v=1"/></p> <p><em>This review may contain spoilers.</em></p> <p>First paragraph.</p><p>Second.</p> ]]></description> <dc:creator>Ana B</dc:creator> </item>
            <item> <title>The Rivals, 2025</title> <link>https://letterboxd.com/ana/film/the-rivals/</link> <guid isPermaLink="false">letterboxd-watch-1589250929</guid> <letterboxd:watchedDate>2026-11-15</letterboxd:watchedDate> <letterboxd:rewatch>No</letterboxd:rewatch> <letterboxd:filmTitle>The Rivals</letterboxd:filmTitle> <letterboxd:filmYear>2025</letterboxd:filmYear> <letterboxd:memberLike>Yes</letterboxd:memberLike> <description><![CDATA[ <p><img src="https://a.ltrbxd.com/p.jpg"/></p> <p>Watched on Sunday November 15, 2026.</p> ]]></description> <dc:creator>Ana B</dc:creator> </item>
            <item> <title>My list</title> <link>https://letterboxd.com/ana/list/my-list/</link> <guid isPermaLink="false">letterboxd-list-123</guid> </item>
            </channel></rss>"#;
        let entries = parse_diary(xml);
        assert_eq!(
            entries.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![1590626713, 1589250929]
        );

        let review = &review_post(&entries[0].review, Lang::Tr);
        assert_eq!(review.url, "https://letterboxd.com/ana/film/hershey/");
        assert_eq!(review.author.name, "Ana B");
        assert_eq!(review.text, "First paragraph.\n\nSecond.");
        let card = review.custom_card.as_ref().expect("card");
        let json = serde_json::to_string(&card.components).unwrap();
        assert!(json.contains("Hershey & Co"), "{json}");
        assert!(json.contains("Spoiler içerir"), "{json}");
        assert!(json.contains("1-hershey-0-1000-0-1500-crop.jpg"), "{json}");

        let watch = &review_post(&entries[1].review, Lang::Tr);
        assert!(watch.text.is_empty(), "a watch entry has no text");
        let card = watch.custom_card.as_ref().expect("card");
        let json = serde_json::to_string(&card.components).unwrap();
        assert!(!json.contains("Watched on"), "{json}");
        assert!(json.contains("** izledi"), "{json}");
        assert_eq!(buttons(card)[0].0, "Kaydı aç");

        let message = review_embed_message(&entries[0].review, Lang::Tr);
        let embed = &message["embeds"][0];
        assert_eq!(embed["author"]["name"], "Ana B inceledi");
        assert_eq!(embed["title"], "Hershey & Co (2026)");
        let mut mash = entries[1].review.clone();
        mash.film_title = "M*A*S*H".to_string();
        assert_eq!(
            review_embed_message(&mash, Lang::Tr)["embeds"][0]["title"],
            r"M\*A\*S\*H (2025)"
        );
        assert!(
            embed["thumbnail"]["url"]
                .as_str()
                .unwrap()
                .contains("1-hershey")
        );
        assert!(
            embed["description"]
                .as_str()
                .unwrap()
                .contains("Spoiler içerir")
        );
        assert!(message.get("flags").is_none(), "classic embed: no V2 flag");
        let watch = review_embed_message(&entries[1].review, Lang::Tr);
        assert_eq!(watch["embeds"][0]["author"]["name"], "Ana B izledi");
        assert!(
            watch.get("components").is_none(),
            "no buttons on a feed card"
        );
    }

    #[test]
    fn english_cards_have_no_turkish_labels() {
        let film = parse_film(FILM_HTML, "https://letterboxd.com/film/parasite-2019/").unwrap();
        let review = parse_review(REVIEW_HTML, &review_target()).unwrap();
        let profile = parse_profile(PROFILE_HTML, &profile_target()).unwrap();
        let link = ReviewLink {
            user: "ana".into(),
            url: "https://letterboxd.com/ana/film/parasite-2019/".into(),
        };
        let cards = [
            film_card(&film, Some(&link), Lang::En),
            review_card(&review, Lang::En),
            profile_card(&profile, Lang::En),
        ];
        let mut all = who_watched_card(&batman(), Vec::new(), 3, 1, Lang::En).to_string();
        all.push_str(&review_embed_message(&review, Lang::En).to_string());
        for card in &cards {
            all.push_str(&json!([card.components, card.buttons]).to_string());
        }
        for label in [
            "ratings",
            "Directed by Bong Joon Ho",
            "Cast: Song",
            "Thriller · Comedy · Drama · 2 h 13 min · South Korea",
            "Review by [ana]",
            "Parasite poster",
            "Trailer",
            "reviewed",
            "9 Aug 2019",
            "Contains spoilers",
            "43.6K likes",
            "Open review",
            "Open film",
            "**64** watched this year",
            "**16.7K** followers · **396** following",
            "hollie amanda's avatar",
            "Favorite films",
            "Recent activity",
            "rewatched",
            "Diary",
            "0 of 3 followed accounts watched it · 1 could not be read right now",
        ] {
            assert!(all.contains(label), "{label}: {all}");
        }
        for turkish in [
            "ı",
            "ğ",
            "ş",
            "Ağu",
            " oy",
            "Oyuncular",
            "inceledi",
            "film kart",
            "Fragman",
            "liste",
            "Favori ",
            "Filmler",
            "posteri",
        ] {
            assert!(!all.contains(turkish), "{turkish}: {all}");
        }
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn gravatar_reviewer_avatars_are_read_and_enlarged() {
        let html = r#"<a class="avatar -a24" href="/someone/"> <img src="https://secure.gravatar.com/avatar/abc?rating=PG&amp;size=48&amp;border=" alt="Someone"></a>"#;
        let caps = AVATAR_REGEX.captures(html).expect("gravatar must match");
        assert_eq!(&caps[1], "someone");
        assert_eq!(
            large_avatar(&unescape_html(&caps[2])),
            "https://secure.gravatar.com/avatar/abc?rating=PG&size=256&border="
        );
        assert_eq!(
            large_avatar(
                "https://a.ltrbxd.com/resized/avatar/upload/1/shard/avtr-0-48-0-48-crop.jpg?v=1"
            ),
            "https://a.ltrbxd.com/resized/avatar/upload/1/shard/avtr-0-1000-0-1000-crop.jpg?v=1"
        );
    }

    #[test]
    fn long_activity_titles_are_shortened_but_keep_the_year() {
        let long = "The Effect of Gamma Rays on Man-in-the-Moon Marigolds (1972)";
        let short = short_title(long);
        assert!(short.ends_with("… (1972)"), "{short}");
        assert!(short.chars().count() < long.chars().count());
        assert_eq!(short_title("Cure (1997)"), "Cure (1997)");
        assert_eq!(keep_year("Cure (1997)"), "Cure\u{a0}(1997)");
    }
}
