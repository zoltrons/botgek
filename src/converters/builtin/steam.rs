//! Steam game card. Store, community and SteamDB `/app/{id}` links lead to the same card
//! (news/announcement links go to [`super::steam_news`]); the `/steam` command uses it too after
//! searching.
//!
//! Data (all in parallel, Turkish store prices, texts in the reader's language):
//! - `IStoreBrowseService/GetItems`: name, description, developer, release, platform, Steam Deck,
//!   review summary, images, current price and end of the discount. No key, one request.
//! - `IStoreService/GetTagList`: tag names (fetched once per process and language).
//! - `ISteamUserStats/GetNumberOfCurrentPlayers`: players right now.
//! - SteamDB `GetPriceHistory` (through the datacat proxy; SteamDB answers bots with 403): the
//!   price history, which gives the last discount, discount frequency and lowest price. The card
//!   goes out without them if it does not arrive.

use crate::locale::Lang;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{OnceCell, watch};

use super::components::{collapsible, link_button, row, section, split_preview, text, thumbnail};
use super::render::escape_markdown;
use super::{Author, BuiltinPost, CustomCard};
use crate::converters::parser::{ParsedPost, Platform};

/// Steam's store blue.
pub(super) const STEAM_BLUE: u32 = 0x66C0F4;
pub(super) const COUNTRY: &str = "TR";
/// Language name in Steam's API parameters.
pub(super) fn api_language(lang: Lang) -> &'static str {
    lang.pick("turkish", "english")
}

const ASSET_BASE: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";
/// Maximum time the card waits for the history; otherwise it goes out without it and the message is
/// edited when the history arrives ([`enrich`]).
const HISTORY_FIRST_WAIT: Duration = Duration::from_millis(2_500);
/// Timeout of a single history request. Datacat queues a blocked request for up to 60 s for its
/// browser quota; a shorter timeout cuts it off ("Canceled" in the proxy log) and wastes the quota.
pub(super) const HISTORY_TIMEOUT: Duration = Duration::from_secs(75);
/// How long the history is kept in the process; a new discount enters the lowest-price calculation
/// at most this much later (the current price is live anyway).
const HISTORY_TTL: Duration = Duration::from_secs(3 * 3600);
const HISTORY_RETRY_AFTER: Duration = Duration::from_secs(600);
const DESCRIPTION_LIMIT: usize = 240;
/// A description over one and a half times this limit is cut at a sentence end below it.
const DESCRIPTION_PREVIEW: usize = 160;
const MAX_TAGS: usize = 3;
const MAX_DEVELOPERS: usize = 2;
const YEAR: i64 = 365 * 86_400;
/// Tags that are content warnings rather than genres (nudity, sexual content, gore, violence):
/// they must not take up space on the genre line.
const CONTENT_TAGS: [u64; 4] = [6650, 12095, 4345, 4667];

/// Price change: the price valid from this moment to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PricePoint {
    /// Unix seconds.
    at: i64,
    cents: u64,
    /// Discount percentage; 0 is the full price.
    discount: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Game {
    appid: u64,
    name: String,
    description: Option<String>,
    developers: Vec<String>,
    /// Unix seconds.
    released: Option<i64>,
    /// Date shown by the store for an unreleased game ("2027", "Yakında").
    coming_soon: Option<String>,
    early_access: bool,
    tags: Vec<String>,
    free: bool,
    price: Option<Price>,
    reviews: Option<Reviews>,
    players: Option<u64>,
    platforms: Vec<&'static str>,
    deck: Option<&'static str>,
    capsule: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Price {
    cents: u64,
    formatted: String,
    original: Option<String>,
    discount: u8,
    /// End of the discount (unix seconds).
    ends_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reviews {
    percent: u8,
    count: u64,
    label: String,
}

/// Buyer information derived from the price history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct History {
    points: Vec<PricePoint>,
    /// Period covered by the history (seconds): "lowest in the last 2 years".
    span: i64,
    low_cents: u64,
    /// Number of discounts that started in the last 12 months.
    sales_last_year: usize,
    /// Start and percentage of the last discount.
    last_sale: Option<(i64, u8)>,
    /// Amount format: is it written with `$`? (The Turkish store uses US dollars.)
    dollars: bool,
}

pub async fn fetch(
    client: &reqwest::Client,
    parsed: &ParsedPost,
    lang: Lang,
) -> Result<BuiltinPost, String> {
    if let Some(news) = super::steam_news::NewsLink::from_url(&parsed.original_url) {
        return super::steam_news::fetch(client, parsed, news, lang).await;
    }
    let appid = app_id(&parsed.original_url).ok_or("Steam app id unreadable")?;
    // A cached history comes immediately; otherwise the request starts only once the game has a
    // price (free or unreleased games must not use the proxy's shared quota).
    let (item, players, tags) = tokio::join!(
        store_item(client, appid, lang),
        current_players(client, appid),
        tag_names(client, lang),
    );
    let item = item?;
    let mut game = read_item(&item, tags.unwrap_or(&[]), lang).ok_or("Steam game not found")?;
    game.players = players;
    let history = match &game.price {
        Some(_) if !game.free => price_history(client, appid, HISTORY_FIRST_WAIT).await,
        _ => None,
    };
    let now = crate::utils::unix_secs() as i64;
    let history = history.and_then(|raw| read_history(&raw, now, game.price.as_ref()));

    let mut post = BuiltinPost::new(
        Platform::Steam,
        parsed.original_url.clone(),
        Author::new("Steam", ""),
    );
    post.title = Some(game.name.clone());
    post.extra_label = Some("Steam".to_string());
    // Does the card have the history? [`needs_enrichment`] tells from the empty text.
    post.text = history
        .as_ref()
        .map(|h| history_lines(h, lang))
        .unwrap_or_default();
    post.custom_card = Some(build_card(&game, history.as_ref(), now, lang));
    Ok(post)
}

/// `https://store.steampowered.com/app/{id}/` → id.
pub fn app_id(url: &str) -> Option<u64> {
    url.split("/app/").nth(1)?.split('/').next()?.parse().ok()
}

pub(super) fn store_url(appid: u64) -> String {
    format!("https://store.steampowered.com/app/{appid}/")
}

pub(super) async fn store_item(
    client: &reqwest::Client,
    appid: u64,
    lang: Lang,
) -> Result<Value, String> {
    let input = json!({
        "ids": [{ "appid": appid }],
        "context": { "language": api_language(lang), "country_code": COUNTRY },
        "data_request": {
            "include_basic_info": true,
            "include_assets": true,
            "include_release": true,
            "include_platforms": true,
            "include_reviews": true,
            "include_tag_count": 8,
        }
    });
    let url = format!(
        "https://api.steampowered.com/IStoreBrowseService/GetItems/v1/?input_json={}",
        urlencoding::encode(&input.to_string())
    );
    let body: Value = super::get_json(client, &url).await?;
    body["response"]["store_items"]
        .get(0)
        .cloned()
        .ok_or_else(|| "Steam returned an empty response".to_string())
}

pub(super) async fn current_players(client: &reqwest::Client, appid: u64) -> Option<u64> {
    let url = format!(
        "https://api.steampowered.com/ISteamUserStats/GetNumberOfCurrentPlayers/v1/?appid={appid}"
    );
    let body: Value = super::get_json(client, &url).await.ok()?;
    (body["response"]["result"].as_u64() == Some(1))
        .then(|| body["response"]["player_count"].as_u64())
        .flatten()
        .filter(|count| *count > 0)
}

/// Successful price histories, cached to spare SteamDB and to bridge times when it blocks us. The
/// current price always comes from Steam and is appended to the history ([`with_live_price`]).
static HISTORIES: LazyLock<moka::sync::Cache<u64, Arc<str>>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(256)
        .time_to_live(HISTORY_TTL)
        .build()
});

