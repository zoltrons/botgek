//! Steam player counts: the cards of `/steamtop` (10 most played games) and `/steamplayers` (a
//! single game).
//!
//! Ranking, current count and 24-hour peak come from
//! `ISteamChartsService/GetGamesByConcurrentPlayers` (official, no key). The peaks of a single game
//! exist only on SteamDB's `/app/{id}/charts/` page (through the datacat proxy); without them the
//! card has just the current count.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::OnceCell;

use super::components::{container, link_button, row, section, text, thumbnail};
use super::render::escape_markdown;
use super::steam::{
    COUNTRY, HISTORY_TIMEOUT, STEAM_BLUE, api_language, capsule_url, cover_alt, current_players,
    store_item, thousands,
};
use super::v2::COMPONENTS_V2_FLAG;
use crate::locale::Lang;

const TOP_COUNT: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ranked {
    name: String,
    now: u64,
    peak: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Peaks {
    day: u64,
    all_time: u64,
    /// As SteamDB writes it ("12 April 2025"); the cache is shared by both languages.
    all_time_date: Option<String>,
}

/// Maximum time the command waits for SteamDB; the request goes on in the background.
const PEAKS_WAIT: Duration = Duration::from_secs(20);

/// SteamDB peaks (`None` if unavailable), one request per game, so repeated commands do not use up
/// the proxy's shared quota.
static PEAKS: LazyLock<moka::sync::Cache<u64, Arc<OnceCell<Option<Peaks>>>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(256)
            .time_to_live(Duration::from_secs(600))
            .build()
    });

/// Message body of the 10 most played games.
pub async fn top_message(client: &reqwest::Client, lang: Lang) -> Result<Value, String> {
    // Without `data_request` the response has no game names.
    let input = json!({
        "context": { "language": api_language(lang), "country_code": COUNTRY },
        "data_request": { "include_basic_info": true },
    });
    let url = format!(
        "https://api.steampowered.com/ISteamChartsService/GetGamesByConcurrentPlayers/v1/?input_json={}",
        urlencoding::encode(&input.to_string())
    );
    let body: Value = super::get_json(client, &url).await?;
    let games = read_top(&body);
    if games.is_empty() {
        return Err("Steam ranking is empty".into());
    }
    Ok(top_card(
        &games,
        body["response"]["last_update"].as_i64().filter(|t| *t > 0),
        lang,
    ))
}

/// Message body of a single game's player counts.
pub async fn game_message(
    client: &reqwest::Client,
    appid: u64,
    lang: Lang,
) -> Result<Value, String> {
    let (item, now, peaks) = tokio::join!(
        store_item(client, appid, lang),
        current_players(client, appid),
        peaks(client, appid),
    );
    let peaks = peaks.map(|peaks| with_live_players(peaks, now.unwrap_or(0)));
    let item = item?;
    let name = item["name"].as_str().ok_or("Steam game not found")?;
    if now.is_none() && peaks.is_none() {
        return Err(format!("no player count ({appid})"));
    }
    Ok(game_card(
        appid,
        name,
        capsule_url(&item["assets"]).as_deref(),
        now,
        peaks.as_ref(),
        lang,
    ))
}

fn read_top(body: &Value) -> Vec<Ranked> {
    body["response"]["ranks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|rank| {
            Some(Ranked {
                name: rank["item"]["name"].as_str()?.to_string(),
                now: rank["concurrent_in_game"].as_u64()?,
                peak: rank["peak_in_game"].as_u64()?,
            })
        })
        .take(TOP_COUNT)
        .collect()
}

async fn peaks(client: &reqwest::Client, appid: u64) -> Option<Peaks> {
    let cell = PEAKS.get_with(appid, Arc::default);
    let client = client.clone();
    // A separate task: the request is not cut off when the wait ends (see [`HISTORY_TIMEOUT`]) and
    // the next command uses its result.
    let request = tokio::spawn(async move {
        cell.get_or_init(|| request_peaks(&client, appid))
            .await
            .clone()
    });
    tokio::time::timeout(PEAKS_WAIT, request).await.ok()?.ok()?
}

async fn request_peaks(client: &reqwest::Client, appid: u64) -> Option<Peaks> {
    let url = format!("{}https://steamdb.info/app/{appid}/charts/", super::DATACAT);
    super::get_text_with_timeout(client, &url, HISTORY_TIMEOUT, &[("x-render", "off")])
        .await
        .inspect_err(|err| tracing::debug!("SteamDB peaks could not be fetched ({appid}): {err}"))
        .ok()
        .and_then(|page| read_peaks(&page))
}

