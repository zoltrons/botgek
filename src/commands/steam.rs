//! `/steam game:<name>`: searches the Steam store and sends the game's card. The option
//! autocompletes with store results while typing; a picked suggestion arrives as `app:{id}`. Text
//! typed without picking one is searched and the first result used; a pasted Steam link opens that
//! game directly. The card takes the same path as `/convert`.
//!
//! `/steamtop` and `/steamplayers game:<name>`: player count cards ([`steam_players`]).

use std::future::Future;
use std::time::Duration;

use serde_json::{Value, json};
use serenity::all::{
    CommandInteraction, CommandOptionType, CommandType, Context, CreateAutocompleteResponse,
    CreateCommand, CreateCommandOption, CreateInteractionResponse,
};
use tracing::{debug, error, warn};

use super::{convert_for_command, everywhere, reply_ephemeral, string_option};
use crate::config::Config;
use crate::converters::builtin::steam::{self, SearchHit};
use crate::converters::builtin::steam_players;
use crate::converters::parser::{Platform, parse_message};
use crate::locale::Lang;
use crate::settings::SharedSettings;

pub const STEAM_COMMAND: &str = "steam";
const TOP_COMMAND: &str = "steamtop";
const PLAYERS_COMMAND: &str = "steamplayers";
const GAME_OPTION: &str = "game";
/// Value of an autocomplete suggestion: `app:1145360`.
const APP_PREFIX: &str = "app:";
/// Discord shows at most 25 suggestions; the store search returns ~10 anyway.
const MAX_CHOICES: usize = 10;
/// The interaction must be answered within three seconds.
const SEARCH_BUDGET: Duration = Duration::from_millis(2_200);

pub fn definitions() -> Vec<CreateCommand> {
    vec![
        everywhere(CreateCommand::new(STEAM_COMMAND))
            .description("Searches Steam for a game: price, discount and lowest price so far.")
            .description_localized(
                "tr",
                "Steam'de oyun arar: fiyat, indirim ve gördüğü en düşük fiyat.",
            )
            .add_option(game_option()),
        everywhere(CreateCommand::new(TOP_COMMAND))
            .description("The 10 most played games on Steam right now, with their 24-hour peaks.")
            .description_localized(
                "tr",
                "Steam'de şu an en çok oynanan 10 oyun ve 24 saatlik zirveleri.",
            ),
        everywhere(CreateCommand::new(PLAYERS_COMMAND))
            .name_localized("tr", "steamoyuncu")
            .description("Current players of a game, with its 24-hour and all-time peaks.")
            .description_localized(
                "tr",
                "Bir oyunun anlık oyuncu sayısı, 24 saatlik ve tüm zamanların zirvesi.",
            )
            .add_option(game_option()),
    ]
}

fn game_option() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::String,
        GAME_OPTION,
        "Name of the game (suggestions appear as you type) or a Steam link",
    )
    .name_localized("tr", "oyun")
    .description_localized(
        "tr",
        "Oyunun adı (yazdıkça öneri gelir) ya da Steam bağlantısı",
    )
    .required(true)
    .min_length(1)
    .max_length(200)
    .set_autocomplete(true)
}

pub fn is_steam_command(command: &CommandInteraction) -> bool {
    command.data.kind == CommandType::ChatInput
        && [STEAM_COMMAND, TOP_COMMAND, PLAYERS_COMMAND].contains(&command.data.name.as_str())
}

/// Store suggestions for the typed text. Empty if the search fails (Discord shows "no options").
pub async fn autocomplete(ctx: &Context, command: &CommandInteraction, client: &reqwest::Client) {
    let Some(focused) = command.data.autocomplete() else {
        return;
    };
    let term = focused.value.trim();
    let hits = if term.chars().count() < 2 || direct_link(term).is_some() {
        Vec::new()
    } else {
        search(client, term, Lang::from_locale(&command.locale))
            .await
            .unwrap_or_default()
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
        // When the user keeps typing, older suggestion requests time out; that is normal.
        debug!("Steam suggestions could not be sent: {err:?}");
    }
}