/// Games whose history could not be fetched are not retried for a short time (the proxy's browser
/// quota and CPU share are shared; repeated cards of the same game must not poll SteamDB again).
static HISTORY_FAILURES: LazyLock<moka::sync::Cache<u64, ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(256)
        .time_to_live(HISTORY_RETRY_AFTER)
        .build()
});

/// History requests in progress (one per game): the card and the later edit wait for the same
/// result. `None` is still running, `Some(None)` failed.
type HistoryResult = Option<Option<Arc<str>>>;
static IN_FLIGHT: LazyLock<moka::sync::Cache<u64, watch::Receiver<HistoryResult>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(256)
            .time_to_live(HISTORY_TIMEOUT + Duration::from_secs(15))
            .build()
    });

/// Receiver of the history result: ready if cached, otherwise starts a single request in the
/// background. The request does not depend on how long the card waits: the connection survives a
/// card sent without history.
fn history_receiver(client: &reqwest::Client, appid: u64) -> watch::Receiver<HistoryResult> {
    if let Some(cached) = HISTORIES.get(&appid) {
        return watch::channel(Some(Some(cached))).1;
    }
    if HISTORY_FAILURES.contains_key(&appid) {
        return watch::channel(Some(None)).1;
    }
    let client = client.clone();
    IN_FLIGHT.get_with(appid, move || {
        let (sender, receiver) = watch::channel(None);
        tokio::spawn(async move {
            let result = request_history(&client, appid).await;
            match &result {
                Some(body) => HISTORIES.insert(appid, body.clone()),
                None => HISTORY_FAILURES.insert(appid, ()),
            }
            let _ = sender.send(Some(result));
            IN_FLIGHT.invalidate(&appid);
        });
        receiver
    })
}

/// Waits for the history for at most `wait`.
async fn price_history(client: &reqwest::Client, appid: u64, wait: Duration) -> Option<Arc<str>> {
    let mut receiver = history_receiver(client, appid);
    let ready = tokio::time::timeout(wait, receiver.wait_for(Option::is_some)).await;
    ready.ok()?.ok()?.clone().flatten()
}

/// SteamDB's price history JSON in the proxy's `Markdown Content:` wrapper. One request, plain
/// mode: if SteamDB blocks it the proxy switches to a browser itself (waiting for the quota); no
/// retry here, because every attempt uses the same shared quota.
async fn request_history(client: &reqwest::Client, appid: u64) -> Option<Arc<str>> {
    let url = format!(
        "{}https://steamdb.info/api/GetPriceHistory/?appid={appid}&cc={}",
        super::DATACAT,
        COUNTRY.to_ascii_lowercase()
    );
    match super::get_text_with_timeout(client, &url, HISTORY_TIMEOUT, &[("x-render", "off")]).await
    {
        Ok(body) if body.contains("\"success\":true") => Some(Arc::from(body)),
        // "No data." (free or never sold) or another page returned by the proxy.
        Ok(_) => None,
        Err(err) => {
            tracing::debug!("SteamDB price history could not be fetched ({appid}): {err}");
            None
        }
    }
}

/// If the card went out without the history and the request is still running, the card is updated
/// later.
pub(super) fn needs_enrichment(post: &BuiltinPost) -> bool {
    post.text.is_empty()
        && super::steam_news::NewsLink::from_url(&post.url).is_none()
        && app_id(&post.url)
            .is_some_and(|appid| IN_FLIGHT.contains_key(&appid) || HISTORIES.contains_key(&appid))
}

