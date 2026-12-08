//! Steam oyun kartı. Mağaza, topluluk ve SteamDB `/app/{id}` bağlantıları aynı karta çıkar
//! (haber/duyuru bağlantıları [`super::steam_news`]'a gider);
//! `/steam` komutu da aramadan sonra bu kartı kullanır.
//!
//! Veri (hepsi paralel, Türkiye mağazası ve Türkçe):
//! - `IStoreBrowseService/GetItems`: ad, açıklama, geliştirici, çıkış, platform, Steam Deck,
//!   inceleme özeti, görseller, güncel fiyat ve indirimin bitişi. Anahtarsız, tek istek.
//! - `IStoreService/GetTagList`: etiket adları (süreç boyunca bir kez çekilir).
//! - `ISteamUserStats/GetNumberOfCurrentPlayers`: şu an oynayan.
//! - SteamDB `GetPriceHistory` (datacat vekiliyle; SteamDB botlara 403 döner): fiyat geçmişi.
//!   Grafik, en düşük fiyat ve indirim sıklığı buradan çıkar. Gelmezse kart grafiksiz gider.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{OnceCell, watch};

use super::components::{MEDIA_GALLERY, link_button, row, section, separator, text, thumbnail};
use super::render::escape_markdown;
use super::steam_chart::{self, PricePoint};
use super::{Author, BuiltinPost, CardFile, CustomCard};
use crate::converters::parser::{ParsedPost, Platform};