/// If the cached peak is below the current count, the current count is the peak.
fn with_live_players(mut peaks: Peaks, now: u64) -> Peaks {
    peaks.day = peaks.day.max(now);
    if now > peaks.all_time {
        peaks.all_time = now;
        peaks.all_time_date = None;
    }
    peaks
}

/// The two items after "players right now". Further down the page has peaks with the same names for
/// Twitch viewers, so the order matters.
fn read_peaks(page: &str) -> Option<Peaks> {
    let mut lines = page
        .lines()
        .skip_while(|line| !line.contains("players right now"))
        .skip(1)
        .filter(|line| !line.trim().is_empty());
    let (day, _) = metric(lines.next()?, "24-hour peak")?;
    let (all_time, date) = metric(lines.next()?, "all-time peak")?;
    Some(Peaks {
        day,
        all_time,
        all_time_date: Some(date.to_string()),
    })
}

/// `* **54,240** all-time peak 12 May 2024` → (54240, "12 May 2024").
fn metric<'a>(line: &'a str, label: &str) -> Option<(u64, &'a str)> {
    let (_, rest) = line.split_once("**")?;
    let (number, rest) = rest.split_once("**")?;
    let rest = rest.trim().strip_prefix(label)?;
    Some((number.replace(',', "").parse().ok()?, rest.trim()))
}

/// "12 April 2025" → "12 Nis 2025" / "12 Apr 2025".
fn short_date(date: &str, lang: Lang) -> Option<String> {
    let mut parts = date.split_whitespace();
    let (day, month, year) = (parts.next()?, parts.next()?, parts.next()?);
    let english = month.get(..3)?;
    let turkish = match english {
        "Jan" => "Oca",
        "Feb" => "Şub",
        "Mar" => "Mar",
        "Apr" => "Nis",
        "May" => "May",
        "Jun" => "Haz",
        "Jul" => "Tem",
        "Aug" => "Ağu",
        "Sep" => "Eyl",
        "Oct" => "Eki",
        "Nov" => "Kas",
        "Dec" => "Ara",
        _ => return None,
    };
    let month = lang.pick(turkish, english);
    let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    (numeric(day) && numeric(year)).then(|| format!("{day} {month} {year}"))
}