/// Waits for the running history request; if the history arrived, rebuilds the card (from the
/// cache). Refresh calls this for every card: one that has a history, or a news card, is not fetched
/// again.
pub(super) async fn enrich(
    client: &reqwest::Client,
    post: &BuiltinPost,
    lang: Lang,
) -> Option<BuiltinPost> {
    if !needs_enrichment(post) {
        return None;
    }
    let appid = app_id(&post.url)?;
    // The request may have finished while the card was being sent: the history is then already
    // cached.
    if let Some(mut receiver) = IN_FLIGHT.get(&appid) {
        let wait = HISTORY_TIMEOUT + Duration::from_secs(5);
        tokio::time::timeout(wait, receiver.wait_for(Option::is_some))
            .await
            .ok()?
            .ok()?;
    }
    HISTORIES.get(&appid)?;
    let parsed = ParsedPost {
        platform: Platform::Steam,
        is_spoiler: false,
        user_comment: None,
        original_url: post.url.clone(),
    };
    let rebuilt = fetch(client, &parsed, lang).await.ok()?;
    (!rebuilt.text.is_empty()).then_some(rebuilt)
}

/// If the last entry of the cached history differs from the current price (a discount started or
/// ended since), the current price is appended as of now, so the history lines never contradict the
/// card's price.
fn with_live_price(points: &mut Vec<PricePoint>, price: &Price, now: i64) {
    let live = PricePoint {
        at: now,
        cents: price.cents,
        discount: price.discount,
    };
    let last = points.last().copied();
    if last.is_some_and(|p| p.cents == live.cents && p.discount == live.discount) {
        return;
    }
    if last.is_some_and(|p| p.at >= now) {
        return;
    }
    points.push(live);
}

type Tags = OnceCell<Vec<(u64, String)>>;
static TURKISH_TAGS: Tags = OnceCell::const_new();
static ENGLISH_TAGS: Tags = OnceCell::const_new();

/// Tag names in the reader's language. An error is not cached; the next card tries again.
async fn tag_names(client: &reqwest::Client, lang: Lang) -> Option<&'static [(u64, String)]> {
    let cache = lang.pick(&TURKISH_TAGS, &ENGLISH_TAGS);
    cache
        .get_or_try_init(|| async {
            let url = format!(
                "https://api.steampowered.com/IStoreService/GetTagList/v1/?language={}",
                api_language(lang)
            );
            let body: Value = super::get_json(client, &url).await?;
            let tags: Vec<(u64, String)> = body["response"]["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|tag| Some((tag["tagid"].as_u64()?, tag["name"].as_str()?.to_string())))
                .collect();
            if tags.is_empty() {
                Err("Steam tag list is empty".to_string())
            } else {
                Ok(tags)
            }
        })
        .await
        .map(Vec::as_slice)
        .ok()
}

pub(super) fn capsule_url(assets: &Value) -> Option<String> {
    let format = assets["asset_url_format"].as_str()?;
    // The cover closest to a square (374×448) takes less space as a thumbnail than the poster.
    let file = assets["hero_capsule"]
        .as_str()
        .or_else(|| assets["library_capsule_2x"].as_str())
        .or_else(|| assets["library_capsule"].as_str())
        .or_else(|| assets["main_capsule"].as_str())?;
    Some(format!(
        "{ASSET_BASE}{}",
        format.replace("${FILENAME}", file)
    ))
}