/// Steam'in mağaza mavisi.
pub(super) const STEAM_BLUE: u32 = 0x66C0F4;
const COUNTRY: &str = "TR";
const LANGUAGE: &str = "turkish";
const ASSET_BASE: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";
const CHART_FILE: &str = "steam-fiyat-gecmisi.png";
/// Kart geçmişi en çok bu kadar bekler; gelmezse grafiksiz gider ve geçmiş gelince aynı mesaj
/// düzenlenir ([`enrich`]).
const HISTORY_FIRST_WAIT: Duration = Duration::from_millis(2_500);
/// Tek geçmiş isteğinin süresi. Datacat engellenen isteği tarayıcı kotası için 60 sn'ye kadar
/// sırada bekletir; daha kısa zaman aşımı isteği yarıda keser (vekil logunda "Canceled") ve
/// kotayı boşa harcar.
const HISTORY_TIMEOUT: Duration = Duration::from_secs(75);
/// Geçmişin süreç içinde tutulduğu süre; yeni bir indirim en geç bu kadar sonra en düşük
/// fiyat hesabına girer (güncel fiyat zaten canlıdır).
const HISTORY_TTL: Duration = Duration::from_secs(3 * 3600);
const HISTORY_RETRY_AFTER: Duration = Duration::from_secs(600);
const DESCRIPTION_LIMIT: usize = 320;
const MAX_TAGS: usize = 3;
const MAX_DEVELOPERS: usize = 2;
const YEAR: i64 = 365 * 86_400;
/// Tür değil içerik uyarısı olan etiketler (Çıplaklık, Cinsel İçerik, Vahşet, Şiddet):
/// tür satırında yer kaplamasın.
const CONTENT_TAGS: [u64; 4] = [6650, 12095, 4345, 4667];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Game {
    appid: u64,
    name: String,
    description: Option<String>,
    developers: Vec<String>,
    /// Unix saniye.
    released: Option<i64>,
    /// Çıkmamış oyunda mağazanın yazdığı tarih ("2027", "Yakında").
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
    /// İndirimin bittiği an (unix saniye).
    ends_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reviews {
    percent: u8,
    count: u64,
    label: String,
}

/// Fiyat geçmişinden çıkan alıcı bilgisi.
#[derive(Debug, Clone, PartialEq, Eq)]
struct History {
    points: Vec<PricePoint>,
    /// Geçmişin kapsadığı süre (saniye): "son 2 yılın en düşüğü".
    span: i64,
    low_cents: u64,
    low_discount: u8,
    /// En düşük fiyatın en son görüldüğü an.
    low_at: i64,
    /// Son 12 ayda başlayan indirim sayısı.
    sales_last_year: usize,
    /// Son indirimin başladığı an ve oranı.
    last_sale: Option<(i64, u8)>,
    /// Tutar yazısı: `$` ile mi yazılıyor (Türkiye mağazası ABD doları kullanır).
    dollars: bool,
}

pub async fn fetch(client: &reqwest::Client, parsed: &ParsedPost) -> Result<BuiltinPost, String> {
    if let Some(news) = super::steam_news::NewsLink::from_url(&parsed.original_url) {
        return super::steam_news::fetch(client, parsed, news).await;
    }
    let appid = app_id(&parsed.original_url).ok_or("Steam uygulama kimliği okunamadı")?;
    // Önbellekteki geçmiş hemen gelir; yoksa istek ancak oyunun fiyatı görülünce başlar
    // (ücretsiz/çıkmamış oyun vekilin paylaşımlı kotasından yemesin).
    let (item, players, tags) = tokio::join!(
        store_item(client, appid),
        current_players(client, appid),
        tag_names(client),
    );
    let item = item?;
    let mut game = read_item(&item, tags.unwrap_or(&[])).ok_or("Steam oyunu bulunamadı")?;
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
    post.custom_card = Some(build_card(&game, history.as_ref(), now));
    Ok(post)
}

/// `https://store.steampowered.com/app/{id}/` → id.
fn app_id(url: &str) -> Option<u64> {
    url.split("/app/").nth(1)?.split('/').next()?.parse().ok()
}

pub(super) fn store_url(appid: u64) -> String {
    format!("https://store.steampowered.com/app/{appid}/")
}

pub(super) async fn store_item(client: &reqwest::Client, appid: u64) -> Result<Value, String> {
    let input = json!({
        "ids": [{ "appid": appid }],
        "context": { "language": LANGUAGE, "country_code": COUNTRY },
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
        .ok_or_else(|| "Steam boş yanıt döndü".to_string())
}

async fn current_players(client: &reqwest::Client, appid: u64) -> Option<u64> {
    let url = format!(
        "https://api.steampowered.com/ISteamUserStats/GetNumberOfCurrentPlayers/v1/?appid={appid}"
    );
    let body: Value = super::get_json(client, &url).await.ok()?;
    (body["response"]["result"].as_u64() == Some(1))
        .then(|| body["response"]["player_count"].as_u64())
        .flatten()
        .filter(|count| *count > 0)
}

/// Başarılı fiyat geçmişleri: SteamDB'yi her kartta yormamak ve engelli dönemleri atlatmak için.
/// Güncel fiyat her seferinde Steam'den gelir ve grafiğin sonuna eklenir ([`with_live_price`]).
static HISTORIES: LazyLock<moka::sync::Cache<u64, Arc<str>>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(256)
        .time_to_live(HISTORY_TTL)
        .build()
});

/// Geçmişi alınamayan oyunlar: kısa süre yeniden denenmez (vekilin tarayıcı kotası ve CPU payı
/// paylaşımlıdır; aynı oyunun art arda kartları SteamDB'yi yeniden yoklamasın).
static HISTORY_FAILURES: LazyLock<moka::sync::Cache<u64, ()>> = LazyLock::new(|| {
    moka::sync::Cache::builder()
        .max_capacity(256)
        .time_to_live(HISTORY_RETRY_AFTER)
        .build()
});

/// Süren geçmiş istekleri (oyun başına tek): kart ve sonraki düzenleme aynı sonucu bekler.
/// `None` henüz sürüyor, `Some(None)` alınamadı.
type HistoryResult = Option<Option<Arc<str>>>;
static IN_FLIGHT: LazyLock<moka::sync::Cache<u64, watch::Receiver<HistoryResult>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(256)
            .time_to_live(HISTORY_TIMEOUT + Duration::from_secs(15))
            .build()
    });

/// Geçmişin sonucunu veren alıcı: önbellekteyse hazır, değilse arka planda tek istek başlatır.
/// İstek kartın beklemesinden bağımsız sürer: kart grafiksiz gitse de bağlantı kesilmez.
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

/// Geçmişi en çok `wait` kadar bekler.
async fn price_history(client: &reqwest::Client, appid: u64, wait: Duration) -> Option<Arc<str>> {
    let mut receiver = history_receiver(client, appid);
    let ready = tokio::time::timeout(wait, receiver.wait_for(Option::is_some)).await;
    ready.ok()?.ok()?.clone().flatten()
}