fn top_card(games: &[Ranked], updated: Option<i64>, lang: Lang) -> Value {
    let peak = lang.pick("24 saatlik zirve", "24-hour peak");
    let list = games
        .iter()
        .enumerate()
        .map(|(index, game)| {
            format!(
                "**{}. {}** · {}\n-# {peak} {}",
                index + 1,
                escape_markdown(&game.name),
                thousands(game.now, lang),
                thousands(game.peak, lang)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut header = lang
        .pick(
            "## Steam'de en çok oynananlar\n-# Anlık oyuncu sayısı",
            "## Most played on Steam\n-# Players right now",
        )
        .to_string();
    if let Some(updated) = updated {
        header.push_str(&format!(" · <t:{updated}:R>"));
    }
    message(vec![
        text(header),
        text(list),
        row(vec![link_button(
            lang.pick("SteamDB listesi", "SteamDB charts"),
            "https://steamdb.info/charts/",
            None,
        )]),
    ])
}

fn game_card(
    appid: u64,
    name: &str,
    capsule: Option<&str>,
    now: Option<u64>,
    peaks: Option<&Peaks>,
    lang: Lang,
) -> Value {
    let mut header = format!("## {}", escape_markdown(name));
    if let Some(now) = now {
        header.push_str(&format!(
            "\n# {}\n{}",
            thousands(now, lang),
            lang.pick("anlık oyuncu", "playing now")
        ));
    }
    let body = match peaks {
        Some(peaks) => {
            let date = peaks
                .all_time_date
                .as_deref()
                .and_then(|date| short_date(date, lang))
                .map(|date| format!(" ({date})"))
                .unwrap_or_default();
            format!(
                "**{}:** {}\n**{}:** {}{date}",
                lang.pick("24 saatlik zirve", "24-hour peak"),
                thousands(peaks.day, lang),
                lang.pick("Tüm zamanların zirvesi", "All-time peak"),
                thousands(peaks.all_time, lang)
            )
        }
        None => lang
            .pick(
                "-# Zirveler şu an SteamDB'den alınamadı",
                "-# Peaks are not available from SteamDB right now",
            )
            .to_string(),
    };
    message(vec![
        match capsule {
            Some(capsule) => section(
                vec![text(header)],
                thumbnail(capsule, &cover_alt(name, lang)),
            ),
            None => text(header),
        },
        text(body),
        row(vec![link_button(
            "SteamDB",
            &format!("https://steamdb.info/app/{appid}/charts/"),
            None,
        )]),
    ])
}

fn message(children: Vec<Value>) -> Value {
    json!({
        "flags": COMPONENTS_V2_FLAG,
        "allowed_mentions": { "parse": [] },
        "components": [container(Some(STEAM_BLUE), children)],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sample shortened from the proxy output of the real SteamDB page `/app/1145360/charts/`.
    const PAGE: &str = "* **3,572** players right now\n* **6,094** 24-hour peak\n* **54,240** all-time peak 12 May 2024\n\n### Twitch\n\n* **86** 24-hour peak\n* **124,975** all-time peak";

    #[test]
    fn peaks_come_from_players_not_twitch_viewers() {
        assert_eq!(
            read_peaks(PAGE),
            Some(Peaks {
                day: 6_094,
                all_time: 54_240,
                all_time_date: Some("12 May 2024".into()),
            })
        );
        let twitch_only = PAGE.split_once("### Twitch").unwrap().1;
        assert_eq!(read_peaks(twitch_only), None);
        assert_eq!(
            short_date("12 April 2025", Lang::Tr).as_deref(),
            Some("12 Nis 2025")
        );
        assert_eq!(short_date("5 hours ago", Lang::Tr), None);
    }

    #[test]
    fn live_count_above_a_cached_peak_becomes_the_peak() {
        let peaks = read_peaks(PAGE).unwrap();
        assert_eq!(with_live_players(peaks.clone(), 100), peaks);
        let day = with_live_players(peaks.clone(), 7_000);
        assert_eq!((day.day, day.all_time), (7_000, 54_240));
        let record = with_live_players(peaks, 60_000);
        assert_eq!((record.day, record.all_time), (60_000, 60_000));
        assert_eq!(record.all_time_date, None);
    }

    #[test]
    fn top_lists_ten_games_with_their_peaks() {
        let rank = |n: u64| {
            json!({
                "rank": n, "appid": n, "item": { "name": format!("Oyun *{n}*") },
                "concurrent_in_game": 645_185, "peak_in_game": 1_182_415
            })
        };
        let ranks: Vec<Value> = (1..=12).map(rank).collect();
        let games = read_top(&json!({ "response": { "ranks": ranks } }));
        assert_eq!(games.len(), TOP_COUNT);
        let card = top_card(&games, Some(5), Lang::Tr);
        let list = card["components"][0]["components"][1]["content"]
            .as_str()
            .unwrap();
        assert!(
            list.starts_with("**1. Oyun \\*1\\*** · 645.185\n-# 24 saatlik zirve 1.182.415\n**2."),
            "{list}"
        );
    }

    #[test]
    fn english_cards_have_english_labels() {
        let peaks = Peaks {
            all_time_date: Some("12 April 2025".into()),
            ..read_peaks(PAGE).unwrap()
        };
        let game = game_card(
            1,
            "Hades",
            Some("https://x"),
            Some(3_572),
            Some(&peaks),
            Lang::En,
        );
        let children = &game["components"][0]["components"];
        assert_eq!(
            children[1]["content"],
            "**24-hour peak:** 6,094\n**All-time peak:** 54,240 (12 Apr 2025)"
        );
        let ranked = Ranked {
            name: "Hades".into(),
            now: 1_000,
            peak: 2_000,
        };
        let top = top_card(&[ranked], None, Lang::En);
        let all = format!("{game}{top}");
        assert!(all.contains("# 3,572\\nplaying now"), "{all}");
        assert!(all.contains("Players right now"), "{all}");
        assert!(!all.contains(|c| "çğıöşüÇĞİÖŞÜ".contains(c)), "{all}");
    }

    #[test]
    fn game_card_without_steamdb_still_shows_live_players() {
        let card = game_card(1, "Hades", None, Some(3_572), None, Lang::Tr).to_string();
        assert!(card.contains("# 3.572") && card.contains("alınamadı"));
    }

    #[tokio::test]
    #[ignore = "requires live Steam/SteamDB access; run explicitly"]
    async fn live_steam_players() {
        let client = reqwest::Client::new();
        let (top, game) = tokio::join!(
            top_message(&client, Lang::Tr),
            game_message(&client, 1_145_360, Lang::Tr)
        );
        for (name, card) in [("top", top.unwrap()), ("players", game.unwrap())] {
            println!("{card}");
            if let Ok(dir) = std::env::var("STEAM_OUT") {
                let children = card["components"][0]["components"].to_string();
                std::fs::write(format!("{dir}/{name}.json"), children).unwrap();
            }
        }
    }
}