pub async fn handle(
    ctx: &Context,
    command: &CommandInteraction,
    client: &reqwest::Client,
    config: &Config,
    app_settings: &SharedSettings,
) {
    let lang = Lang::from_locale(&command.locale);
    if command.data.name == TOP_COMMAND {
        return reply_card(ctx, command, steam_players::top_message(client, lang)).await;
    }
    let input = string_option(&command.data, GAME_OPTION).unwrap_or_default();
    let link = match find_game(client, input.trim(), lang).await {
        Ok(link) => link,
        Err(message) => return reply_ephemeral(ctx, command, &message).await,
    };
    if command.data.name == PLAYERS_COMMAND {
        let Some(appid) = steam::app_id(&link) else {
            return reply_ephemeral(
                ctx,
                command,
                lang.pick(
                    "Bu bağlantı bir oyuna ait değil.",
                    "This link is not for a game.",
                ),
            )
            .await;
        };
        return reply_card(
            ctx,
            command,
            steam_players::game_message(client, appid, lang),
        )
        .await;
    }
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

/// Game link of an option value; the error is text to show the user.
async fn find_game(client: &reqwest::Client, input: &str, lang: Lang) -> Result<String, String> {
    if let Some(link) = direct_link(input) {
        return Ok(link);
    }
    match search(client, input, lang).await {
        Ok(hits) => hits.first().map(|hit| app_link(hit.appid)).ok_or_else(|| {
            let input = plain(input);
            lang.pick(
                format!("Steam'de “{input}” bulunamadı."),
                format!("“{input}” was not found on Steam."),
            )
        }),
        Err(err) => {
            warn!("Steam search failed: {err}");
            Err(lang
                .pick(
                    "Steam araması şu an yanıt vermiyor, biraz sonra yeniden dene.",
                    "Steam search is not responding right now. Try again in a moment.",
                )
                .into())
        }
    }
}

/// Defers the response and replaces it when the card is ready (SteamDB can take more than three
/// seconds).
async fn reply_card(
    ctx: &Context,
    command: &CommandInteraction,
    card: impl Future<Output = Result<Value, String>>,
) {
    if let Err(err) = command.defer(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }
    let body = card.await.unwrap_or_else(|err| {
        warn!("Steam player counts could not be fetched: {err}");
        let content = Lang::from_locale(&command.locale).pick(
            "Steam oyuncu sayıları şu an alınamadı, biraz sonra yeniden dene.",
            "Steam player counts are not available right now. Try again in a moment.",
        );
        json!({ "content": content })
    });
    if let Err(err) = ctx
        .http
        .edit_original_interaction_response(&command.token, &body, Vec::new())
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

/// Suggestion value (`app:123`) or pasted Steam link (game or news) → card link.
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

async fn search(
    client: &reqwest::Client,
    term: &str,
    lang: Lang,
) -> Result<Vec<SearchHit>, String> {
    tokio::time::timeout(SEARCH_BUDGET, steam::search(client, term, lang))
        .await
        .map_err(|_| "Steam search timed out".to_string())?
}

/// The user's text goes into the error message: markdown and mentions are neutralized.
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
            "a news link leads to the news card"
        );
        assert_eq!(direct_link("app:0"), None);
        assert_eq!(direct_link("hades"), None);
        assert_eq!(
            direct_link("1984"),
            None,
            "a number may be a game name: it is searched"
        );
    }

    #[test]
    fn command_option_autocompletes() {
        let json =
            serde_json::to_value(&definitions()[0]).expect("the command must serialize to JSON");
        assert_eq!(json["name"], STEAM_COMMAND);
        assert_eq!(json["options"][0]["name"], GAME_OPTION);
        assert_eq!(json["options"][0]["autocomplete"], true);
        assert_eq!(json["options"][0]["required"], true);
        assert_eq!(json["options"][0]["name_localizations"]["tr"], "oyun");
        let players = serde_json::to_value(&definitions()[2]).unwrap();
        assert_eq!(players["name"], "steamplayers");
        assert_eq!(players["name_localizations"]["tr"], "steamoyuncu");
    }
}