fn read_item(item: &Value, tag_names: &[(u64, String)], lang: Lang) -> Option<Game> {
    if item["success"].as_u64() != Some(1) {
        return None;
    }
    let appid = item["appid"].as_u64().or_else(|| item["id"].as_u64())?;
    let name = item["name"].as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let info = &item["basic_info"];
    let description = info["short_description"]
        .as_str()
        .map(|d| super::unescape_html(d).trim().to_string())
        .filter(|d| !d.is_empty());
    let developers = info["developers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["name"].as_str())
        .map(str::to_string)
        .collect();

    let release = &item["release"];
    let coming_soon = release["is_coming_soon"]
        .as_bool()
        .unwrap_or(false)
        .then(|| {
            release["custom_release_date_message"]
                .as_str()
                .filter(|m| !m.trim().is_empty())
                .map(str::to_string)
                .or_else(|| {
                    release["steam_release_date"]
                        .as_i64()
                        .map(|t| date(t, lang))
                })
                .unwrap_or_else(|| lang.pick("Yakında", "Coming soon").to_string())
        });
    let released = release["steam_release_date"]
        .as_i64()
        .or_else(|| release["original_release_date"].as_i64())
        .filter(|t| *t > 0 && coming_soon.is_none());

    let tags = item["tagids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .filter(|id| !CONTENT_TAGS.contains(id))
        .filter_map(|id| {
            tag_names
                .iter()
                .find(|(tag, _)| *tag == id)
                .map(|(_, n)| n.clone())
        })
        .take(MAX_TAGS)
        .collect();

    let option = &item["best_purchase_option"];
    let price = option["final_price_in_cents"]
        .as_str()
        .and_then(|c| c.parse::<u64>().ok())
        .zip(option["formatted_final_price"].as_str())
        .map(|(cents, formatted)| {
            let discount = option["discount_pct"].as_u64().unwrap_or(0).min(100) as u8;
            Price {
                cents,
                formatted: formatted.to_string(),
                original: option["formatted_original_price"]
                    .as_str()
                    .filter(|_| discount > 0)
                    .map(str::to_string),
                discount,
                ends_at: option["active_discounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d["discount_end_date"].as_i64())
                    .filter(|t| *t > 0)
                    .min(),
            }
        });

    let summary = &item["reviews"]["summary_filtered"];
    let reviews = summary["review_count"]
        .as_u64()
        .filter(|count| *count > 0)
        .zip(summary["review_score_label"].as_str())
        .map(|(count, label)| Reviews {
            percent: summary["percent_positive"].as_u64().unwrap_or(0).min(100) as u8,
            count,
            label: label.to_string(),
        });

    let p = &item["platforms"];
    let platforms = [
        ("windows", "Windows"),
        ("mac", "macOS"),
        ("steamos_linux", "Linux"),
    ]
    .into_iter()
    .filter(|(key, _)| p[*key].as_bool() == Some(true))
    .map(|(_, label)| label)
    .collect();
    let deck = match p["steam_deck_compat_category"].as_u64() {
        Some(3) => Some(lang.pick("doğrulandı", "verified")),
        Some(2) => Some(lang.pick("oynanabilir", "playable")),
        Some(1) => Some(lang.pick("desteklenmiyor", "unsupported")),
        _ => None,
    };

    Some(Game {
        appid,
        name,
        description,
        developers,
        released,
        coming_soon,
        early_access: item["is_early_access"].as_bool().unwrap_or(false),
        tags,
        free: item["is_free"].as_bool().unwrap_or(false),
        price,
        reviews,
        players: None,
        platforms,
        deck,
        capsule: capsule_url(&item["assets"]),
    })
}

/// Merges consecutive entries with the same price (SteamDB can list a discount twice).
fn merge(points: &[PricePoint]) -> Vec<PricePoint> {
    let mut sorted = points.to_vec();
    sorted.sort_by_key(|p| p.at);
    let mut out: Vec<PricePoint> = Vec::with_capacity(sorted.len());
    for p in sorted {
        if out
            .last()
            .is_some_and(|last| last.cents == p.cents && last.discount == p.discount)
        {
            continue;
        }
        out.push(p);
    }
    out
}

/// `live`: Steam's current price. If it differs from the last entry of the (possibly stale) cached
/// history it is appended as of now, and the lowest price and discount count include it.
fn read_history(raw: &str, now: i64, live: Option<&Price>) -> Option<History> {
    let start = raw.find('{')?;
    let body: Value = serde_json::from_str(raw[start..].trim()).ok()?;
    if body["success"].as_bool() != Some(true) {
        return None;
    }
    let mut dollars = false;
    let points: Vec<PricePoint> = body["data"]["history"]
        .as_array()?
        .iter()
        .filter_map(|p| {
            dollars |= p["f"].as_str().is_some_and(|f| f.starts_with('$'));
            Some(PricePoint {
                at: p["x"].as_i64()? / 1000,
                cents: (p["y"].as_f64()? * 100.0).round().max(0.0) as u64,
                discount: p["d"].as_u64().unwrap_or(0).min(100) as u8,
            })
        })
        .collect();
    let mut points = merge(&points);
    if let Some(price) = live {
        with_live_price(&mut points, price, now);
    }
    let first = points.first()?;
    let low = points
        .iter()
        .filter(|p| p.cents > 0)
        .min_by_key(|p| p.cents)?;
    let sale_starts: Vec<&PricePoint> = points
        .iter()
        .enumerate()
        .filter(|(index, p)| p.discount > 0 && (*index == 0 || points[index - 1].discount == 0))
        .map(|(_, p)| p)
        .collect();
    Some(History {
        span: now - first.at,
        low_cents: low.cents,
        sales_last_year: sale_starts.iter().filter(|p| p.at >= now - YEAR).count(),
        last_sale: sale_starts.last().map(|p| (p.at, p.discount)),
        dollars,
        points,
    })
}

/// The closed card shows only what helps to decide: name, rating, short description and price.
/// Discount history, review count, genre and platform are in the collapsible section.
fn build_card(game: &Game, history: Option<&History>, now: i64, lang: Lang) -> CustomCard {
    let header = header(game, lang);
    let mut components = vec![match &game.capsule {
        Some(capsule) => section(
            vec![text(header)],
            thumbnail(capsule, &cover_alt(&game.name, lang)),
        ),
        None => text(header),
    }];
    if let Some(description) = &game.description {
        components.push(text(escape_markdown(&short_description(description))));
    }
    if let Some(price) = price_block(game, now, lang) {
        components.push(text(price));
    }

    if let Some(h) = history {
        components.push(collapsible(
            lang.pick("Fiyat geçmişi", "Price history"),
            vec![text(history_lines(h, lang))],
        ));
    }
    let details = details(game, lang);
    if !details.is_empty() {
        components.push(collapsible(
            lang.pick("Oyun detayları", "Game details"),
            vec![text(details)],
        ));
    }
    components.push(row(vec![
        link_button(open_label(lang), &store_url(game.appid), None),
        link_button(
            "SteamDB",
            &format!("https://steamdb.info/app/{}/", game.appid),
            None,
        ),
    ]));

    CustomCard {
        components,
        accent_color: Some(STEAM_BLUE),
        video_components: None,
        buttons: Vec::new(),
        embed: None,
    }
}

/// Alt text of the cover.
pub(super) fn cover_alt(name: &str, lang: Lang) -> String {
    lang.pick(format!("{name} kapağı"), format!("{name} cover"))
}

pub(super) fn open_label(lang: Lang) -> &'static str {
    lang.pick("Steam'de aç", "Open on Steam")
}

/// Name (plain white: the "Open on Steam" button carries the link), dimmed details and the rating
/// line.
fn header(game: &Game, lang: Lang) -> String {
    let mut lines = vec![format!("## {}", escape_markdown(&game.name))];
    let mut facts = Vec::new();
    if !game.developers.is_empty() {
        let mut developers = game
            .developers
            .iter()
            .take(MAX_DEVELOPERS)
            .map(|d| escape_markdown(d))
            .collect::<Vec<_>>()
            .join(", ");
        if game.developers.len() > MAX_DEVELOPERS {
            developers.push_str(" …");
        }
        facts.push(developers);
    }
    match (&game.coming_soon, game.released) {
        (Some(when), _) => facts.push(format!(
            "{}: {}",
            lang.pick("Çıkış", "Release"),
            escape_markdown(when)
        )),
        (None, Some(released)) => facts.push(date(released, lang)),
        _ => {}
    }
    if game.early_access {
        facts.push(lang.pick("Erken Erişim", "Early access").to_string());
    }
    if !facts.is_empty() {
        lines.push(format!("-# {}", facts.join(" · ")));
    }
    let mut reception = Vec::new();
    if let Some(reviews) = &game.reviews {
        reception.push(format!(
            "**{}** ({})",
            escape_markdown(&reviews.label),
            lang.percent(reviews.percent)
        ));
    }
    if let Some(players) = game.players {
        reception.push(format!(
            "{} {}",
            compact(players, lang),
            lang.pick("anlık oyuncu", "playing now")
        ));
    }
    if !reception.is_empty() {
        lines.push(reception.join(" · "));
    }
    lines.join("\n")
}

/// Cuts a long description at a sentence end when possible.
fn short_description(description: &str) -> String {
    match split_preview(description, DESCRIPTION_PREVIEW) {
        Some((head, _)) if head.ends_with('.') => head.to_string(),
        Some((head, _)) => format!("{head}…"),
        None => crate::utils::truncate_chars(description, DESCRIPTION_LIMIT),
    }
}

/// Labelled lines of the collapsible section.
fn details(game: &Game, lang: Lang) -> String {
    let mut lines = Vec::new();
    if let Some(reviews) = &game.reviews {
        lines.push(format!(
            "**{}:** {}",
            lang.pick("İnceleme", "Reviews"),
            thousands(reviews.count, lang)
        ));
    }
    if !game.tags.is_empty() {
        lines.push(format!(
            "**{}:** {}",
            lang.pick("Tür", "Genre"),
            escape_markdown(&game.tags.join(", "))
        ));
    }
    if !game.platforms.is_empty() {
        lines.push(format!("**Platform:** {}", game.platforms.join(", ")));
    }
    if let Some(deck) = game.deck {
        lines.push(format!("**Steam Deck:** {deck}"));
    }
    lines.join("\n")
}

/// Lines of the price history that help a buyer: last discount, frequency, lowest price.
fn history_lines(h: &History, lang: Lang) -> String {
    let span = span_text(h.span, lang);
    let Some((at, pct)) = h.last_sale else {
        return lang.pick(
            format!("Son {span} hiç indirime girmedi"),
            format!("No discounts in the past {span}"),
        );
    };
    let count = match h.sales_last_year {
        0 => lang.pick("indirime girmedi", "no discounts").to_string(),
        1 => lang.pick("1 kez indirime girdi", "1 discount").to_string(),
        n => lang.pick(format!("{n} kez indirime girdi"), format!("{n} discounts")),
    };
    let (at, pct) = (date(at, lang), lang.percent(pct));
    let low = money(h.low_cents, h.dollars);
    lang.pick(
        format!(
            "**Son indirim:** {pct} ({at})\n**Son 1 yılda:** {count}\n**En düşük fiyat:** {low} (son {span})"
        ),
        format!(
            "**Last discount:** {pct} ({at})\n**Past year:** {count}\n**Lowest price:** {low} (past {span})"
        ),
    )
}

/// The price is the largest text, with the discount below.
fn price_block(game: &Game, now: i64, lang: Lang) -> Option<String> {
    if game.free {
        return Some(lang.pick("# Ücretsiz", "# Free").to_string());
    }
    let price = game.price.as_ref()?;
    let mut lines = vec![format!("# {}", price.formatted)];
    if price.discount > 0 {
        let mut deal = format!(
            "**{} {}**",
            lang.percent(price.discount),
            lang.pick("indirim", "off")
        );
        if let Some(original) = &price.original {
            deal = format!("~~{original}~~ {deal}");
        }
        if let Some(ends) = price.ends_at.filter(|t| *t > now) {
            deal.push_str(&lang.pick(
                format!(" · <t:{ends}:R> bitiyor"),
                format!(" · ends <t:{ends}:R>"),
            ));
        }
        lines.push(deal);
    }
    Some(lines.join("\n"))
}

/// Period covered by the history, ready to follow "son" / "past": "2 yılda", "8 ayda"; "2 years",
/// "8 months", "year".
fn span_text(span: i64, lang: Lang) -> String {
    let months = (span as f64 / (YEAR as f64 / 12.0)).round().max(1.0) as i64;
    let (count, turkish, english) = if months >= 12 {
        ((months as f64 / 12.0).round() as i64, "yılda", "year")
    } else {
        (months, "ayda", "month")
    };
    match (lang, count) {
        (Lang::Tr, _) => format!("{count} {turkish}"),
        (Lang::En, 1) => english.to_string(),
        (Lang::En, _) => format!("{count} {english}s"),
    }
}

fn money(cents: u64, dollars: bool) -> String {
    let amount = format!("{}.{:02}", cents / 100, cents % 100);
    if dollars {
        format!("${amount}")
    } else {
        amount
    }
}

/// Abbreviated number that fits beside the thumbnail: 3.320, 28,5 B, 288 B, 1,2 Mn;
/// 3,320, 28.5K, 288K, 1.2M in English.
fn compact(value: u64, lang: Lang) -> String {
    let scaled = |divisor: f64, unit: &str| {
        let v = value as f64 / divisor;
        let text = if v < 100.0 {
            let text = format!("{v:.1}");
            text.trim_end_matches(".0")
                .replace('.', lang.pick(",", "."))
        } else {
            thousands(v.round() as u64, lang)
        };
        format!("{text}{unit}")
    };
    match value {
        0..10_000 => thousands(value, lang),
        10_000..999_500 => scaled(1_000.0, lang.pick(" B", "K")),
        _ => scaled(1_000_000.0, lang.pick(" Mn", "M")),
    }
}

/// 288890 → "288.890" in Turkish, "288,890" in English.
pub(super) fn thousands(value: u64, lang: Lang) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(lang.pick('.', ','));
        }
        out.push(digit);
    }
    out
}