/// SteamDB'nin fiyat geçmişi JSON'u, vekilin `Markdown Content:` sarmalıyla. Tek istek, yalın mod:
/// SteamDB engellerse vekil kendisi tarayıcıya geçer (kotayı sırada bekler); burada yeniden
/// denenmez, çünkü her deneme aynı paylaşımlı kotadan yer.
async fn request_history(client: &reqwest::Client, appid: u64) -> Option<Arc<str>> {
    let url = format!(
        "{}https://steamdb.info/api/GetPriceHistory/?appid={appid}&cc={}",
        super::DATACAT,
        COUNTRY.to_ascii_lowercase()
    );
    match super::get_text_with_timeout(client, &url, HISTORY_TIMEOUT, &[("x-render", "off")]).await
    {
        Ok(body) if body.contains("\"success\":true") => Some(Arc::from(body)),
        // "No data." (ücretsiz ya da hiç satılmamış) ya da vekilin döndürdüğü başka sayfa.
        Ok(_) => None,
        Err(err) => {
            tracing::debug!("SteamDB fiyat geçmişi alınamadı ({appid}): {err}");
            None
        }
    }
}

/// Kart geçmiş beklenirken grafiksiz gittiyse ve istek hâlâ sürüyorsa kart sonradan güncellenir.
pub(super) fn needs_enrichment(post: &BuiltinPost) -> bool {
    let Some(card) = &post.custom_card else {
        return false;
    };
    card.files.is_empty()
        && super::steam_news::NewsLink::from_url(&post.url).is_none()
        && app_id(&post.url)
            .is_some_and(|appid| IN_FLIGHT.contains_key(&appid) || HISTORIES.contains_key(&appid))
}

/// Süren geçmiş isteğini bekler; geçmiş geldiyse kartı (önbellekten, grafikli) yeniden kurar.
/// Yenile her kartta çağırır: grafiği olan ya da haber kartı yeniden çekilmez.
pub(super) async fn enrich(client: &reqwest::Client, post: &BuiltinPost) -> Option<BuiltinPost> {
    if !needs_enrichment(post) {
        return None;
    }
    let appid = app_id(&post.url)?;
    // İstek kart gönderilirken bitmiş olabilir: o zaman geçmiş zaten önbellektedir.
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
    let rebuilt = fetch(client, &parsed).await.ok()?;
    rebuilt
        .custom_card
        .as_ref()
        .is_some_and(|card| !card.files.is_empty())
        .then_some(rebuilt)
}

/// Önbellekteki geçmişin son kaydı güncel fiyattan farklıysa (indirim sonradan başladı ya da
/// bitti) güncel fiyat şimdiki an olarak eklenir: grafik ve metin aynı fiyatı söyler.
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

static TAGS: OnceCell<Vec<(u64, String)>> = OnceCell::const_new();

/// Türkçe etiket adları. Hata önbelleğe yazılmaz; sonraki kart yeniden dener.
async fn tag_names(client: &reqwest::Client) -> Option<&'static [(u64, String)]> {
    TAGS.get_or_try_init(|| async {
        let url = format!(
            "https://api.steampowered.com/IStoreService/GetTagList/v1/?language={LANGUAGE}"
        );
        let body: Value = super::get_json(client, &url).await?;
        let tags: Vec<(u64, String)> = body["response"]["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tag| Some((tag["tagid"].as_u64()?, tag["name"].as_str()?.to_string())))
            .collect();
        if tags.is_empty() {
            Err("Steam etiket listesi boş".to_string())
        } else {
            Ok(tags)
        }
    })
    .await
    .map(Vec::as_slice)
    .ok()
}

fn read_item(item: &Value, tag_names: &[(u64, String)]) -> Option<Game> {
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
                .or_else(|| release["steam_release_date"].as_i64().map(date))
                .unwrap_or_else(|| "Yakında".to_string())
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
        Some(3) => Some("doğrulandı"),
        Some(2) => Some("oynanabilir"),
        Some(1) => Some("desteklenmiyor"),
        _ => None,
    };

    let assets = &item["assets"];
    let capsule = assets["asset_url_format"].as_str().and_then(|format| {
        // Kareye en yakın kapak (374×448) küçük resimde posterden az yer kaplar.
        let file = assets["hero_capsule"]
            .as_str()
            .or_else(|| assets["library_capsule_2x"].as_str())
            .or_else(|| assets["library_capsule"].as_str())
            .or_else(|| assets["main_capsule"].as_str())?;
        Some(format!(
            "{ASSET_BASE}{}",
            format.replace("${FILENAME}", file)
        ))
    });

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
        capsule,
    })
}

