//! `/steam oyun:<ad>`: Steam mağazasında oyun arar ve oyunun kartını (fiyat geçmişi grafiğiyle)
//! gönderir. Seçenek otomatik tamamlamalıdır: yazdıkça mağaza araması önerilir, seçilen öneri
//! `app:{id}` değeriyle gelir. Öneri seçilmeden yazılan metin aranır ve ilk sonuç kullanılır;
//! Steam bağlantısı yapıştırılırsa doğrudan o oyun açılır. Kart `/dönüştür` ile aynı yoldan gider.

use std::sync::Arc;
use std::time::Duration;

use serenity::all::{
    CommandInteraction, CommandOptionType, CommandType, Context, CreateAutocompleteResponse,
    CreateCommand, CreateCommandOption, CreateInteractionResponse,
};
use tokio::sync::RwLock;
use tracing::{debug, warn};

use super::{convert_for_command, everywhere, reply_ephemeral, string_option};
use crate::config::Config;
use crate::converters::builtin::steam::{self, SearchHit};
use crate::converters::parser::{Platform, parse_message};
use crate::settings::AppSettings;

pub const STEAM_COMMAND: &str = "steam";
const GAME_OPTION: &str = "oyun";
/// Otomatik tamamlama önerisinin değeri: `app:1145360`.
const APP_PREFIX: &str = "app:";
/// Discord en çok 25 öneri gösterir; mağaza araması zaten ~10 döndürür.
const MAX_CHOICES: usize = 10;
/// Etkileşim üç saniye içinde yanıtlanmalı.
const SEARCH_BUDGET: Duration = Duration::from_millis(2_200);

pub fn definitions() -> Vec<CreateCommand> {
    vec![
        everywhere(CreateCommand::new(STEAM_COMMAND))
            .description("Steam'de oyun arar: fiyat, indirim, en düşük fiyat ve fiyat geçmişi.")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    GAME_OPTION,
                    "Oyunun adı (yazdıkça öneri gelir) ya da Steam bağlantısı",
                )
                .required(true)
                .min_length(1)
                .max_length(200)
                .set_autocomplete(true),
            ),
    ]
}

pub fn is_steam_command(command: &CommandInteraction) -> bool {
    command.data.kind == CommandType::ChatInput && command.data.name == STEAM_COMMAND
}

/// Yazılan metne mağaza önerileri. Arama başarısızsa boş liste döner (Discord "seçenek yok" der).
pub async fn autocomplete(ctx: &Context, command: &CommandInteraction, client: &reqwest::Client) {
    let Some(focused) = command.data.autocomplete() else {
        return;
    };
    let term = focused.value.trim();
    let hits = if term.chars().count() < 2 || direct_link(term).is_some() {
        Vec::new()
    } else {
        search(client, term).await.unwrap_or_default()
    };
    let response =
        hits.iter()
            .take(MAX_CHOICES)
            .fold(CreateAutocompleteResponse::new(), |response, hit| {
                response.add_string_choice(hit.label(), format!("{APP_PREFIX}{}", hit.appid))
            });
    if let Err(err) = command
        .create_response(&ctx.http, CreateInteractionResponse::Autocomplete(response))
        .await
    {
        // Kullanıcı yazmaya devam edince eski öneri isteği zaman aşımına düşer; olağan.
        debug!("Steam önerisi gönderilemedi: {err:?}");
    }
}

pub async fn handle(
    ctx: &Context,
    command: &CommandInteraction,
    client: &reqwest::Client,
    config: &Config,
    app_settings: &Arc<RwLock<AppSettings>>,
) {
    let input = string_option(&command.data, GAME_OPTION)
        .unwrap_or_default()
        .trim();
    let link = match direct_link(input) {
        Some(link) => link,
        None => match search(client, input).await {
            Ok(hits) if !hits.is_empty() => app_link(hits[0].appid),
            Ok(_) => {
                reply_ephemeral(
                    ctx,
                    command,
                    &format!("Steam'de “{}” bulunamadı.", plain(input)),
                )
                .await;
                return;
            }
            Err(err) => {
                warn!("Steam araması başarısız: {err}");
                reply_ephemeral(
                    ctx,
                    command,
                    "Steam araması şu an yanıt vermiyor, biraz sonra yeniden dene.",
                )
                .await;
                return;
            }
        },
    };
    convert_for_command(
        ctx,
        command,
        &super::Source {
            content: link,
            reply_to: None,
            alternative_x_source: false,
        },
        client,
        config,
        app_settings,
    )
    .await;
}

/// Öneri değeri (`app:123`) ya da yapıştırılmış Steam bağlantısı (oyun ya da haber) → kart
/// bağlantısı.
fn direct_link(input: &str) -> Option<String> {
    if let Some(id) = input.strip_prefix(APP_PREFIX) {
        return id.trim().parse().ok().filter(|id| *id > 0).map(app_link);
    }
    parse_message(input)
        .filter(|p| p.platform == Platform::Steam)
        .map(|p| p.original_url)
}

fn app_link(appid: u64) -> String {
    format!("https://store.steampowered.com/app/{appid}/")
}

async fn search(client: &reqwest::Client, term: &str) -> Result<Vec<SearchHit>, String> {
    tokio::time::timeout(SEARCH_BUDGET, steam::search(client, term))
        .await
        .map_err(|_| "Steam araması zaman aşımına uğradı".to_string())?
}

/// Kullanıcının yazdığı metin hata mesajında: markdown ve bahsetmeler etkisiz.
fn plain(input: &str) -> String {
    crate::utils::truncate_chars(
        &crate::converters::builtin::render::escape_markdown(input).replace('@', "@\u{200b}"),
        80,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_values_and_pasted_links_open_the_game_directly() {
        let app = |id: u64| Some(app_link(id));
        assert_eq!(direct_link("app:1145360"), app(1145360));
        assert_eq!(
            direct_link("https://store.steampowered.com/app/730/CounterStrike_2/"),
            app(730)
        );
        assert_eq!(direct_link("https://steamdb.info/app/570/"), app(570));
        assert_eq!(
            direct_link(
                "https://store.steampowered.com/news/app/700330/view/685271070563894457?l=english"
            ),
            Some("https://store.steampowered.com/news/app/700330/view/685271070563894457".into()),
            "haber bağlantısı haber kartına gider"
        );
        assert_eq!(direct_link("app:0"), None);
        assert_eq!(direct_link("hades"), None);
        assert_eq!(direct_link("1984"), None, "sayı oyun adı olabilir: aranır");
    }

    #[test]
    fn command_option_autocompletes() {
        let json = serde_json::to_value(&definitions()[0]).expect("komut JSON'a çevrilmeli");
        assert_eq!(json["name"], STEAM_COMMAND);
        assert_eq!(json["options"][0]["name"], GAME_OPTION);
        assert_eq!(json["options"][0]["autocomplete"], true);
        assert_eq!(json["options"][0]["required"], true);
    }
}