/// Unix seconds → "24 Kas 2026" / "24 Nov 2026" (Turkish time).
pub(super) fn date(unix: i64, lang: Lang) -> String {
    let months = lang.pick(
        [
            "Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara",
        ],
        [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ],
    );
    let offset = time::UtcOffset::from_hms(3, 0, 0).unwrap_or(time::UtcOffset::UTC);
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(at) => {
            let at = at.to_offset(offset);
            format!(
                "{} {} {}",
                at.day(),
                months[usize::from(u8::from(at.month()) - 1)],
                at.year()
            )
        }
        Err(_) => String::new(),
    }
}

// Search (`/steam` command)

/// Store search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub appid: u64,
    pub name: String,
    /// "$8.25", "Free", or `None` without a price (unreleased).
    pub price: Option<String>,
}

impl SearchHit {
    /// Discord autocomplete line (at most 100 characters).
    pub fn label(&self) -> String {
        let name = crate::utils::truncate_chars(&self.name, 80);
        match &self.price {
            Some(price) => format!("{name} · {price}"),
            None => name,
        }
    }
}

/// Steam store search (games/apps only; packages and bundles are skipped).
pub async fn search(
    client: &reqwest::Client,
    term: &str,
    lang: Lang,
) -> Result<Vec<SearchHit>, String> {
    let url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&l={}&cc={COUNTRY}",
        urlencoding::encode(term.trim()),
        api_language(lang)
    );
    let body: Value = super::get_json(client, &url).await?;
    Ok(read_search(&body, lang))
}