/// `live`: Steam'in güncel fiyatı; geçmişin son kaydından farklıysa şimdiki an olarak eklenir
/// (önbellekteki geçmiş eskimiş olabilir), en düşük ve indirim sayısı onunla hesaplanır.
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
    let mut points = steam_chart::merge(&points);
    if let Some(price) = live {
        with_live_price(&mut points, price, now);
    }
    let first = points.first()?;
    let low = points
        .iter()
        .filter(|p| p.cents > 0)
        .min_by_key(|p| p.cents)?;
    let low_at = points
        .iter()
        .filter(|p| p.cents == low.cents)
        .map(|p| p.at)
        .max()?;
    let sale_starts: Vec<&PricePoint> = points
        .iter()
        .enumerate()
        .filter(|(index, p)| p.discount > 0 && (*index == 0 || points[index - 1].discount == 0))
        .map(|(_, p)| p)
        .collect();
    Some(History {
        span: now - first.at,
        low_cents: low.cents,
        low_discount: low.discount,
        low_at,
        sales_last_year: sale_starts.iter().filter(|p| p.at >= now - YEAR).count(),
        last_sale: sale_starts.last().map(|p| (p.at, p.discount)),
        dollars,
        points,
    })
}

fn build_card(game: &Game, history: Option<&History>, now: i64) -> CustomCard {
    let url = store_url(game.appid);
    // Başlık düz beyaz: bağlantıyı "Steam'de aç" butonu taşır. Hiyerarşi yalnızca iki başlık
    // boyutuyla: ad (`##`) ve fiyat (`#`); inceleme normal boy, etiketi kalın.
    let mut header = format!("## {}", escape_markdown(&game.name));
    let mut reception = Vec::new();
    if let Some(reviews) = &game.reviews {
        reception.push(format!(
            "**{}** %{}",
            escape_markdown(&reviews.label),
            reviews.percent
        ));
        reception.push(format!("{} inceleme", compact(reviews.count)));
    }
    if let Some(players) = game.players {
        reception.push(format!("{} oynuyor", compact(players)));
    }
    if !reception.is_empty() {
        header.push_str(&format!("\n{}", reception.join(" · ")));
    }
    // Künye tek satırda: kim yaptı, ne zaman, nerede oynanır.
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
        (Some(when), _) => facts.push(format!("Çıkış: {}", escape_markdown(when))),
        (None, Some(released)) => facts.push(date(released)),
        _ => {}
    }
    if !game.platforms.is_empty() {
        facts.push(game.platforms.join(", "));
    }
    if let Some(deck) = game.deck {
        facts.push(format!("Steam Deck {deck}"));
    }
    if !facts.is_empty() {
        header.push_str(&format!("\n-# {}", facts.join(" · ")));
    }
    let mut kinds: Vec<String> = Vec::new();
    if game.early_access {
        kinds.push("Erken Erişim".to_string());
    }
    kinds.extend(game.tags.iter().map(|t| escape_markdown(t)));
    if !kinds.is_empty() {
        header.push_str(&format!("\n{}", kinds.join(" · ")));
    }

    let mut components = vec![match &game.capsule {
        Some(capsule) => section(
            vec![text(header)],
            thumbnail(capsule, &format!("{} kapağı", game.name)),
        ),
        None => text(header),
    }];
    if let Some(description) = &game.description {
        components.push(text(escape_markdown(&crate::utils::truncate_chars(
            description,
            DESCRIPTION_LIMIT,
        ))));
    }

    let mut files = Vec::new();
    if let Some(price) = price_block(game, history, now) {
        components.push(separator(true, 2));
        components.push(text(price));
        let chart = history.and_then(|h| {
            let dollars = h.dollars;
            // Çizim kütüphanesindeki beklenmedik bir panik kartı düşürmesin: grafiksiz gider.
            std::panic::catch_unwind(|| {
                steam_chart::render(&h.points, now, move |cents| money(cents, dollars))
            })
            .unwrap_or_else(|_| {
                tracing::warn!("Steam fiyat grafiği çizilemedi ({})", game.appid);
                None
            })
        });
        if let Some(png) = chart {
            components.push(json!({
                "type": MEDIA_GALLERY,
                "items": [{
                    "media": { "url": format!("attachment://{CHART_FILE}") },
                    "description": format!("{} fiyat geçmişi (Türkiye mağazası)", game.name),
                }],
            }));
            files.push(CardFile {
                name: CHART_FILE.to_string(),
                bytes: Arc::from(png),
            });
        }
    }

    components.push(separator(true, 1));
    components.push(row(vec![
        link_button("Steam'de aç", &url, None),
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
        files,
    }
}

/// Fiyat en büyük yazı; altında indirim ve geçmişten çıkan alım bilgisi.
fn price_block(game: &Game, history: Option<&History>, now: i64) -> Option<String> {
    if game.free {
        return Some("# Ücretsiz".to_string());
    }
    let price = game.price.as_ref()?;
    let mut lines = vec![format!("# {}", price.formatted)];

    // Hiç indirime girmemiş oyunda "en düşük fiyat" bilgi vermez.
    let at_low = history.is_some_and(|h| h.last_sale.is_some() && price.cents <= h.low_cents);
    let mut deal = Vec::new();
    if price.discount > 0 {
        let mut was = format!("**%{} indirim**", price.discount);
        if let Some(original) = &price.original {
            was = format!("~~{original}~~ {was}");
        }
        deal.push(was);
        if let Some(ends) = price.ends_at.filter(|t| *t > now) {
            deal.push(format!("<t:{ends}:R> bitiyor"));
        }
    }
    if let Some(h) = history.filter(|_| at_low) {
        deal.push(format!("**{} en düşüğü**", window(h.span)));
    }
    if !deal.is_empty() {
        lines.push(capitalize(&deal.join(" · ")));
    }

    if let Some(h) = history {
        let mut notes = Vec::new();
        if !at_low && h.last_sale.is_some() {
            let discount = if h.low_discount > 0 {
                format!("%{}, ", h.low_discount)
            } else {
                String::new()
            };
            notes.push(format!(
                "{} en düşüğü {} ({discount}{})",
                window(h.span),
                money(h.low_cents, h.dollars),
                date(h.low_at)
            ));
        }
        if price.discount == 0
            && let Some((at, pct)) = h.last_sale
            && (at, pct) != (h.low_at, h.low_discount)
        {
            notes.push(format!("son indirim %{pct} ({})", date(at)));
        }
        notes.push(match (h.sales_last_year, h.last_sale) {
            (_, None) => format!("{} hiç indirime girmedi", window_in(h.span)),
            (0, Some(_)) => "son 12 ayda indirime girmedi".to_string(),
            (n, Some(_)) => format!("son 12 ayda {n} indirim"),
        });
        lines.push(format!("-# {}", capitalize(&notes.join(" · "))));
    }
    Some(lines.join("\n"))
}

/// Geçmişin kapsadığı süre: (sayı, "yıl" | "ay").
fn span_parts(span: i64) -> (i64, &'static str) {
    let months = (span as f64 / (YEAR as f64 / 12.0)).round().max(1.0) as i64;
    if months >= 12 {
        ((months as f64 / 12.0).round() as i64, "yıl")
    } else {
        (months, "ay")
    }
}

/// "son 2 yılın" / "son 8 ayın".
fn window(span: i64) -> String {
    let (n, unit) = span_parts(span);
    format!("son {n} {unit}ın")
}

/// "son 2 yılda" / "son 8 ayda".
fn window_in(span: i64) -> String {
    let (n, unit) = span_parts(span);
    format!("son {n} {unit}da")
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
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

/// Satır küçük resmin yanına sığsın diye kısaltılmış sayı: 3.320, 28,5 B, 288 B, 1,2 Mn.
fn compact(value: u64) -> String {
    let scaled = |divisor: f64, unit: &str| {
        let v = value as f64 / divisor;
        if v < 100.0 {
            let text = format!("{v:.1}").replace('.', ",");
            format!("{} {unit}", text.trim_end_matches(",0"))
        } else {
            format!("{} {unit}", thousands(v.round() as u64))
        }
    };
    match value {
        0..10_000 => thousands(value),
        10_000..999_500 => scaled(1_000.0, "B"),
        _ => scaled(1_000_000.0, "Mn"),
    }
}

/// 288890 → "288.890".
pub(super) fn thousands(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push('.');
        }
        out.push(digit);
    }
    out
}