fn read_search(body: &Value, lang: Lang) -> Vec<SearchHit> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"].as_str() == Some("app"))
        .filter_map(|item| {
            let price = &item["price"];
            let price = match price["final"].as_u64() {
                Some(0) => Some(lang.pick("Ücretsiz", "Free").to_string()),
                Some(cents) => Some(money(cents, price["currency"].as_str() == Some("USD"))),
                None => None,
            };
            Some(SearchHit {
                appid: item["id"].as_u64()?,
                name: item["name"].as_str()?.to_string(),
                price,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample shortened from a real `GetItems` response (Cyberpunk 2077, Turkey, discounted).
    const DISCOUNTED_ITEM: &str = r#"{
        "item_type": 0, "id": 1091500, "success": 1, "visible": true,
        "name": "Cyberpunk 2077", "appid": 1091500, "type": 0,
        "tagids": [4182, 1742, 3942, 19],
        "reviews": { "summary_filtered": {
            "review_count": 812345, "percent_positive": 86, "review_score": 8,
            "review_score_label": "Çok Olumlu" } },
        "basic_info": {
            "short_description": "Cyberpunk 2077, Night City&#39;de geçen bir aksiyon RYO.",
            "developers": [{ "name": "CD PROJEKT RED" }]
        },
        "assets": {
            "asset_url_format": "steam/apps/1091500/${FILENAME}?t=1",
            "library_capsule": "library_600x900.jpg",
            "library_capsule_2x": "library_600x900_2x.jpg"
        },
        "release": { "steam_release_date": 1607558400 },
        "platforms": { "windows": true, "steam_deck_compat_category": 3 },
        "best_purchase_option": {
            "final_price_in_cents": "1349", "original_price_in_cents": "4499",
            "formatted_final_price": "$13.49", "formatted_original_price": "$44.99",
            "discount_pct": 70,
            "active_discounts": [{ "discount_amount": "3150", "discount_end_date": 1796950800 }]
        }
    }"#;

    /// Sample shortened from the proxy output of a real SteamDB `GetPriceHistory` (Hades, cc=tr).
    const HISTORY: &str = "URL Source: https://steamdb.info/api/GetPriceHistory/?appid=1145360&cc=tr\nContent-Type: text/html\n\nMarkdown Content:\n{\"success\":true,\"data\":{\"history\":[{\"x\":1734026546000,\"y\":3.3,\"f\":\"$3.30\",\"d\":60},{\"x\":1734544957000,\"y\":8.25,\"f\":\"$8.25\",\"d\":0},{\"x\":1750958450000,\"y\":2.8,\"f\":\"$2.80\",\"d\":66},{\"x\":1750967873000,\"y\":2.8,\"f\":\"$2.80\",\"d\":66},{\"x\":1752148800000,\"y\":8.25,\"f\":\"$8.25\",\"d\":0},{\"x\":1758117600000,\"y\":2.06,\"f\":\"$2.06\",\"d\":75},{\"x\":1758808800000,\"y\":8.25,\"f\":\"$8.25\",\"d\":0},{\"x\":1795741503000,\"y\":2.06,\"f\":\"$2.06\",\"d\":75},{\"x\":1796346303000,\"y\":8.25,\"f\":\"$8.25\",\"d\":0}],\"sales\":{}}}";

    const NOW: i64 = 1_796_900_000;

    fn tags() -> Vec<(u64, String)> {
        vec![
            (19, "Aksiyon".into()),
            (1742, "Hikâye Odaklı".into()),
            (3942, "Bilimkurgu".into()),
            (4182, "Tek Oyunculu".into()),
        ]
    }

    fn texts(card: &CustomCard) -> String {
        fn walk(value: &Value, out: &mut String) {
            if let Some(content) = value["content"].as_str() {
                out.push_str(content);
                out.push('\n');
            }
            for key in ["components", "items"] {
                for child in value[key].as_array().into_iter().flatten() {
                    walk(child, out);
                }
            }
        }
        let mut out = String::new();
        for component in &card.components {
            walk(component, &mut out);
        }
        out
    }

    #[test]
    fn store_item_is_read_with_turkish_labels_and_discount() {
        let item: Value = serde_json::from_str(DISCOUNTED_ITEM).unwrap();
        let game = read_item(&item, &tags(), Lang::Tr).unwrap();
        assert_eq!(game.appid, 1091500);
        assert_eq!(game.developers, vec!["CD PROJEKT RED"]);
        assert_eq!(
            game.tags,
            vec!["Tek Oyunculu", "Hikâye Odaklı", "Bilimkurgu"]
        );
        assert_eq!(
            game.description.as_deref(),
            Some("Cyberpunk 2077, Night City'de geçen bir aksiyon RYO.")
        );
        let price = game.price.unwrap();
        assert_eq!((price.cents, price.discount), (1349, 70));
        assert_eq!(price.original.as_deref(), Some("$44.99"));
        assert_eq!(price.ends_at, Some(1796950800));
        assert_eq!(game.deck, Some("doğrulandı"));
        assert_eq!(game.platforms, vec!["Windows"]);
        assert_eq!(
            game.capsule.as_deref(),
            Some(
                "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/1091500/library_600x900_2x.jpg?t=1"
            )
        );
        assert_eq!(game.reviews.unwrap().label, "Çok Olumlu");
    }

    #[test]
    fn failed_store_item_is_not_a_game() {
        assert!(read_item(&json!({"success": 2, "appid": 5}), &[], Lang::Tr).is_none());
    }

    #[test]
    fn history_gives_lowest_price_and_sale_frequency() {
        let h = read_history(HISTORY, NOW, None).unwrap();
        assert_eq!(h.points.len(), 8, "repeated identical entries are merged");
        assert_eq!(h.low_cents, 206);
        assert_eq!(h.sales_last_year, 1);
        assert_eq!(h.last_sale, Some((1_795_741_503, 75)));
        assert!(h.dollars);
        assert_eq!(span_text(h.span, Lang::Tr), "2 yılda");
    }

    #[test]
    fn live_price_extends_a_stale_history() {
        let stale = read_history(HISTORY, NOW, None).unwrap();
        let sale = Price {
            cents: 330,
            discount: 60,
            ..Price::default()
        };
        let h = read_history(HISTORY, NOW, Some(&sale)).unwrap();
        assert_eq!(h.points.len(), stale.points.len() + 1);
        assert_eq!(
            *h.points.last().unwrap(),
            PricePoint {
                at: NOW,
                cents: 330,
                discount: 60
            }
        );
        assert_eq!(h.sales_last_year, stale.sales_last_year + 1);
        // The current price is not appended if it equals the last entry of the history.
        let full = Price {
            cents: 825,
            discount: 0,
            ..Price::default()
        };
        assert_eq!(
            read_history(HISTORY, NOW, Some(&full))
                .unwrap()
                .points
                .len(),
            stale.points.len()
        );
    }

    #[test]
    fn proxy_errors_and_empty_history_are_ignored() {
        assert!(read_history("Upstream returned 403", NOW, None).is_none());
        assert!(read_history("{\"success\":false,\"error\":\"No data.\"}", NOW, None).is_none());
    }

    #[test]
    fn card_puts_price_first_and_tells_when_it_is_the_lowest() {
        let item: Value = serde_json::from_str(DISCOUNTED_ITEM).unwrap();
        let mut game = read_item(&item, &tags(), Lang::Tr).unwrap();
        game.players = Some(23_456);
        // The history is Hades's: lowest $2.06; Cyberpunk's $13.49 is not the lowest.
        let h = read_history(HISTORY, NOW, None).unwrap();
        let card = build_card(&game, Some(&h), NOW, Lang::Tr);
        let all = texts(&card);
        assert!(all.starts_with("## Cyberpunk 2077\n-# CD PROJEKT RED · 10 Ara 2020\n**Çok Olumlu** (%86) · 23,5 B anlık oyuncu\nCyberpunk 2077, Night"), "{all}");
        assert!(all.contains("# $13.49\n~~$44.99~~ **%70 indirim** · <t:1796950800:R> bitiyor\n**Son indirim:** %75 (27 Kas 2026)\n**Son 1 yılda:** 1 kez indirime girdi\n**En düşük fiyat:** $2.06 (son 2 yılda)\n**İnceleme:** 812.345\n**Tür:** Tek Oyunculu, Hikâye Odaklı, Bilimkurgu\n**Platform:** Windows\n**Steam Deck:** doğrulandı"), "{all}");

        let never = History {
            last_sale: None,
            ..h
        };
        assert_eq!(
            history_lines(&never, Lang::Tr),
            "Son 2 yılda hiç indirime girmedi"
        );
    }

    #[test]
    fn english_card_has_english_labels() {
        let raw = DISCOUNTED_ITEM
            .replace("Çok Olumlu", "Very Positive")
            .replace("Night City&#39;de geçen bir aksiyon RYO.", "an action RPG.");
        let item: Value = serde_json::from_str(&raw).unwrap();
        let mut game = read_item(&item, &[(19, "Action".into())], Lang::En).unwrap();
        game.players = Some(23_456);
        let h = read_history(HISTORY, NOW, None).unwrap();
        let card = build_card(&game, Some(&h), NOW, Lang::En);
        let all = texts(&card);
        assert!(all.starts_with("## Cyberpunk 2077\n-# CD PROJEKT RED · 10 Dec 2020\n**Very Positive** (86%) · 23.5K playing now\n"), "{all}");
        assert!(all.contains("# $13.49\n~~$44.99~~ **70% off** · ends <t:1796950800:R>\n**Last discount:** 75% (27 Nov 2026)\n**Past year:** 1 discount\n**Lowest price:** $2.06 (past 2 years)\n**Reviews:** 812,345\n**Genre:** Action\n**Platform:** Windows\n**Steam Deck:** verified"), "{all}");
        let json = Value::Array(card.components).to_string();
        assert!(!json.contains(|c| "çğıöşüÇĞİÖŞÜ".contains(c)), "{json}");
        assert_eq!(span_text(YEAR, Lang::En), "year");
        assert_eq!(span_text(200 * 86_400, Lang::En), "7 months");
        assert_eq!(compact(288_890, Lang::En), "289K");
        assert_eq!(compact(10_022_580, Lang::En), "10M");
    }

    #[test]
    fn sale_history_sits_in_the_details() {
        let item: Value = serde_json::from_str(DISCOUNTED_ITEM).unwrap();
        let game = read_item(&item, &tags(), Lang::Tr).unwrap();
        let h = read_history(HISTORY, NOW, None).unwrap();
        let card = build_card(&game, Some(&h), NOW, Lang::Tr);
        let details = &card.components[card.components.len() - 3];
        assert_eq!(details["items"][0]["label"], "Fiyat geçmişi");
        assert_eq!(
            card.components[card.components.len() - 2]["items"][0]["label"],
            "Oyun detayları"
        );
        assert_eq!(details["type"], super::super::components::COLLAPSIBLE);
        let inside = details["items"][0]["components"][0]["content"].as_str();
        assert!(inside.unwrap().starts_with("**Son indirim:**"));
    }

    #[test]
    fn card_without_history_or_price_still_renders() {
        let game = Game {
            appid: 730,
            name: "Counter-Strike 2".into(),
            free: true,
            ..Game::default()
        };
        let card = build_card(&game, None, NOW, Lang::Tr);
        assert!(texts(&card).contains("# Ücretsiz"));

        let upcoming = Game {
            appid: 1,
            name: "Yeni Oyun".into(),
            coming_soon: Some("2027".into()),
            ..Game::default()
        };
        let all = texts(&build_card(&upcoming, None, NOW, Lang::Tr));
        assert!(all.contains("-# Çıkış: 2027"));
        assert!(!all.contains("# $"));
    }

    #[test]
    fn long_description_is_cut_at_a_sentence() {
        let first = format!("{}.", "a ".repeat(50).trim_end());
        assert_eq!(
            short_description(&format!("{first} {}", "b ".repeat(90))),
            first
        );
        assert_eq!(short_description("Kısa açıklama."), "Kısa açıklama.");
        let unbroken = short_description(&"kelime ".repeat(40));
        assert!(unbroken.ends_with("kelime…"), "{unbroken}");
    }

    #[test]
    fn search_keeps_apps_and_formats_prices() {
        let body = json!({"items": [
            {"type": "app", "id": 1145360, "name": "Hades", "price": {"currency": "USD", "initial": 825, "final": 825}},
            {"type": "sub", "id": 9, "name": "Paket"},
            {"type": "app", "id": 2, "name": "Yakında Çıkacak"}
        ]});
        let hits = read_search(&body, Lang::Tr);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].label(), "Hades · $8.25");
        assert_eq!(hits[1].label(), "Yakında Çıkacak");
    }

    #[test]
    fn numbers_and_dates_read_turkish() {
        assert_eq!(thousands(288_890, Lang::Tr), "288.890");
        assert_eq!(thousands(999, Lang::Tr), "999");
        assert_eq!(compact(3_320, Lang::Tr), "3.320");
        assert_eq!(compact(28_456, Lang::Tr), "28,5 B");
        assert_eq!(compact(30_000, Lang::Tr), "30 B");
        assert_eq!(compact(288_890, Lang::Tr), "289 B");
        assert_eq!(compact(10_022_580, Lang::Tr), "10 Mn");
        assert_eq!(compact(1_234_567, Lang::Tr), "1,2 Mn");
        assert_eq!(thousands(1_000_000, Lang::Tr), "1.000.000");
        assert_eq!(date(1_600_353_507, Lang::Tr), "17 Eyl 2020");
        assert_eq!(span_text(200 * 86_400, Lang::Tr), "7 ayda");
        assert_eq!(span_text(800 * 86_400, Lang::Tr), "2 yılda");
        assert_eq!(app_id("https://store.steampowered.com/app/730/"), Some(730));
    }

    /// With `STEAM_OUT=<folder>` the card JSON is written there (for visual review).
    #[tokio::test]
    #[ignore = "requires live Steam/SteamDB access; run explicitly"]
    async fn live_steam_cards() {
        let client = reqwest::Client::new();
        for appid in [1145360, 1091500, 730, 1086940] {
            let parsed = ParsedPost {
                platform: Platform::Steam,
                is_spoiler: false,
                user_comment: None,
                original_url: store_url(appid),
            };
            let mut post = fetch(&client, &parsed, Lang::Tr).await.expect("Steam card");
            if needs_enrichment(&post) {
                println!("{appid}: history pending, the card will be updated later");
                if let Some(enriched) = enrich(&client, &post, Lang::Tr).await {
                    post = enriched;
                }
            }
            let card = post.custom_card.expect("card");
            println!("{appid}:\n{}", texts(&card));
            if let Ok(dir) = std::env::var("STEAM_OUT") {
                std::fs::write(
                    format!("{dir}/{appid}.json"),
                    serde_json::to_string_pretty(&card.components).unwrap(),
                )
                .unwrap();
            }
        }
        assert!(!search(&client, "hades", Lang::Tr).await.unwrap().is_empty());
    }
}