/// Unix saniye → "24 Kas 2026" (Türkiye saati).
pub(super) fn date(unix: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara",
    ];
    let offset = time::UtcOffset::from_hms(3, 0, 0).unwrap_or(time::UtcOffset::UTC);
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(at) => {
            let at = at.to_offset(offset);
            format!(
                "{} {} {}",
                at.day(),
                MONTHS[usize::from(u8::from(at.month()) - 1)],
                at.year()
            )
        }
        Err(_) => String::new(),
    }
}

// =====================================================================================
// ARAMA (`/steam` komutu)
// =====================================================================================

/// Mağaza araması sonucu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub appid: u64,
    pub name: String,
    /// "$8.25", "Ücretsiz" ya da fiyatsız (çıkmamış) için `None`.
    pub price: Option<String>,
}

impl SearchHit {
    /// Discord'un otomatik tamamlama satırı (en çok 100 karakter).
    pub fn label(&self) -> String {
        let name = crate::utils::truncate_chars(&self.name, 80);
        match &self.price {
            Some(price) => format!("{name} · {price}"),
            None => name,
        }
    }
}

/// Steam mağaza araması (yalnızca oyun/uygulama; paket ve paketlenmiş içerik atlanır).
pub async fn search(client: &reqwest::Client, term: &str) -> Result<Vec<SearchHit>, String> {
    let url = format!(
        "https://store.steampowered.com/api/storesearch/?term={}&l={LANGUAGE}&cc={COUNTRY}",
        urlencoding::encode(term.trim())
    );
    let body: Value = super::get_json(client, &url).await?;
    Ok(read_search(&body))
}

fn read_search(body: &Value) -> Vec<SearchHit> {
    body["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["type"].as_str() == Some("app"))
        .filter_map(|item| {
            let price = &item["price"];
            let price = match price["final"].as_u64() {
                Some(0) => Some("Ücretsiz".to_string()),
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

    /// Gerçek `GetItems` yanıtından (Cyberpunk 2077, Türkiye, indirimde) kısaltılmış örnek.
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

    /// Gerçek SteamDB `GetPriceHistory` (Hades, cc=tr) vekil çıktısından kısaltılmış örnek.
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
        let game = read_item(&item, &tags()).unwrap();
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
        assert!(read_item(&json!({"success": 2, "appid": 5}), &[]).is_none());
    }

    #[test]
    fn history_gives_lowest_price_and_sale_frequency() {
        let h = read_history(HISTORY, NOW, None).unwrap();
        assert_eq!(h.points.len(), 8, "art arda aynı kayıt birleşir");
        assert_eq!((h.low_cents, h.low_discount), (206, 75));
        assert_eq!(h.low_at, 1_795_741_503, "en düşüğün en son görüldüğü an");
        assert_eq!(h.sales_last_year, 1);
        assert_eq!(h.last_sale, Some((1_795_741_503, 75)));
        assert!(h.dollars);
        assert_eq!(window(h.span), "son 2 yılın");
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
        // Güncel fiyat geçmişin son kaydıyla aynıysa eklenmez.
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
        let mut game = read_item(&item, &tags()).unwrap();
        game.players = Some(23_456);
        // Geçmiş Hades'inki: en düşük $2.06; Cyberpunk $13.49 en düşükte değil.
        let h = read_history(HISTORY, NOW, None).unwrap();
        let card = build_card(&game, Some(&h), NOW);
        let all = texts(&card);
        assert!(all.starts_with("## Cyberpunk 2077\n**Çok Olumlu** %86 · 812 B inceleme · 23,5 B oynuyor\n-# CD PROJEKT RED · 10 Ara 2020 · Windows · Steam Deck doğrulandı\nTek Oyunculu · Hikâye Odaklı · Bilimkurgu\n"), "{all}");
        assert!(all.contains("# $13.49\n~~$44.99~~ **%70 indirim** · <t:1796950800:R> bitiyor\n-# Son 2 yılın en düşüğü $2.06 (%75, 27 Kas 2026) · son 12 ayda 1 indirim"), "{all}");
        assert_eq!(card.files.len(), 1);
        assert_eq!(card.files[0].name, CHART_FILE);
        assert!(
            serde_json::to_string(&card.components)
                .unwrap()
                .contains("attachment://steam-fiyat-gecmisi.png")
        );

        // Fiyat geçmişin en düşüğüne inince kart bunu kalın yazar.
        game.price.as_mut().unwrap().cents = 206;
        let all = texts(&build_card(&game, Some(&h), NOW));
        assert!(all.contains("~~$44.99~~ **%70 indirim** · <t:1796950800:R> bitiyor · **son 2 yılın en düşüğü**\n-# Son 12 ayda 1 indirim"), "{all}");
    }

    #[test]
    fn card_without_history_or_price_still_renders() {
        let game = Game {
            appid: 730,
            name: "Counter-Strike 2".into(),
            free: true,
            ..Game::default()
        };
        let card = build_card(&game, None, NOW);
        assert!(texts(&card).contains("# Ücretsiz"));
        assert!(card.files.is_empty());

        let upcoming = Game {
            appid: 1,
            name: "Yeni Oyun".into(),
            coming_soon: Some("2027".into()),
            ..Game::default()
        };
        let all = texts(&build_card(&upcoming, None, NOW));
        assert!(all.contains("-# Çıkış: 2027"));
        assert!(!all.contains("# $"));
    }

    #[test]
    fn search_keeps_apps_and_formats_prices() {
        let body = json!({"items": [
            {"type": "app", "id": 1145360, "name": "Hades", "price": {"currency": "USD", "initial": 825, "final": 825}},
            {"type": "sub", "id": 9, "name": "Paket"},
            {"type": "app", "id": 2, "name": "Yakında Çıkacak"}
        ]});
        let hits = read_search(&body);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].label(), "Hades · $8.25");
        assert_eq!(hits[1].label(), "Yakında Çıkacak");
    }

    #[test]
    fn numbers_and_dates_read_turkish() {
        assert_eq!(thousands(288_890), "288.890");
        assert_eq!(thousands(999), "999");
        assert_eq!(compact(3_320), "3.320");
        assert_eq!(compact(28_456), "28,5 B");
        assert_eq!(compact(30_000), "30 B");
        assert_eq!(compact(288_890), "289 B");
        assert_eq!(compact(10_022_580), "10 Mn");
        assert_eq!(compact(1_234_567), "1,2 Mn");
        assert_eq!(thousands(1_000_000), "1.000.000");
        assert_eq!(date(1_600_353_507), "17 Eyl 2020");
        assert_eq!(window(200 * 86_400), "son 7 ayın");
        assert_eq!(window_in(800 * 86_400), "son 2 yılda");
        assert_eq!(app_id("https://store.steampowered.com/app/730/"), Some(730));
    }

    /// `STEAM_OUT=<klasör>` verilirse kart JSON'u ve grafik oraya yazılır (görsel inceleme için).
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
            let mut post = fetch(&client, &parsed).await.expect("Steam kartı");
            if needs_enrichment(&post) {
                println!("{appid}: geçmiş bekleniyor, kart sonradan güncellenecek");
                if let Some(enriched) = enrich(&client, &post).await {
                    post = enriched;
                }
            }
            let card = post.custom_card.expect("kart");
            println!("{appid}:\n{}", texts(&card));
            if let Ok(dir) = std::env::var("STEAM_OUT") {
                std::fs::write(
                    format!("{dir}/{appid}.json"),
                    serde_json::to_string_pretty(&card.components).unwrap(),
                )
                .unwrap();
                for file in &card.files {
                    std::fs::write(format!("{dir}/{appid}-{}", file.name), &*file.bytes).unwrap();
                }
            }
        }
        assert!(!search(&client, "hades").await.unwrap().is_empty());
    }
}
