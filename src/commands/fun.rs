//! Fun commands: mini games between users.
//!
//! - `/match` and right-click on a user → **Apps → Our match**: how well two people match. The score
//!   is derived deterministically from the user ids (same result every time, in either order). The
//!   user select below the card lets anyone try their own match.
//! - `/duel`: Rock · Paper · Scissors with hidden picks; first to win two rounds. If the bot is
//!   challenged it plays as the opponent.
//! - `/guess-number`: the bot picks a number; everyone guesses through a **modal** opened by a
//!   button, and the card shows the narrowing range and hot/cold hints.
//! - `/8ball`: magic 8 ball.
//! - `/bomb`: players take turns cutting wires; every safe wire tells the distance to the bomb and
//!   whoever cuts the bomb loses. If the bot is challenged it plays by reading the hints.
//! - `/reflex`: the light turns green at a random moment; the first to press wins, pressing early
//!   eliminates.
//! - `/fortune`: coffee fortune, fixed per person and day.
//!
//! Cards are Components V2 (Container, Media Gallery, Separator) built as raw JSON, because
//! serenity 0.12 has no builders for them. Interactions are answered directly with
//! `create_interaction_response`, so the commands also work in DMs and user installs (the bot need
//! not be a channel member).
//!
//! Game state lives in memory and expires after [`GAME_TTL`]; after a restart the buttons of open
//! games answer that they expired. Mentions on the cards do not ping (`allowed_mentions.parse =
//! []`); only a duel invitation notifies the opponent.
//!
//! A game message keeps the language of the user who started it: open games store it, and the
//! rematch/new game buttons carry it in their `custom_id` (see [`split_lang`]). Notices only one
//! user sees use that user's language.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use serenity::all::{
    ActionRowComponent, CommandDataOptionValue, CommandDataResolved, CommandInteraction,
    CommandOptionType, CommandType, ComponentInteraction, ComponentInteractionDataKind, Context,
    CreateCommand, CreateCommandOption, InteractionId, ModalInteraction, User, UserId,
};
use tracing::warn;

use super::{everywhere, string_option};
use crate::converters::builtin::components::{self, container, row, text};
use crate::converters::builtin::render::escape_markdown;
use crate::converters::builtin::v2::COMPONENTS_V2_FLAG;
use crate::locale::Lang;
use crate::utils::{truncate_chars, unix_millis, unix_secs};

/// Match chat command.
pub const COMPAT_COMMAND: &str = "match";
/// Match command in the Apps menu of a user.
pub const COMPAT_USER_COMMAND: &str = "Our match";
/// Rock · Paper · Scissors duel.
pub const DUEL_COMMAND: &str = "duel";
/// Number guessing game.
pub const GUESS_COMMAND: &str = "guess-number";
/// Magic 8 ball.
pub const EIGHT_BALL_COMMAND: &str = "8ball";
/// Bomb defusal (wire cutting) game.
pub const BOMB_COMMAND: &str = "bomb";
/// Reflex race.
pub const REFLEX_COMMAND: &str = "reflex";
/// Daily coffee fortune.
pub const FORTUNE_COMMAND: &str = "fortune";

/// `custom_id` prefix of this module's buttons/selects/modals.
pub const CUSTOM_ID_PREFIX: &str = "fun:";
/// `custom_id` ending of the buttons that start another game in English.
const ENGLISH_SUFFIX: &str = ":en";

const PERSON_OPTION: &str = "person";
const SECOND_OPTION: &str = "second";
const RIVAL_OPTION: &str = "rival";
const QUESTION_OPTION: &str = "question";
const DIFFICULTY_OPTION: &str = "difficulty";
const GUESS_INPUT: &str = "tahmin";

/// How long an open game stays in memory.
const GAME_TTL: Duration = Duration::from_secs(15 * 60);
/// Maximum games held at once per game type (memory limit).
const MAX_GAMES: usize = 500;
/// Limit of duel rounds, so repeated ties do not go on forever.
const MAX_DUEL_ROUNDS: usize = 9;
/// Number of recent guesses shown on the number guessing card.
const GUESS_LOG_LINES: usize = 6;

// Interaction response types
const RESPONSE_MESSAGE: u8 = 4;
const RESPONSE_UPDATE: u8 = 7;
const RESPONSE_MODAL: u8 = 9;
const EPHEMERAL_FLAG: u64 = 1 << 6;

// Button styles
const STYLE_PRIMARY: u8 = 1;
const STYLE_SECONDARY: u8 = 2;
const STYLE_SUCCESS: u8 = 3;
const STYLE_DANGER: u8 = 4;

/// Definitions of the fun commands sent to Discord.
///
/// `integration_types` and `contexts` are sent explicitly for the same reason as with the
/// conversion commands (see [`super::definitions`]): otherwise the commands do not appear in DMs.
pub fn definitions() -> Vec<CreateCommand> {
    vec![
        everywhere(CreateCommand::new(COMPAT_COMMAND))
            .name_localized("tr", "uyum")
            .description("Measures how well two people are matched by fate 💞")
            .description_localized("tr", "İki kişinin kaderde yazan uyumunu ölçer 💞")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::User,
                    PERSON_OPTION,
                    "Who should be matched with you?",
                )
                .name_localized("tr", "kişi")
                .description_localized("tr", "Kiminle uyumuna bakılsın?")
                .required(true),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::User,
                    SECOND_OPTION,
                    "Second person, to match two other people (you if empty)",
                )
                .name_localized("tr", "ikinci")
                .description_localized(
                    "tr",
                    "Başka iki kişiyi eşleştirmek için ikinci kişi (boşsa sen)",
                )
                .required(false),
            ),
        everywhere(CreateCommand::new(COMPAT_USER_COMMAND))
            .kind(CommandType::User)
            .name_localized("tr", "Uyumumuz")
            // Discord expects an empty description for USER/MESSAGE commands.
            .description(""),
        everywhere(CreateCommand::new(DUEL_COMMAND))
            .name_localized("tr", "düello")
            .description("Challenge someone to Rock · Paper · Scissors ⚔️")
            .description_localized("tr", "Birine Taş · Kağıt · Makas düellosu teklif et ⚔️")
            .add_option(rival_option()),
        everywhere(CreateCommand::new(GUESS_COMMAND))
            .name_localized("tr", "sayı-tahmini")
            .description("The first to guess my number wins 🎯")
            .description_localized("tr", "Tuttuğum sayıyı ilk bilen kazanır 🎯")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::Integer,
                    DIFFICULTY_OPTION,
                    "Number range",
                )
                .name_localized("tr", "zorluk")
                .description_localized("tr", "Sayı aralığı")
                .required(false)
                .add_int_choice_localized("Easy (1–100)", 100, [("tr", "Kolay (1–100)")])
                .add_int_choice_localized("Medium (1–500)", 500, [("tr", "Orta (1–500)")])
                .add_int_choice_localized(
                    "Hard (1–1000)",
                    1000,
                    [("tr", "Zor (1–1000)")],
                ),
            ),
        everywhere(CreateCommand::new(EIGHT_BALL_COMMAND))
            .name_localized("tr", "8top")
            .description("Ask the magic 8 ball a question 🎱")
            .description_localized("tr", "Sihirli 8 topa bir soru sor 🎱")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    QUESTION_OPTION,
                    "A yes/no question",
                )
                .name_localized("tr", "soru")
                .description_localized("tr", "Evet/hayır sorusu")
                .required(true)
                .max_length(200),
            ),
        everywhere(CreateCommand::new(BOMB_COMMAND))
            .name_localized("tr", "bomba")
            .description("Take turns cutting wires; whoever sets off the bomb loses 💣")
            .description_localized("tr", "Sırayla kablo kesin; bombayı patlatan kaybeder 💣")
            .add_option(rival_option()),
        everywhere(CreateCommand::new(REFLEX_COMMAND))
            .name_localized("tr", "refleks")
            .description("The first to press when the light turns green wins ⚡")
            .description_localized("tr", "Işık yeşile dönünce ilk basan kazanır ⚡"),
        everywhere(CreateCommand::new(FORTUNE_COMMAND))
            .name_localized("tr", "fal")
            .description("Get your daily coffee cup reading ☕")
            .description_localized("tr", "Günlük kahve falına bak ☕")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::User,
                    PERSON_OPTION,
                    "Whose cup should be read? (yours if empty)",
                )
                .name_localized("tr", "kişi")
                .description_localized("tr", "Kimin fincanına bakılsın? (boşsa sen)")
                .required(false),
            ),
    ]
}

fn rival_option() -> CreateCommandOption {
    CreateCommandOption::new(
        CommandOptionType::User,
        RIVAL_OPTION,
        "The person you challenge",
    )
    .name_localized("tr", "rakip")
    .description_localized("tr", "Meydan okuduğun kişi")
    .required(true)
}

/// Does this command interaction belong to the fun module?
pub fn is_fun_command(command: &CommandInteraction) -> bool {
    match command.data.kind {
        CommandType::ChatInput => matches!(
            command.data.name.as_str(),
            COMPAT_COMMAND
                | DUEL_COMMAND
                | GUESS_COMMAND
                | EIGHT_BALL_COMMAND
                | BOMB_COMMAND
                | REFLEX_COMMAND
                | FORTUNE_COMMAND
        ),
        CommandType::User => command.data.name == COMPAT_USER_COMMAND,
        _ => false,
    }
}

/// Answers slash and user commands.
pub async fn handle_command(ctx: &Context, command: &CommandInteraction) {
    let invoker = Profile::of(
        &command.user,
        command.member.as_ref().and_then(|m| m.nick.as_deref()),
    );
    let resolved = &command.data.resolved;
    let lang = Lang::from_locale(&command.locale);

    let response = match (command.data.kind, command.data.name.as_str()) {
        (CommandType::User, _) => {
            let target = command
                .data
                .target_id
                .and_then(|id| resolved_profile(resolved, UserId::new(id.get())));
            match target {
                Some(target) => compat_response(&invoker, &target, lang),
                None => {
                    notice(lang.pick("Bu kişiyi bulamadım 🤷", "I couldn't find that person 🤷"))
                }
            }
        }
        (_, COMPAT_COMMAND) => {
            let first =
                user_option(command, PERSON_OPTION).and_then(|id| resolved_profile(resolved, id));
            let second =
                user_option(command, SECOND_OPTION).and_then(|id| resolved_profile(resolved, id));
            match (first, second) {
                (Some(first), Some(second)) => compat_response(&first, &second, lang),
                (Some(first), None) => compat_response(&invoker, &first, lang),
                _ => notice(lang.pick(
                    "Kiminle uyumuna bakayım? `/uyum kişi:@biri`",
                    "Who should I match you with? `/match person:@someone`",
                )),
            }
        }
        (_, DUEL_COMMAND) => {
            let bot_id = ctx.cache.current_user().id;
            match user_option(command, RIVAL_OPTION) {
                Some(rival) => start_duel(command.id, invoker.id, rival, resolved, bot_id, lang),
                None => notice(lang.pick(
                    "Kime meydan okuyorsun? `/düello rakip:@biri`",
                    "Who are you challenging? `/duel rival:@someone`",
                )),
            }
        }
        (_, GUESS_COMMAND) => {
            let max = integer_option(command, DIFFICULTY_OPTION)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| matches!(value, 100 | 500 | 1000))
                .unwrap_or(100);
            start_guessing(command.id.get(), invoker.id, max, lang)
        }
        (_, EIGHT_BALL_COMMAND) => {
            let question = string_option(&command.data, QUESTION_OPTION).unwrap_or_default();
            eight_ball_response(invoker.id, question, lang)
        }
        (_, BOMB_COMMAND) => {
            let bot_id = ctx.cache.current_user().id;
            match user_option(command, RIVAL_OPTION) {
                Some(rival) => start_bomb(command.id, invoker.id, rival, resolved, bot_id, lang),
                None => notice(lang.pick(
                    "Kime meydan okuyorsun? `/bomba rakip:@biri`",
                    "Who are you challenging? `/bomb rival:@someone`",
                )),
            }
        }
        (_, REFLEX_COMMAND) => {
            return start_reflex(ctx, command.id, &command.token, invoker.id, lang).await;
        }
        (_, FORTUNE_COMMAND) => {
            let target = user_option(command, PERSON_OPTION).unwrap_or(invoker.id);
            fortune_response(target, invoker.id, fortune_day(unix_secs()), lang)
        }
        _ => return,
    };

    respond(ctx, command.id, &command.token, &response).await;
}

/// Splits the language of the next game off a `custom_id`. Without an ending it is Turkish: buttons
/// posted before the bot spoke English have none.
fn split_lang(custom_id: &str) -> (&str, Lang) {
    match custom_id.strip_suffix(ENGLISH_SUFFIX) {
        Some(id) => (id, Lang::En),
        None => (custom_id, Lang::Tr),
    }
}

/// Answers button and select interactions with the `fun:` prefix.
pub async fn handle_component(ctx: &Context, component: &ComponentInteraction) {
    let (custom_id, game_lang) = split_lang(&component.data.custom_id);
    let parts: Vec<&str> = custom_id.split(':').collect();
    let clicker = component.user.id;
    let lang = Lang::from_locale(&component.locale);

    let (response, followup) = match parts.as_slice() {
        ["fun", "uyum", "pick"] => (compat_pick(component, lang), None),
        ["fun", "tkm", "rematch", a, b] => {
            let players = [a, b].map(|id| id.parse().ok().map(UserId::new));
            match players {
                [Some(a), Some(b)] if clicker == a || clicker == b => {
                    let rival = if clicker == a { b } else { a };
                    let bot_rival = rival == ctx.cache.current_user().id;
                    (
                        new_duel(component.id.get(), clicker, rival, bot_rival, game_lang),
                        None,
                    )
                }
                _ => (
                    notice(lang.pick(
                        "Rövanşı yalnızca düellodaki iki kişi isteyebilir 👀",
                        "Only the two duelists can ask for a rematch 👀",
                    )),
                    None,
                ),
            }
        }
        ["fun", "tkm", id, code] => duel_click(id, code, clicker, lang),
        ["fun", "tahmin", "new", max] => {
            let max = max
                .parse()
                .ok()
                .filter(|max| matches!(max, 100 | 500 | 1000))
                .unwrap_or(100);
            (
                start_guessing(component.id.get(), clicker, max, game_lang),
                None,
            )
        }
        ["fun", "tahmin", id, "g"] => (guess_modal(id, lang), None),
        ["fun", "tahmin", id, "x"] => (guess_give_up(id, clicker, lang), None),
        ["fun", "bomba", "rematch", a, b] => {
            let players = [a, b].map(|id| id.parse().ok().map(UserId::new));
            match players {
                [Some(a), Some(b)] if clicker == a || clicker == b => {
                    let rival = if clicker == a { b } else { a };
                    let bot_rival = rival == ctx.cache.current_user().id;
                    (
                        new_bomb(component.id.get(), clicker, rival, bot_rival, game_lang),
                        None,
                    )
                }
                _ => (
                    notice(lang.pick(
                        "Rövanşı yalnızca oyundaki iki kişi isteyebilir 👀",
                        "Only the two players can ask for a rematch 👀",
                    )),
                    None,
                ),
            }
        }
        ["fun", "bomba", id, code] => (bomb_click(id, code, clicker, lang), None),
        ["fun", "refleks", "new"] => {
            return start_reflex(ctx, component.id, &component.token, clicker, game_lang).await;
        }
        ["fun", "refleks", id] => (reflex_click(id, clicker, lang), None),
        _ => return,
    };

    respond(ctx, component.id, &component.token, &response).await;
    if let Some(content) = followup {
        let body = json!({ "content": content, "flags": EPHEMERAL_FLAG });
        if let Err(err) = ctx
            .http
            .create_followup_message(&component.token, &body, Vec::new())
            .await
        {
            warn!(interaction = %component.id, "Fun follow-up message could not be sent: {err:?}");
        }
    }
}

/// Answers modal submissions with the `fun:` prefix.
pub async fn handle_modal(ctx: &Context, modal: &ModalInteraction) {
    let parts: Vec<&str> = modal.data.custom_id.split(':').collect();
    let ["fun", "tahmin", id, "m"] = parts.as_slice() else {
        return;
    };
    let value = modal
        .data
        .components
        .iter()
        .flat_map(|row| row.components.iter())
        .find_map(|component| match component {
            ActionRowComponent::InputText(input) if input.custom_id == GUESS_INPUT => {
                input.value.as_deref()
            }
            _ => None,
        })
        .unwrap_or_default();
    let response = guess_submit(id, modal.user.id, value, Lang::from_locale(&modal.locale));
    respond(ctx, modal.id, &modal.token, &response).await;
}

async fn respond(ctx: &Context, id: InteractionId, token: &str, body: &Value) {
    if let Err(err) = ctx
        .http
        .create_interaction_response(id, token, body, Vec::new())
        .await
    {
        warn!(interaction = %id, "Fun interaction could not be answered: {err:?}");
    }
}

// Match

/// User information shown on the card.
struct Profile {
    id: UserId,
    name: String,
    avatar: String,
    bot: bool,
}

impl Profile {
    fn of(user: &User, nick: Option<&str>) -> Self {
        Self {
            id: user.id,
            name: nick.unwrap_or(user.display_name()).to_string(),
            avatar: user.face(),
            bot: user.bot,
        }
    }
}

fn resolved_profile(resolved: &CommandDataResolved, id: UserId) -> Option<Profile> {
    let user = resolved.users.get(&id)?;
    let nick = resolved.members.get(&id).and_then(|m| m.nick.as_deref());
    Some(Profile::of(user, nick))
}

/// Subcategories of the match (Turkish, English); each fluctuates around the overall score.
const TRAITS: [(&str, &str); 5] = [
    ("💬 Sohbet", "💬 Chat"),
    ("😂 Mizah", "😂 Humor"),
    ("🧭 Macera", "🧭 Adventure"),
    ("🤝 Güven", "🤝 Trust"),
    ("🔥 Kıvılcım", "🔥 Spark"),
];

struct Compatibility {
    score: u8,
    traits: [u8; TRAITS.len()],
}

/// Match of two people: symmetric and deterministic.
fn compatibility(a: UserId, b: UserId) -> Compatibility {
    if a == b {
        return Compatibility {
            score: 100,
            traits: [100; TRAITS.len()],
        };
    }
    let (low, high) = if a < b {
        (a.get(), b.get())
    } else {
        (b.get(), a.get())
    };
    let seed = splitmix64(low ^ splitmix64(high ^ 0x6275_7967_656b_5f21));
    let score = (seed % 101) as u8;
    let mut traits = [0; TRAITS.len()];
    for (index, value) in traits.iter_mut().enumerate() {
        let wobble = (splitmix64(seed.wrapping_add(index as u64 + 1)) % 41) as i16 - 20;
        *value = (i16::from(score) + wobble).clamp(0, 100) as u8;
    }
    Compatibility { score, traits }
}

/// Verdict and card color for a score.
fn verdict(score: u8, lang: Lang) -> (&'static str, u32) {
    match score {
        100 => (
            lang.pick(
                "💍 Ruh ikizi! Nikah memuru kapıda bekliyor.",
                "💍 Soulmates! The officiant is already at the door.",
            ),
            0xFF2E88,
        ),
        90..=99 => (
            lang.pick(
                "💖 Yıldızlar aynı anda yanıp sönüyor. Bu iş olur!",
                "💖 The stars are blinking in sync. This is happening!",
            ),
            0xFF4FA3,
        ),
        75..=89 => (
            lang.pick(
                "💗 Harika uyum; kıvılcımlar uçuşuyor.",
                "💗 A great match; sparks are flying.",
            ),
            0xFF6B9A,
        ),
        55..=74 => (
            lang.pick(
                "😊 Güzel bir potansiyel var, bir kahve içmeye değer.",
                "😊 There's real potential here, at least worth a coffee.",
            ),
            0xFFB347,
        ),
        35..=54 => (
            lang.pick(
                "🤔 Biraz emek ister ama imkânsız değil.",
                "🤔 It needs some work, but stranger things have happened.",
            ),
            0xF4D35E,
        ),
        15..=34 => (
            lang.pick(
                "🧊 Buzlar erimeden bahar gelir mi bilinmez…",
                "🧊 Bring a coat, this ice may take a while to melt…",
            ),
            0x6EC6FF,
        ),
        _ => (
            lang.pick(
                "💀 Evren net bir şekilde \"hayır\" diyor. Arkadaş kalalım.",
                "💀 The universe says a very clear \"no\". Let's stay friends.",
            ),
            0x8B8B9E,
        ),
    }
}

/// Builds a "ship name" from the halves of two names: `Ayşe` + `Mehmet` → `Aymet`.
fn ship_name(a: &str, b: &str, lang: Lang) -> String {
    let a: Vec<char> = a.chars().filter(|c| c.is_alphanumeric()).collect();
    let b: Vec<char> = b.chars().filter(|c| c.is_alphanumeric()).collect();
    if a.is_empty() || b.is_empty() {
        return lang.pick("Bilinmeyen Ship", "Mystery ship").to_string();
    }
    let head: String = a[..a.len().div_ceil(2)].iter().collect();
    let tail: String = b[b.len() / 2..].iter().collect::<String>().to_lowercase();
    truncate_chars(&format!("{head}{tail}"), 32)
}

fn compat_response(a: &Profile, b: &Profile, lang: Lang) -> Value {
    message(RESPONSE_MESSAGE, compat_card(a, b, lang))
}

fn compat_card(a: &Profile, b: &Profile, lang: Lang) -> Value {
    let result = compatibility(a.id, b.id);
    let (line, accent) = verdict(result.score, lang);
    let name_a = escape_markdown(&a.name);
    let name_b = escape_markdown(&b.name);

    let mut children = Vec::new();
    if a.id == b.id {
        children.push(text(format!(
            "## 🪞 {name_a} × {name_a}\n-# {}",
            lang.pick(
                "Kendini sevmek her şeyin başı.",
                "It all starts with loving yourself."
            )
        )));
        children.push(gallery(&[a.avatar.as_str()]));
    } else {
        children.push(text(format!(
            "## 💞 {name_a} × {name_b}\n-# {}: **{}**",
            lang.pick("Ship adı", "Ship name"),
            escape_markdown(&ship_name(&a.name, &b.name, lang))
        )));
        children.push(gallery(&[a.avatar.as_str(), b.avatar.as_str()]));
    }
    children.push(text(format!(
        "### {} **{}**\n{line}",
        bar(result.score, 12),
        lang.percent(result.score)
    )));
    children.push(separator(true));
    let traits = TRAITS
        .iter()
        .zip(result.traits)
        .map(|((tr, en), value)| {
            let name = lang.pick(tr, en);
            format!("{name} `{}` {}", bar(value, 8), lang.percent(value))
        })
        .collect::<Vec<_>>()
        .join("\n");
    children.push(text(traits));
    if a.bot || b.bot {
        children.push(text(lang.pick("-# 🤖 Not: Botlar sevgiyi ikili sistemde ifade eder: 01101100 01101111 01110110 01100101", "-# 🤖 Note: bots express love in binary: 01101100 01101111 01110110 01100101")));
    }
    children.push(text(format!(
        "-# 🔮 <@{}> & <@{}> • {}",
        a.id,
        b.id,
        lang.pick(
            "Bu skor yıldızlarla mühürlendi; kaç kez sorsan da değişmez.",
            "The stars sealed this score; it won't change however often you ask.",
        )
    )));

    // 5 = user select.
    let picker = row(vec![json!({
        "type": 5,
        "custom_id": "fun:uyum:pick",
        "placeholder": lang.pick("💘 Sen de birini dene…", "💘 Try someone yourself…"),
        "min_values": 1,
        "max_values": 1
    })]);
    v2_message(vec![container(Some(accent), children), picker])
}

/// Match request from the user select: the clicking user × the selected user, as a new message.
fn compat_pick(component: &ComponentInteraction, lang: Lang) -> Value {
    let ComponentInteractionDataKind::UserSelect { values } = &component.data.kind else {
        return notice(lang.pick("Bir kişi seçmelisin 💘", "You need to pick someone 💘"));
    };
    let Some(target) = values
        .first()
        .and_then(|id| resolved_profile(&component.data.resolved, *id))
    else {
        return notice(lang.pick(
            "Seçtiğin kişiyi bulamadım 🤷",
            "I couldn't find the person you picked 🤷",
        ));
    };
    let clicker = Profile::of(
        &component.user,
        component.member.as_ref().and_then(|m| m.nick.as_deref()),
    );
    compat_response(&clicker, &target, lang)
}

// Duel (Rock · Paper · Scissors)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    Rock,
    Paper,
    Scissors,
}

impl Move {
    const ALL: [Move; 3] = [Move::Rock, Move::Paper, Move::Scissors];

    fn code(self) -> &'static str {
        match self {
            Move::Rock => "r",
            Move::Paper => "p",
            Move::Scissors => "s",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mv| mv.code() == code)
    }

    fn emoji(self) -> &'static str {
        match self {
            Move::Rock => "🪨",
            Move::Paper => "📄",
            Move::Scissors => "✂️",
        }
    }

    fn label(self, lang: Lang) -> &'static str {
        match self {
            Move::Rock => lang.pick("Taş", "Rock"),
            Move::Paper => lang.pick("Kağıt", "Paper"),
            Move::Scissors => lang.pick("Makas", "Scissors"),
        }
    }

    fn beats(self, other: Move) -> bool {
        matches!(
            (self, other),
            (Move::Rock, Move::Scissors)
                | (Move::Paper, Move::Rock)
                | (Move::Scissors, Move::Paper)
        )
    }

    /// Description of the winning move ("Taş makası ezdi!").
    fn flavor(self, lang: Lang) -> &'static str {
        match self {
            Move::Rock => lang.pick("🪨 Taş, makası ezdi!", "🪨 Rock crushed scissors!"),
            Move::Paper => lang.pick("📄 Kağıt, taşı sardı!", "📄 Paper wrapped rock!"),
            Move::Scissors => lang.pick("✂️ Makas, kağıdı kesti!", "✂️ Scissors shredded paper!"),
        }
    }

    fn random() -> Self {
        Self::ALL[(random_u64() % 3) as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DuelResult {
    Winner { index: usize, forfeit: bool },
    Draw,
}

struct Duel {
    players: [UserId; 2],
    /// Is the second player this bot? (It picks at the start of each round.)
    bot_rival: bool,
    picks: [Option<Move>; 2],
    wins: [u8; 2],
    rounds: Vec<(Move, Move)>,
    result: Option<DuelResult>,
    expires_at: u64,
    lang: Lang,
}

#[derive(Debug, PartialEq, Eq)]
enum PlayOutcome {
    AlreadyPicked,
    Waiting,
    RoundOver,
}

impl Duel {
    fn new(challenger: UserId, rival: UserId, bot_rival: bool, lang: Lang) -> Self {
        let mut duel = Self {
            players: [challenger, rival],
            bot_rival,
            picks: [None, None],
            wins: [0, 0],
            rounds: Vec::new(),
            result: None,
            expires_at: unix_secs() + GAME_TTL.as_secs(),
            lang,
        };
        duel.bot_pick();
        duel
    }

    fn bot_pick(&mut self) {
        if self.bot_rival {
            self.picks[1] = Some(Move::random());
        }
    }

    fn index_of(&self, user: UserId) -> Option<usize> {
        self.players.iter().position(|player| *player == user)
    }

    fn play(&mut self, index: usize, mv: Move) -> PlayOutcome {
        if self.picks[index].is_some() {
            return PlayOutcome::AlreadyPicked;
        }
        self.picks[index] = Some(mv);
        let [Some(first), Some(second)] = self.picks else {
            return PlayOutcome::Waiting;
        };

        self.rounds.push((first, second));
        self.picks = [None, None];
        if first.beats(second) {
            self.wins[0] += 1;
        } else if second.beats(first) {
            self.wins[1] += 1;
        }
        if let Some(index) = self.wins.iter().position(|wins| *wins >= 2) {
            self.result = Some(DuelResult::Winner {
                index,
                forfeit: false,
            });
        } else if self.rounds.len() >= MAX_DUEL_ROUNDS {
            self.result = Some(match self.wins[0].cmp(&self.wins[1]) {
                std::cmp::Ordering::Greater => DuelResult::Winner {
                    index: 0,
                    forfeit: false,
                },
                std::cmp::Ordering::Less => DuelResult::Winner {
                    index: 1,
                    forfeit: false,
                },
                std::cmp::Ordering::Equal => DuelResult::Draw,
            });
        } else {
            self.bot_pick();
        }
        PlayOutcome::RoundOver
    }

    fn forfeit(&mut self, index: usize) {
        self.result = Some(DuelResult::Winner {
            index: 1 - index,
            forfeit: true,
        });
    }
}

static DUELS: LazyLock<GameStore<Duel>> = LazyLock::new(GameStore::new);

fn start_duel(
    id: InteractionId,
    challenger: UserId,
    rival: UserId,
    resolved: &CommandDataResolved,
    bot_id: UserId,
    lang: Lang,
) -> Value {
    if rival == challenger {
        return notice(lang.pick(
            "Kendinle düello mu? Aynayla oynanan her oyun berabere biter 🪞",
            "A duel with yourself? Every game against a mirror ends in a tie 🪞",
        ));
    }
    let rival_is_bot = resolved.users.get(&rival).is_some_and(|user| user.bot);
    if rival_is_bot && rival != bot_id {
        return notice(lang.pick(
            "Bu bot düello davetini kabul etmiyor 🤖 Bana meydan okuyabilirsin ama!",
            "That bot doesn't accept duels 🤖 You can challenge me, though!",
        ));
    }
    new_duel(id.get(), challenger, rival, rival == bot_id, lang)
}

fn new_duel(id: u64, challenger: UserId, rival: UserId, bot_rival: bool, lang: Lang) -> Value {
    let duel = Duel::new(challenger, rival, bot_rival, lang);
    let mut data = duel_card(id, &duel);
    // Only the invitation notifies the opponent; round updates are silent.
    if !bot_rival {
        data["allowed_mentions"] = allowed_users(&[rival]);
    }
    DUELS.insert(id, duel);
    message(RESPONSE_MESSAGE, data)
}

/// Duel button: (response, hidden follow-up for the clicking user). `lang` is the clicker's.
fn duel_click(id: &str, code: &str, clicker: UserId, lang: Lang) -> (Value, Option<String>) {
    let Ok(id) = id.parse::<u64>() else {
        return (
            notice(lang.pick("Bu düello bulunamadı.", "This duel could not be found.")),
            None,
        );
    };
    let outcome = DUELS.with(id, |duel| {
        let Some(index) = duel.index_of(clicker) else {
            return Err(lang.pick(
                "Bu düello senin değil 👀 `/düello` ile kendininkini başlat.",
                "This is not your duel 👀 Start your own with `/duel`.",
            ));
        };
        if duel.bot_rival && index == 1 {
            return Err(lang.pick("Bot kendi adına oynar 🤖", "The bot plays for itself 🤖"));
        }
        if code == "x" {
            duel.forfeit(index);
            return Ok((duel_card(id, duel), None, true));
        }
        let Some(mv) = Move::from_code(code) else {
            return Err(lang.pick("Geçersiz hamle.", "Invalid move."));
        };
        match duel.play(index, mv) {
            PlayOutcome::AlreadyPicked => Err(lang.pick(
                "Bu tur seçimini zaten yaptın 🤫 Rakibini bekle.",
                "You already picked this round 🤫 Wait for your rival.",
            )),
            PlayOutcome::Waiting => Ok((
                duel_card(id, duel),
                Some(format!(
                    "🤫 {}: {} **{}**. {}",
                    lang.pick("Seçimin", "Your pick"),
                    mv.emoji(),
                    mv.label(lang),
                    lang.pick("Rakibin bekleniyor…", "Waiting for your rival…")
                )),
                false,
            )),
            PlayOutcome::RoundOver => Ok((duel_card(id, duel), None, duel.result.is_some())),
        }
    });

    match outcome {
        None => (
            notice(lang.pick(
                "Bu düellonun süresi doldu ⌛ `/düello` ile yenisini başlat.",
                "This duel has expired ⌛ Start a new one with `/duel`.",
            )),
            None,
        ),
        Some(Err(text)) => (notice(text), None),
        Some(Ok((card, followup, finished))) => {
            if finished {
                DUELS.remove(id);
            }
            (message(RESPONSE_UPDATE, card), followup)
        }
    }
}

fn duel_history(duel: &Duel) -> Value {
    let [a, b] = duel.players;
    let lang = duel.lang;
    let first = duel.rounds.len().saturating_sub(5);
    let lines = duel.rounds[first..]
        .iter()
        .enumerate()
        .map(|(offset, (x, y))| {
            let outcome = if x.beats(*y) {
                format!("<@{a}> · {}", x.flavor(lang))
            } else if y.beats(*x) {
                format!("<@{b}> · {}", y.flavor(lang))
            } else {
                lang.pick("🤝 Berabere", "🤝 Tie").to_string()
            };
            format!(
                "`{}.` {} vs {} → {outcome}",
                first + offset + 1,
                x.emoji(),
                y.emoji()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    if duel.result.is_some() {
        components::collapsible(lang.pick("Tur geçmişi", "Round history"), vec![text(lines)])
    } else {
        text(format!("**{}**\n{lines}", lang.pick("Turlar", "Rounds")))
    }
}

fn duel_card(id: u64, duel: &Duel) -> Value {
    let [a, b] = duel.players;
    let lang = duel.lang;
    let mut children = vec![
        text(format!(
            "## ⚔️ {}\n<@{a}> **vs** <@{b}>\n-# {}",
            lang.pick("Taş · Kağıt · Makas", "Rock · Paper · Scissors"),
            lang.pick(
                "İlk iki turu kazanan düelloyu alır.",
                "First to win two rounds takes the duel."
            )
        )),
        separator(true),
    ];

    let status = |index: usize| {
        if duel.picks[index].is_some() {
            lang.pick("✅ seçti", "✅ picked")
        } else {
            lang.pick("⏳ düşünüyor…", "⏳ thinking…")
        }
    };
    let mut board = format!(
        "### {}: {} – {}",
        lang.pick("Skor", "Score"),
        duel.wins[0],
        duel.wins[1]
    );
    if duel.result.is_none() {
        board.push_str(&format!("\n<@{a}> {}\n<@{b}> {}", status(0), status(1)));
    }
    children.push(text(board));

    if !duel.rounds.is_empty() {
        children.push(duel_history(duel));
    }

    let mut accent = 0x5865F2;
    let mut rows = Vec::new();
    if let Some(result) = duel.result {
        let line = match result {
            DuelResult::Winner {
                index,
                forfeit: false,
            } => {
                accent = 0x57F287;
                format!(
                    "## 🏆 <@{}> {}",
                    duel.players[index],
                    lang.pick("düelloyu kazandı!", "won the duel!")
                )
            }
            DuelResult::Winner {
                index,
                forfeit: true,
            } => {
                accent = 0xFEE75C;
                format!(
                    "## 🏳️ <@{}> {}, <@{}> {}",
                    duel.players[1 - index],
                    lang.pick("pes etti", "gave up"),
                    duel.players[index],
                    lang.pick("kazandı!", "wins!")
                )
            }
            DuelResult::Draw => {
                accent = 0x99AAB5;
                lang.pick(
                    "## 🤝 Berabere! Kimse pes etmedi, kimse kazanmadı.",
                    "## 🤝 A tie! Nobody gave up, nobody won.",
                )
                .to_string()
            }
        };
        children.push(separator(true));
        children.push(text(line));
        rows.push(row(vec![button(
            STYLE_PRIMARY,
            lang.pick("Rövanş", "Rematch"),
            "🔁",
            &format!("fun:tkm:rematch:{a}:{b}{}", lang.pick("", ENGLISH_SUFFIX)),
        )]));
    } else {
        children.push(text(lang.pick(
            format!(
                "-# Seçimler gizlidir; ikiniz de seçince tur açılır • <t:{}:R> sona erer",
                duel.expires_at
            ),
            format!(
                "-# Picks are hidden; the round opens once you both choose • ends <t:{}:R>",
                duel.expires_at
            ),
        )));
        let mut buttons: Vec<Value> = Move::ALL
            .into_iter()
            .map(|mv| {
                button(
                    STYLE_SECONDARY,
                    mv.label(lang),
                    mv.emoji(),
                    &format!("fun:tkm:{id}:{}", mv.code()),
                )
            })
            .collect();
        buttons.push(button(
            STYLE_DANGER,
            lang.pick("Pes et", "Give up"),
            "🏳️",
            &format!("fun:tkm:{id}:x"),
        ));
        rows.push(row(buttons));
    }

    let mut components = vec![container(Some(accent), children)];
    components.extend(rows);
    v2_message(components)
}

// Number guessing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hint {
    Higher,
    Lower,
}

struct Guessing {
    secret: u32,
    max: u32,
    host: UserId,
    /// Possible range, narrowed by the guesses so far.
    low: u32,
    high: u32,
    log: Vec<(UserId, u32, Hint)>,
    attempts: u32,
    winner: Option<UserId>,
    gave_up: bool,
    expires_at: u64,
    lang: Lang,
}

#[derive(Debug, PartialEq, Eq)]
enum GuessOutcome {
    OutOfRange,
    Correct,
    Wrong(Hint),
}

impl Guessing {
    fn new(host: UserId, max: u32, secret: u32, lang: Lang) -> Self {
        Self {
            secret,
            max,
            host,
            low: 1,
            high: max,
            log: Vec::new(),
            attempts: 0,
            winner: None,
            gave_up: false,
            expires_at: unix_secs() + GAME_TTL.as_secs(),
            lang,
        }
    }

    fn finished(&self) -> bool {
        self.winner.is_some() || self.gave_up
    }

    fn guess(&mut self, user: UserId, value: u32) -> GuessOutcome {
        if !(1..=self.max).contains(&value) {
            return GuessOutcome::OutOfRange;
        }
        self.attempts += 1;
        if value == self.secret {
            self.winner = Some(user);
            self.low = value;
            self.high = value;
            return GuessOutcome::Correct;
        }
        let hint = if value < self.secret {
            self.low = self.low.max(value + 1);
            Hint::Higher
        } else {
            self.high = self.high.min(value - 1);
            Hint::Lower
        };
        self.log.push((user, value, hint));
        GuessOutcome::Wrong(hint)
    }

    /// Closeness of a guess to the hidden number (relative to the range).
    fn heat(&self, value: u32) -> &'static str {
        let distance = value.abs_diff(self.secret) * 100 / self.max;
        match distance {
            0..=2 => self.lang.pick("🔥 kaynıyor", "🔥 boiling"),
            3..=6 => self.lang.pick("♨️ sıcak", "♨️ hot"),
            7..=15 => self.lang.pick("🌤️ ılık", "🌤️ warm"),
            16..=30 => self.lang.pick("🧊 soğuk", "🧊 cold"),
            _ => self.lang.pick("🥶 buz gibi", "🥶 freezing"),
        }
    }
}

static GUESSES: LazyLock<GameStore<Guessing>> = LazyLock::new(GameStore::new);

fn start_guessing(id: u64, host: UserId, max: u32, lang: Lang) -> Value {
    let secret = (random_u64() % u64::from(max)) as u32 + 1;
    let game = Guessing::new(host, max, secret, lang);
    let data = guess_card(id, &game);
    GUESSES.insert(id, game);
    message(RESPONSE_MESSAGE, data)
}

fn guess_modal(id: &str, lang: Lang) -> Value {
    let Some(max) = id
        .parse::<u64>()
        .ok()
        .and_then(|id| GUESSES.with(id, |game| (!game.finished()).then_some(game.max)))
        .flatten()
    else {
        return notice(lang.pick(
            "Bu oyun bitti ya da süresi doldu ⌛ `/sayı-tahmini` ile yenisini başlat.",
            "This game is over or has expired ⌛ Start a new one with `/guess-number`.",
        ));
    };
    json!({
        "type": RESPONSE_MODAL,
        "data": {
            "custom_id": format!("fun:tahmin:{id}:m"),
            "title": lang.pick("🎯 Tahminin ne?", "🎯 What's your guess?"),
            // 4 = text input.
            "components": [row(vec![json!({
                "type": 4,
                "custom_id": GUESS_INPUT,
                "style": 1,
                "label": lang.pick(format!("1 ile {max} arasında bir sayı"), format!("A number between 1 and {max}")),
                "placeholder": format!("{} {}", lang.pick("örn.", "e.g."), max / 2),
                "min_length": 1,
                "max_length": 4,
                "required": true
            })])]
        }
    })
}

fn guess_submit(id: &str, user: UserId, value: &str, lang: Lang) -> Value {
    let Ok(id) = id.parse::<u64>() else {
        return notice(lang.pick("Bu oyun bulunamadı.", "This game could not be found."));
    };
    let Ok(value) = value.trim().parse::<u32>() else {
        return notice(lang.pick("Bu bir sayı değil 🙃", "That's not a number 🙃"));
    };
    let outcome = GUESSES.with(id, |game| {
        if game.finished() {
            return Err(lang
                .pick("Bu oyun çoktan bitti 🏁", "This game is already over 🏁")
                .to_string());
        }
        match game.guess(user, value) {
            GuessOutcome::OutOfRange => Err(lang.pick(
                format!("Sayı 1 ile {} arasında olmalı.", game.max),
                format!("The number must be between 1 and {}.", game.max),
            )),
            outcome => Ok((guess_card(id, game), outcome == GuessOutcome::Correct)),
        }
    });
    match outcome {
        None => notice(lang.pick(
            "Bu oyunun süresi doldu ⌛ `/sayı-tahmini` ile yenisini başlat.",
            "This game has expired ⌛ Start a new one with `/guess-number`.",
        )),
        Some(Err(text)) => notice(&text),
        Some(Ok((card, finished))) => {
            if finished {
                GUESSES.remove(id);
            }
            message(RESPONSE_UPDATE, card)
        }
    }
}

fn guess_give_up(id: &str, user: UserId, lang: Lang) -> Value {
    let Ok(id) = id.parse::<u64>() else {
        return notice(lang.pick("Bu oyun bulunamadı.", "This game could not be found."));
    };
    let outcome = GUESSES.with(id, |game| {
        if game.host != user {
            return Err(lang.pick(
                "Yalnızca oyunu başlatan kişi pes edebilir 🙅",
                "Only the person who started the game can give up 🙅",
            ));
        }
        game.gave_up = true;
        Ok(guess_card(id, game))
    });
    match outcome {
        None => notice(lang.pick("Bu oyunun süresi doldu ⌛", "This game has expired ⌛")),
        Some(Err(text)) => notice(text),
        Some(Ok(card)) => {
            GUESSES.remove(id);
            message(RESPONSE_UPDATE, card)
        }
    }
}

fn guess_card(id: u64, game: &Guessing) -> Value {
    let lang = game.lang;
    let mut children = vec![text(lang.pick(
        format!(
            "## 🎯 Sayı Tahmini\n<@{}> oyunu başlattı: **1–{}** arasında bir sayı tuttum 😏\n-# Herkes tahmin edebilir; ilk bilen kazanır.",
            game.host, game.max
        ),
        format!(
            "## 🎯 Guess the number\n<@{}> started a game: I picked a number from **1–{}** 😏\n-# Anyone can guess; the first to get it wins.",
            game.host, game.max
        ),
    ))];
    children.push(separator(true));

    let mut accent = 0xF1C40F;
    let mut rows = Vec::new();
    if let Some(winner) = game.winner {
        accent = 0x57F287;
        children.push(text(lang.pick(
            format!(
                "## 🎉 <@{winner}> bildi!\nSayı **{}** idi • toplam **{}** tahmin",
                game.secret, game.attempts
            ),
            format!(
                "## 🎉 <@{winner}> got it!\nThe number was **{}** • total guesses: **{}**",
                game.secret, game.attempts
            ),
        )));
    } else if game.gave_up {
        accent = 0x99AAB5;
        children.push(text(lang.pick(
            format!(
                "## 🏳️ Oyun bitti\nSayı **{}** idi. Bir dahaki sefere!",
                game.secret
            ),
            format!(
                "## 🏳️ Game over\nThe number was **{}**. Better luck next time!",
                game.secret
            ),
        )));
    } else {
        children.push(text(format!(
            "### {}: `{}` – `{}`\n`{}`",
            lang.pick("Aralık", "Range"),
            game.low,
            game.high,
            range_bar(game.low, game.high, game.max, 20)
        )));
    }

    if !game.log.is_empty() {
        let first = game.log.len().saturating_sub(GUESS_LOG_LINES);
        let lines = game.log[first..]
            .iter()
            .rev()
            .map(|(user, value, hint)| {
                let arrow = match hint {
                    Hint::Higher => lang.pick("⬆️ daha büyük", "⬆️ higher"),
                    Hint::Lower => lang.pick("⬇️ daha küçük", "⬇️ lower"),
                };
                format!("<@{user}> `{value}` {arrow} · {}", game.heat(*value))
            })
            .collect::<Vec<_>>()
            .join("\n");
        children.push(text(format!(
            "**{}**\n{lines}",
            lang.pick("Son tahminler", "Latest guesses")
        )));
    }

    if game.finished() {
        rows.push(row(vec![button(
            STYLE_PRIMARY,
            lang.pick("Yeni oyun", "New game"),
            "🔁",
            &format!(
                "fun:tahmin:new:{}{}",
                game.max,
                lang.pick("", ENGLISH_SUFFIX)
            ),
        )]));
    } else {
        children.push(text(lang.pick(
            format!(
                "-# {} tahmin yapıldı • <t:{}:R> sona erer",
                game.attempts, game.expires_at
            ),
            format!(
                "-# Guesses so far: {} • ends <t:{}:R>",
                game.attempts, game.expires_at
            ),
        )));
        rows.push(row(vec![
            button(
                STYLE_SUCCESS,
                lang.pick("Tahmin et", "Guess"),
                "🎯",
                &format!("fun:tahmin:{id}:g"),
            ),
            button(
                STYLE_DANGER,
                lang.pick("Pes et", "Give up"),
                "🏳️",
                &format!("fun:tahmin:{id}:x"),
            ),
        ]));
    }

    let mut components = vec![container(Some(accent), children)];
    components.extend(rows);
    v2_message(components)
}

/// Shows the possible range in a bar of `width` cells: `░░▓▓▓▓▓░░░`.
fn range_bar(low: u32, high: u32, max: u32, width: u32) -> String {
    (0..width)
        .map(|cell| {
            let start = cell * max / width + 1;
            let end = (cell + 1) * max / width;
            if end >= low && start <= high {
                '▓'
            } else {
                '░'
            }
        })
        .collect()
}

// Magic 8 ball

/// Answers: (Turkish, English, card color).
const EIGHT_BALL: [(&str, &str, u32); 16] = [
    ("Kesinlikle evet. ✨", "Definitely yes. ✨", 0x57F287),
    ("Hiç şüphen olmasın. 💯", "No doubt about it. 💯", 0x57F287),
    (
        "Yıldızlar \"evet\" diyor. 🌟",
        "The stars say \"yes\". 🌟",
        0x57F287,
    ),
    ("Büyük ihtimalle. 👍", "Very likely. 👍", 0x57F287),
    (
        "Görünüşe göre iyi. 😌",
        "Looking good from here. 😌",
        0x57F287,
    ),
    (
        "İşaretler evet diyor. 🧭",
        "All signs point to yes. 🧭",
        0x57F287,
    ),
    (
        "Belirsiz, tekrar sor. 🌫️",
        "Too foggy, ask again. 🌫️",
        0xFEE75C,
    ),
    (
        "Şimdi söylemesem daha iyi. 🤐",
        "Better not tell you right now. 🤐",
        0xFEE75C,
    ),
    (
        "Bir çay demle, sonra konuşalım. 🫖",
        "Put the kettle on, then we'll talk. 🫖",
        0xFEE75C,
    ),
    (
        "Konsantre ol ve tekrar sor. 🧘",
        "Concentrate and ask again. 🧘",
        0xFEE75C,
    ),
    ("Buna güvenme. 🙅", "Don't count on it. 🙅", 0xED4245),
    ("Cevabım hayır. ❌", "My answer is no. ❌", 0xED4245),
    (
        "Kaynaklarım \"hayır\" diyor. 📉",
        "My sources say \"no\". 📉",
        0xED4245,
    ),
    ("Hiç sanmıyorum. 🤨", "I highly doubt it. 🤨", 0xED4245),
    ("Rüyanda görürsün. 😴", "In your dreams. 😴", 0xED4245),
    (
        "Evren güldü ve konuyu değiştirdi. 🌌",
        "The universe laughed and changed the subject. 🌌",
        0xED4245,
    ),
];

fn eight_ball_response(asker: UserId, question: &str, lang: Lang) -> Value {
    let (tr, en, accent) = EIGHT_BALL[(random_u64() % EIGHT_BALL.len() as u64) as usize];
    let question = escape_markdown(&truncate_chars(question, 200)).replace('\n', " ");
    let card = container(
        Some(accent),
        vec![
            text(format!(
                "## 🎱 {}\n> {question}",
                lang.pick("Sihirli 8 Top", "Magic 8 ball")
            )),
            separator(true),
            text(format!("### {}", lang.pick(tr, en))),
            text(format!(
                "-# <@{asker}> {}",
                lang.pick(
                    "sordu • top sallandı, kader konuştu",
                    "asked • the ball was shaken, fate has spoken"
                )
            )),
        ],
    );
    message(RESPONSE_MESSAGE, v2_message(vec![card]))
}

// Bomb defusal

/// Wires of the bomb: (emoji, Turkish name, English name). The array order is also the distance order of the hints.
const WIRES: [(&str, &str, &str); 9] = [
    ("🔴", "Kırmızı", "Red"),
    ("🟠", "Turuncu", "Orange"),
    ("🟡", "Sarı", "Yellow"),
    ("🟢", "Yeşil", "Green"),
    ("🔵", "Mavi", "Blue"),
    ("🟣", "Mor", "Purple"),
    ("🟤", "Kahverengi", "Brown"),
    ("⚫", "Siyah", "Black"),
    ("⚪", "Beyaz", "White"),
];

/// Distance of a safely cut wire to the bomb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Clue {
    Adjacent,
    Near,
    Far,
}

impl Clue {
    fn between(wire: usize, bomb: usize) -> Self {
        match wire.abs_diff(bomb) {
            0 | 1 => Clue::Adjacent,
            2 => Clue::Near,
            _ => Clue::Far,
        }
    }

    fn label(self, lang: Lang) -> &'static str {
        match self {
            Clue::Adjacent => lang.pick(
                "🔥 bomba hemen yanında!",
                "🔥 the bomb is right next to it!",
            ),
            Clue::Near => lang.pick("♨️ bomba iki kablo ötede", "♨️ the bomb is two wires away"),
            Clue::Far => lang.pick("❄️ bomba uzakta", "❄️ the bomb is far away"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BombResult {
    Exploded { loser: usize },
    Forfeit { loser: usize },
}

struct Bomb {
    players: [UserId; 2],
    /// Is the second player this bot? (It cuts as soon as it is its turn.)
    bot_rival: bool,
    /// Position of the bomb.
    armed_wire: usize,
    /// Index of the current player in `players`.
    turn: usize,
    /// Safe wires cut so far: (player, wire, hint).
    cuts: Vec<(usize, usize, Clue)>,
    result: Option<BombResult>,
    expires_at: u64,
    lang: Lang,
}

impl Bomb {
    fn new(
        challenger: UserId,
        rival: UserId,
        bot_rival: bool,
        armed_wire: usize,
        first: usize,
        lang: Lang,
    ) -> Self {
        let mut game = Self {
            players: [challenger, rival],
            bot_rival,
            armed_wire,
            turn: first,
            cuts: Vec::new(),
            result: None,
            expires_at: unix_secs() + GAME_TTL.as_secs(),
            lang,
        };
        game.bot_turn();
        game
    }

    fn index_of(&self, user: UserId) -> Option<usize> {
        self.players.iter().position(|player| *player == user)
    }

    fn is_cut(&self, wire: usize) -> bool {
        self.cuts.iter().any(|(_, cut, _)| *cut == wire)
    }

    /// `lang` is the language of the player, who alone sees the error.
    fn cut(&mut self, player: usize, wire: usize, lang: Lang) -> Result<(), &'static str> {
        if self.result.is_some() {
            return Err(lang.pick(
                "Bu bomba çoktan patladı 💥",
                "This bomb already went off 💥",
            ));
        }
        if player != self.turn {
            return Err(lang.pick(
                "Sıra sende değil ⏳ Rakibinin kesmesini bekle.",
                "It's not your turn ⏳ Wait for your rival to cut.",
            ));
        }
        if wire >= WIRES.len() || self.is_cut(wire) {
            return Err(lang.pick("Bu kablo zaten kesildi ✂️", "This wire is already cut ✂️"));
        }
        self.apply(player, wire);
        self.bot_turn();
        Ok(())
    }

    fn apply(&mut self, player: usize, wire: usize) {
        if wire == self.armed_wire {
            self.result = Some(BombResult::Exploded { loser: player });
            return;
        }
        self.cuts
            .push((player, wire, Clue::between(wire, self.armed_wire)));
        self.turn = 1 - player;
    }

    fn bot_turn(&mut self) {
        if self.bot_rival && self.turn == 1 && self.result.is_none() {
            let wire = self.bot_choice();
            self.apply(1, wire);
        }
    }

    /// Possible bomb positions that do not contradict the hints so far.
    fn suspects(&self) -> Vec<usize> {
        (0..WIRES.len())
            .filter(|wire| {
                !self.is_cut(*wire)
                    && self
                        .cuts
                        .iter()
                        .all(|(_, cut, clue)| Clue::between(*cut, *wire) == *clue)
            })
            .collect()
    }

    /// The bot reads the hints: cuts a certainly safe wire if there is one, otherwise a random one.
    fn bot_choice(&self) -> usize {
        let suspects = self.suspects();
        let uncut: Vec<usize> = (0..WIRES.len())
            .filter(|wire| !self.is_cut(*wire))
            .collect();
        let safe: Vec<usize> = uncut
            .iter()
            .copied()
            .filter(|wire| !suspects.contains(wire))
            .collect();
        let pool = if safe.is_empty() { &uncut } else { &safe };
        pool[(random_u64() % pool.len() as u64) as usize]
    }

    fn forfeit(&mut self, player: usize) {
        self.result = Some(BombResult::Forfeit { loser: player });
    }
}

static BOMBS: LazyLock<GameStore<Bomb>> = LazyLock::new(GameStore::new);

fn start_bomb(
    id: InteractionId,
    challenger: UserId,
    rival: UserId,
    resolved: &CommandDataResolved,
    bot_id: UserId,
    lang: Lang,
) -> Value {
    if rival == challenger {
        return notice(lang.pick(
            "Kendi bombanı kendin mi keseceksin? Bir rakip seç 💣",
            "Defusing your own bomb? Pick a rival 💣",
        ));
    }
    let rival_is_bot = resolved.users.get(&rival).is_some_and(|user| user.bot);
    if rival_is_bot && rival != bot_id {
        return notice(lang.pick(
            "Bu bot kablo kesmeye yanaşmıyor 🤖 Bana meydan okuyabilirsin ama!",
            "That bot won't go near the wires 🤖 You can challenge me, though!",
        ));
    }
    new_bomb(id.get(), challenger, rival, rival == bot_id, lang)
}

fn new_bomb(id: u64, challenger: UserId, rival: UserId, bot_rival: bool, lang: Lang) -> Value {
    let bomb = (random_u64() % WIRES.len() as u64) as usize;
    let first = (random_u64() % 2) as usize;
    let game = Bomb::new(challenger, rival, bot_rival, bomb, first, lang);
    let mut data = bomb_card(id, &game);
    // Only the invitation notifies the opponent; cuts are silent.
    if !bot_rival {
        data["allowed_mentions"] = allowed_users(&[rival]);
    }
    BOMBS.insert(id, game);
    message(RESPONSE_MESSAGE, data)
}

fn bomb_click(id: &str, code: &str, clicker: UserId, lang: Lang) -> Value {
    let Ok(id) = id.parse::<u64>() else {
        return notice(lang.pick("Bu bomba bulunamadı.", "This bomb could not be found."));
    };
    let outcome = BOMBS.with(id, |game| {
        let Some(index) = game.index_of(clicker) else {
            return Err(lang.pick(
                "Bu bomba senin değil 👀 `/bomba` ile kendininkini kur.",
                "This is not your bomb 👀 Set up your own with `/bomb`.",
            ));
        };
        if game.bot_rival && index == 1 {
            return Err(lang.pick("Bot kendi adına keser 🤖", "The bot cuts for itself 🤖"));
        }
        if code == "x" {
            if game.result.is_none() {
                game.forfeit(index);
            }
        } else {
            let Ok(wire) = code.parse::<usize>() else {
                return Err(lang.pick("Geçersiz kablo.", "Invalid wire."));
            };
            game.cut(index, wire, lang)?;
        }
        Ok((bomb_card(id, game), game.result.is_some()))
    });

    match outcome {
        None => notice(lang.pick(
            "Bu bombanın süresi doldu ⌛ `/bomba` ile yenisini kur.",
            "This bomb has expired ⌛ Set up a new one with `/bomb`.",
        )),
        Some(Err(text)) => notice(text),
        Some(Ok((card, finished))) => {
            if finished {
                BOMBS.remove(id);
            }
            message(RESPONSE_UPDATE, card)
        }
    }
}

fn bomb_card(id: u64, game: &Bomb) -> Value {
    let [a, b] = game.players;
    let lang = game.lang;
    let mut children = vec![
        text(format!(
            "## 💣 {}\n<@{a}> **vs** <@{b}>\n-# {}",
            lang.pick("Bomba İmha", "Bomb disposal"),
            lang.pick(
                "Sırayla birer kablo kesin; bombayı kesen kaybeder. Her güvenli kablo, bombanın ne kadar yakında olduğunu fısıldar.",
                "Take turns cutting one wire; whoever cuts the bomb loses. Every safe wire whispers how close the bomb is.",
            )
        )),
        separator(true),
    ];

    let strip = WIRES
        .iter()
        .enumerate()
        .map(|(wire, (emoji, ..))| match game.result {
            Some(BombResult::Exploded { .. }) if wire == game.armed_wire => "💥",
            Some(BombResult::Forfeit { .. }) if wire == game.armed_wire => "💣",
            _ if game.is_cut(wire) => "✂️",
            _ => *emoji,
        })
        .collect::<Vec<_>>()
        .join(" ");
    children.push(text(format!("### {strip}")));

    if !game.cuts.is_empty() {
        let lines = game
            .cuts
            .iter()
            .enumerate()
            .map(|(number, (player, wire, clue))| {
                let (emoji, tr, en) = WIRES[*wire];
                format!(
                    "`{}.` <@{}> {emoji} {} → {}",
                    number + 1,
                    game.players[*player],
                    lang.pick(tr, en),
                    clue.label(lang)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        children.push(text(format!(
            "**{}**\n{lines}",
            lang.pick("Kesilenler", "Cut so far")
        )));
    }

    let mut accent = 0xE67E22;
    let mut rows = Vec::new();
    if let Some(result) = game.result {
        let line = match result {
            BombResult::Exploded { loser } => {
                accent = 0xED4245;
                format!(
                    "## 💥 BOOM! <@{}> {}, <@{}> {}",
                    game.players[loser],
                    lang.pick("bombayı patlattı", "set off the bomb"),
                    game.players[1 - loser],
                    lang.pick("kazandı!", "wins!")
                )
            }
            BombResult::Forfeit { loser } => {
                accent = 0xFEE75C;
                let [loser, winner] = [loser, 1 - loser].map(|index| game.players[index]);
                let (emoji, tr, en) = WIRES[game.armed_wire];
                lang.pick(
                    format!("## 🏳️ <@{loser}> kaçtı, <@{winner}> kazandı!\n-# Bomba {emoji} {tr} kablodaydı."),
                    format!("## 🏳️ <@{loser}> ran away, <@{winner}> wins!\n-# The bomb was on the {emoji} {en} wire."),
                )
            }
        };
        children.push(separator(true));
        children.push(text(line));
        rows.push(row(vec![button(
            STYLE_PRIMARY,
            lang.pick("Rövanş", "Rematch"),
            "🔁",
            &format!("fun:bomba:rematch:{a}:{b}{}", lang.pick("", ENGLISH_SUFFIX)),
        )]));
    } else {
        let last = if WIRES.len() - game.cuts.len() == 1 {
            lang.pick(" • Son kablo kaldı… 😰", " • One wire left… 😰")
        } else {
            ""
        };
        children.push(text(lang.pick(
            format!(
                "### ✂️ Sıra: <@{}>{last}\n-# <t:{}:R> sona erer",
                game.players[game.turn], game.expires_at
            ),
            format!(
                "### ✂️ Turn: <@{}>{last}\n-# Ends <t:{}:R>",
                game.players[game.turn], game.expires_at
            ),
        )));
        let mut buttons: Vec<Value> = WIRES
            .iter()
            .enumerate()
            .map(|(wire, (emoji, ..))| {
                let cut = game.is_cut(wire);
                json!({
                    "type": components::BUTTON,
                    "style": STYLE_SECONDARY,
                    "emoji": { "name": if cut { "✂️" } else { *emoji } },
                    "custom_id": format!("fun:bomba:{id}:{wire}"),
                    "disabled": cut,
                })
            })
            .collect();
        buttons.push(button(
            STYLE_DANGER,
            lang.pick("Kaç", "Run"),
            "🏳️",
            &format!("fun:bomba:{id}:x"),
        ));
        let second = buttons.split_off(5);
        rows.push(row(buttons));
        rows.push(row(second));
    }

    let mut components = vec![container(Some(accent), children)];
    components.extend(rows);
    v2_message(components)
}

// Reflex

/// Range of the random wait before the light turns green.
const REFLEX_DELAY_MS: std::ops::Range<u64> = 2_000..7_000;
/// Time until the round closes if nobody presses after the green light.
const REFLEX_WINDOW: Duration = Duration::from_secs(30);
/// Maximum early pressers named on the card.
const REFLEX_SHOWN_FALSE_STARTS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReflexPhase {
    Waiting,
    Go { at_ms: u64 },
    Done,
}

struct Reflex {
    host: UserId,
    phase: ReflexPhase,
    false_starts: Vec<UserId>,
    /// Winner and reaction time (ms).
    winner: Option<(UserId, u64)>,
    expires_at: u64,
    lang: Lang,
}

#[derive(Debug, PartialEq, Eq)]
enum ReflexClick {
    FalseStart,
    AlreadyOut,
    Won,
    TooLate,
}

impl Reflex {
    fn new(host: UserId, lang: Lang) -> Self {
        Self {
            host,
            phase: ReflexPhase::Waiting,
            false_starts: Vec::new(),
            winner: None,
            expires_at: unix_secs() + GAME_TTL.as_secs(),
            lang,
        }
    }

    fn click(&mut self, user: UserId, now_ms: u64) -> ReflexClick {
        if self.false_starts.contains(&user) {
            return ReflexClick::AlreadyOut;
        }
        match self.phase {
            ReflexPhase::Waiting => {
                self.false_starts.push(user);
                ReflexClick::FalseStart
            }
            ReflexPhase::Go { at_ms } => {
                self.winner = Some((user, now_ms.saturating_sub(at_ms)));
                self.phase = ReflexPhase::Done;
                ReflexClick::Won
            }
            ReflexPhase::Done => ReflexClick::TooLate,
        }
    }
}

static REFLEXES: LazyLock<GameStore<Reflex>> = LazyLock::new(GameStore::new);

/// Opens the round, then turns the light on in the background and closes the round on timeout.
///
/// The waiting card is never updated (early pressers get only a hidden warning), so the timer's
/// "green" edit cannot be undone by a late click response.
async fn start_reflex(ctx: &Context, id: InteractionId, token: &str, host: UserId, lang: Lang) {
    let key = id.get();
    let game = Reflex::new(host, lang);
    let response = message(RESPONSE_MESSAGE, reflex_card(key, &game));
    REFLEXES.insert(key, game);
    respond(ctx, id, token, &response).await;

    let http = ctx.http.clone();
    let token = token.to_string();
    tokio::spawn(async move {
        let span = REFLEX_DELAY_MS.end - REFLEX_DELAY_MS.start;
        let delay = REFLEX_DELAY_MS.start + random_u64() % span;
        tokio::time::sleep(Duration::from_millis(delay)).await;

        // The round starts only once the button is green in Discord: anyone pressing red before
        // that is out.
        let Some(card) = REFLEXES.with(key, |game| {
            game.phase = ReflexPhase::Go { at_ms: 0 };
            let card = reflex_card(key, game);
            game.phase = ReflexPhase::Waiting;
            card
        }) else {
            return;
        };
        if let Err(err) = http
            .edit_original_interaction_response(&token, &card, Vec::new())
            .await
        {
            warn!(
                interaction = key,
                "Reflex light could not be turned on: {err:?}"
            );
            REFLEXES.remove(key);
            return;
        }
        REFLEXES.with(key, |game| {
            game.phase = ReflexPhase::Go {
                at_ms: unix_millis(),
            };
        });

        tokio::time::sleep(REFLEX_WINDOW).await;
        let card = REFLEXES
            .with(key, |game| {
                matches!(game.phase, ReflexPhase::Go { .. }).then(|| {
                    game.phase = ReflexPhase::Done;
                    reflex_card(key, game)
                })
            })
            .flatten();
        if let Some(card) = card {
            REFLEXES.remove(key);
            if let Err(err) = http
                .edit_original_interaction_response(&token, &card, Vec::new())
                .await
            {
                warn!(
                    interaction = key,
                    "Reflex round could not be closed: {err:?}"
                );
            }
        }
    });
}

fn reflex_click(id: &str, clicker: UserId, lang: Lang) -> Value {
    let Ok(id) = id.parse::<u64>() else {
        return notice(lang.pick("Bu tur bulunamadı.", "This round could not be found."));
    };
    let now = unix_millis();
    let outcome = REFLEXES.with(id, |game| match game.click(clicker, now) {
        ReflexClick::FalseStart => Err(lang.pick(
            "🚫 Erken bastın! Bu turda elendin.",
            "🚫 Too early! You're out of this round.",
        )),
        ReflexClick::AlreadyOut => Err(lang.pick(
            "Erken bastığın için bu turda yoksun 🙈",
            "You pressed too early, so you're sitting this round out 🙈",
        )),
        ReflexClick::TooLate => {
            Err(lang.pick("Geç kaldın, tur bitti ⌛", "Too late, the round is over ⌛"))
        }
        ReflexClick::Won => Ok(reflex_card(id, game)),
    });
    match outcome {
        None => notice(lang.pick(
            "Bu tur bitti ya da süresi doldu ⌛ `/refleks` ile yenisini başlat.",
            "This round is over or has expired ⌛ Start a new one with `/reflex`.",
        )),
        Some(Err(text)) => notice(text),
        Some(Ok(card)) => {
            REFLEXES.remove(id);
            message(RESPONSE_UPDATE, card)
        }
    }
}

fn reflex_rating(ms: u64, lang: Lang) -> &'static str {
    match ms {
        0..=249 => lang.pick("🦅 Şimşek gibi!", "🦅 Quick as lightning!"),
        250..=399 => lang.pick("🐆 Çok çevik", "🐆 Very nimble"),
        400..=699 => lang.pick("🐇 Fena değil", "🐇 Not bad"),
        700..=1199 => lang.pick("🐢 Biraz uykulu", "🐢 A bit sleepy"),
        _ => lang.pick("🦥 Kahve lazım", "🦥 Needs coffee"),
    }
}

fn reflex_card(id: u64, game: &Reflex) -> Value {
    let lang = game.lang;
    let new_round = || {
        let custom_id = format!("fun:refleks:new{}", lang.pick("", ENGLISH_SUFFIX));
        button(
            STYLE_PRIMARY,
            lang.pick("Yeni tur", "New round"),
            "🔁",
            &custom_id,
        )
    };
    let (accent, mut children, action) = match (game.phase, game.winner) {
        (ReflexPhase::Waiting, _) => (
            0xED4245,
            vec![text(lang.pick(
                format!("## 🔴 Bekle…\n<@{}> bir refleks turu başlattı. Işık **yeşile** dönünce ilk basan kazanır!\n-# Erken basan elenir • herkes katılabilir", game.host),
                format!("## 🔴 Wait for it…\n<@{}> started a reflex round. The first to press once the light turns **green** wins!\n-# Press early and you're out • anyone can join", game.host),
            ))],
            button(STYLE_DANGER, lang.pick("Bekle…", "Wait…"), "🔴", &format!("fun:refleks:{id}")),
        ),
        (ReflexPhase::Go { .. }, _) => (
            0x57F287,
            vec![text(lang.pick("## 🟢 ŞİMDİ! BAS!", "## 🟢 NOW! PRESS!"))],
            button(STYLE_SUCCESS, lang.pick("BAS!", "PRESS!"), "🟢", &format!("fun:refleks:{id}")),
        ),
        (ReflexPhase::Done, Some((winner, ms))) => (
            0xF1C40F,
            vec![text(format!(
                "## ⚡ <@{winner}> {}\n### `{ms} ms` · {}\n-# {}",
                lang.pick("kazandı!", "wins!"),
                reflex_rating(ms, lang),
                lang.pick("Süreye ağ gecikmesi de dahil.", "The time includes network delay.")
            ))],
            new_round(),
        ),
        (ReflexPhase::Done, None) => (
            0x99AAB5,
            vec![text(
                lang.pick("## 😴 Kimse basmadı\nIşık yandı, söndü… herkes uyuyakalmış.", "## 😴 Nobody pressed\nThe light came on, the light went out… everyone fell asleep."),
            )],
            new_round(),
        ),
    };

    if game.phase != ReflexPhase::Waiting && !game.false_starts.is_empty() {
        let mut names = game
            .false_starts
            .iter()
            .take(REFLEX_SHOWN_FALSE_STARTS)
            .map(|user| format!("<@{user}>"))
            .collect::<Vec<_>>()
            .join(" ");
        let hidden = game
            .false_starts
            .len()
            .saturating_sub(REFLEX_SHOWN_FALSE_STARTS);
        if hidden > 0 {
            names.push_str(&format!(" +{hidden}"));
        }
        children.push(separator(true));
        children.push(text(format!(
            "🚫 {}: {names}",
            lang.pick("Erken basanlar", "Pressed too early")
        )));
    }

    v2_message(vec![container(Some(accent), children), row(vec![action])])
}

// Coffee fortune

/// Name and meaning.
type SymbolText = (&'static str, &'static str);
/// Shapes that can appear in the cup: (emoji, Turkish, English).
const FORTUNE_SYMBOLS: [(&str, SymbolText, SymbolText); 14] = [
    (
        "🐦",
        ("Kuş", "Yakında kapını güzel bir haber çalacak."),
        ("Bird", "Good news will soon come knocking."),
    ),
    (
        "🐟",
        ("Balık", "Bereket yolda; elin para görecek."),
        ("Fish", "Plenty is on its way; money is coming to hand."),
    ),
    (
        "🛣️",
        ("Yol", "Uzun ya da kısa, bir yolculuk görünüyor."),
        ("Road", "Long or short, there is a trip ahead."),
    ),
    (
        "💍",
        ("Yüzük", "Bir söz, bir bağlılık… belki bir teklif."),
        ("Ring", "A promise, a bond… maybe even a proposal."),
    ),
    (
        "🧿",
        ("Göz", "Biri seni kıskanıyor; nazarlığını yanından ayırma."),
        ("Eye", "Someone envies you; keep your lucky charm close."),
    ),
    (
        "🌳",
        ("Ağaç", "Köklerin sağlam, büyüme zamanın geldi."),
        ("Tree", "Your roots are strong, now it is time to grow."),
    ),
    (
        "🐍",
        ("Yılan", "Çevrende sinsi biri var, sırlarını sakla."),
        ("Snake", "Someone around you is sly, so guard your secrets."),
    ),
    (
        "⛰️",
        ("Dağ", "Önünde bir engel var ama zirve seni bekliyor."),
        (
            "Mountain",
            "There is an obstacle ahead, but the summit is waiting for you.",
        ),
    ),
    (
        "🗝️",
        ("Anahtar", "Uzun süredir kapalı bir kapı açılmak üzere."),
        (
            "Key",
            "A door that has been shut for ages is about to open.",
        ),
    ),
    (
        "🌙",
        ("Hilal", "Yepyeni bir başlangıç doğuyor."),
        ("Crescent moon", "A brand new beginning is rising."),
    ),
    (
        "🐎",
        ("At", "Bir dileğin dörtnala gerçekleşmeye geliyor."),
        ("Horse", "One of your wishes is galloping toward you."),
    ),
    (
        "🏠",
        ("Ev", "Evine huzur geliyor; belki bir taşınma."),
        ("House", "Peace is coming to your home; maybe a move too."),
    ),
    (
        "❤️",
        ("Kalp", "Gönül işleri hareketleniyor."),
        ("Heart", "Matters of the heart are heating up."),
    ),
    (
        "✉️",
        ("Mektup", "Uzaklardan bir mesaj alacaksın."),
        ("Letter", "A message will reach you from far away."),
    ),
];

const FORTUNE_COLORS: [(&str, &str); 8] = [
    ("Lacivert", "Navy"),
    ("Bordo", "Burgundy"),
    ("Fıstık yeşili", "Pistachio green"),
    ("Hardal", "Mustard"),
    ("Lila", "Lilac"),
    ("Turkuaz", "Turquoise"),
    ("Mercan", "Coral"),
    ("Gece mavisi", "Midnight blue"),
];

/// Turkish time (UTC+3): the fortune renews at local midnight.
const FORTUNE_UTC_OFFSET: u64 = 3 * 3600;

fn fortune_day(now: u64) -> u64 {
    (now + FORTUNE_UTC_OFFSET) / 86_400
}

/// A person's fortune for the day: the same however often it is asked.
fn fortune_response(user: UserId, asker: UserId, day: u64, lang: Lang) -> Value {
    let seed = splitmix64(user.get() ^ splitmix64(day ^ 0x6b61_6876_6566_616c));
    let pick = |salt: u64, len: usize| (splitmix64(seed.wrapping_add(salt)) % len as u64) as usize;

    let first = pick(1, FORTUNE_SYMBOLS.len());
    let mut second = pick(2, FORTUNE_SYMBOLS.len() - 1);
    if second >= first {
        second += 1;
    }
    let symbols = [first, second]
        .map(|index| {
            let (emoji, tr, en) = FORTUNE_SYMBOLS[index];
            let (name, meaning) = lang.pick(tr, en);
            format!("### {emoji} {name}\n{meaning}")
        })
        .join("\n");
    let meters = [
        (lang.pick("💗 Aşk", "💗 Love"), 3),
        (lang.pick("💰 Para", "💰 Money"), 4),
        (lang.pick("🌿 Sağlık", "🌿 Health"), 5),
    ]
    .map(|(name, salt)| {
        let value = pick(salt, 101) as u8;
        format!("{name} `{}` {}", bar(value, 8), lang.percent(value))
    })
    .join("\n");
    let (color_tr, color_en) = FORTUNE_COLORS[pick(7, FORTUNE_COLORS.len())];
    let refresh = (day + 1) * 86_400 - FORTUNE_UTC_OFFSET;

    let mut footer = lang.pick(
        format!("-# Fal yalan, gönül hoş olsun • fincan <t:{refresh}:R> tazelenir"),
        format!("-# Just for fun, but a little hope never hurts • fresh cup <t:{refresh}:R>"),
    );
    if asker != user {
        footer.push_str(&lang.pick(
            format!(" • <@{asker}> baktı"),
            format!(" • read by <@{asker}>"),
        ));
    }
    let card = container(
        Some(0x6F4E37),
        vec![
            text(format!(
                "## ☕ {}\n<@{user}> {}",
                lang.pick("Kahve Falı", "Coffee reading"),
                lang.pick(
                    "fincanını kapattı, soğuttu, çevirdi…",
                    "flipped the cup, let it cool and turned it back over…"
                )
            )),
            separator(true),
            text(symbols),
            separator(true),
            text(meters),
            text(format!(
                "🍀 {}: **{}** · 🎨 {}: **{}**",
                lang.pick("Şanslı sayın", "Your lucky number"),
                pick(6, 99) + 1,
                lang.pick("Şanslı rengin", "Your lucky color"),
                lang.pick(color_tr, color_en)
            )),
            text(footer),
        ],
    );
    message(RESPONSE_MESSAGE, v2_message(vec![card]))
}

// Shared helpers

/// Games in memory; expired ones are removed on every access.
struct GameStore<T> {
    games: Mutex<HashMap<u64, T>>,
}

trait Expiring {
    fn expires_at(&self) -> u64;
}

impl Expiring for Duel {
    fn expires_at(&self) -> u64 {
        self.expires_at
    }
}

impl Expiring for Guessing {
    fn expires_at(&self) -> u64 {
        self.expires_at
    }
}

impl Expiring for Bomb {
    fn expires_at(&self) -> u64 {
        self.expires_at
    }
}

impl Expiring for Reflex {
    fn expires_at(&self) -> u64 {
        self.expires_at
    }
}

impl<T: Expiring> GameStore<T> {
    fn new() -> Self {
        Self {
            games: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, T>> {
        // A poisoned lock (a click that panicked) must not lock all games.
        let mut games = self
            .games
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = unix_secs();
        games.retain(|_, game| game.expires_at() > now);
        games
    }

    fn insert(&self, id: u64, game: T) {
        let mut games = self.lock();
        if games.len() >= MAX_GAMES
            && let Some(oldest) = games
                .iter()
                .min_by_key(|(_, game)| game.expires_at())
                .map(|(id, _)| *id)
        {
            games.remove(&oldest);
        }
        games.insert(id, game);
    }

    fn with<R>(&self, id: u64, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        self.lock().get_mut(&id).map(f)
    }

    fn remove(&self, id: u64) {
        self.lock().remove(&id);
    }
}

fn user_option(command: &CommandInteraction, name: &str) -> Option<UserId> {
    command
        .data
        .options
        .iter()
        .find_map(|option| match &option.value {
            CommandDataOptionValue::User(id) if option.name == name => Some(*id),
            _ => None,
        })
}

fn integer_option(command: &CommandInteraction, name: &str) -> Option<i64> {
    command
        .data
        .options
        .iter()
        .find_map(|option| match &option.value {
            CommandDataOptionValue::Integer(value) if option.name == name => Some(*value),
            _ => None,
        })
}

/// Percentage bar of the form `▰▰▰▰▱▱`.
fn bar(percent: u8, width: usize) -> String {
    let filled = (usize::from(percent.min(100)) * width + 50) / 100;
    "▰".repeat(filled) + &"▱".repeat(width - filled)
}

fn message(kind: u8, data: Value) -> Value {
    let mut message = json!({ "type": kind });
    message["data"] = data;
    message
}

/// Plain text response visible only to the clicking user.
fn notice(content: &str) -> Value {
    message(
        RESPONSE_MESSAGE,
        json!({ "content": content, "flags": EPHEMERAL_FLAG }),
    )
}

fn v2_message(components: Vec<Value>) -> Value {
    let mut message = json!({
        "flags": COMPONENTS_V2_FLAG,
        "allowed_mentions": allowed_users(&[]),
    });
    message["components"] = Value::Array(components);
    message
}

fn allowed_users(users: &[UserId]) -> Value {
    json!({
        "parse": [],
        "users": users.iter().map(std::string::ToString::to_string).collect::<Vec<_>>(),
    })
}

fn separator(divider: bool) -> Value {
    components::separator(divider, 1)
}

fn gallery(urls: &[&str]) -> Value {
    let items: Vec<Value> = urls
        .iter()
        .map(|url| json!({ "media": { "url": url } }))
        .collect();
    json!({ "type": components::MEDIA_GALLERY, "items": items })
}

fn button(style: u8, label: &str, emoji: &str, custom_id: &str) -> Value {
    json!({
        "type": components::BUTTON,
        "style": style,
        "label": label,
        "emoji": { "name": emoji },
        "custom_id": custom_id,
    })
}

fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        // Without OS randomness a clock-based seed is good enough (a game, not security).
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos() as u64)
            .unwrap_or_default();
        return splitmix64(nanos);
    }
    u64::from_le_bytes(bytes)
}

/// Stable mixing function: `DefaultHasher` may change between Rust versions, and the match score
/// must not change with updates.
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: u64) -> UserId {
        UserId::new(id)
    }

    /// Total length of all `Text Display` contents in the card body.
    fn text_chars(value: &Value) -> usize {
        match value {
            Value::Object(map) => {
                let own = if map.get("type") == Some(&json!(10)) {
                    map["content"].as_str().map_or(0, |s| s.chars().count())
                } else {
                    0
                };
                own + map.values().map(text_chars).sum::<usize>()
            }
            Value::Array(items) => items.iter().map(text_chars).sum(),
            _ => 0,
        }
    }

    fn custom_ids(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                if let Some(id) = map.get("custom_id").and_then(Value::as_str) {
                    out.push(id.to_string());
                }
                map.values().for_each(|v| custom_ids(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| custom_ids(v, out)),
            _ => {}
        }
    }

    #[test]
    fn compatibility_is_symmetric_and_stable() {
        let (a, b) = (user(111_111_111_111), user(222_222_222_222));
        let ab = compatibility(a, b);
        let ba = compatibility(b, a);
        assert_eq!(ab.score, ba.score);
        assert_eq!(ab.traits, ba.traits);
        assert!(ab.score <= 100);
        assert!(ab.traits.iter().all(|value| *value <= 100));
        // Fixed seed: the score must not change between versions.
        assert_eq!(compatibility(a, b).score, ab.score);
    }

    #[test]
    fn self_love_is_perfect() {
        let result = compatibility(user(5), user(5));
        assert_eq!(result.score, 100);
        assert_eq!(result.traits, [100; TRAITS.len()]);
    }

    #[test]
    fn scores_spread_across_the_range() {
        let scores: Vec<u8> = (1..400)
            .map(|i| compatibility(user(i), user(i * 7919 + 13)).score)
            .collect();
        assert!(scores.iter().any(|s| *s < 20));
        assert!(scores.iter().any(|s| *s > 80));
    }

    #[test]
    fn ship_name_merges_halves() {
        assert_eq!(ship_name("Ayşe", "Mehmet", Lang::Tr), "Aymet");
        assert_eq!(ship_name("Ali", "Can", Lang::Tr), "Alan");
        assert_eq!(ship_name("🌸", "Can", Lang::Tr), "Bilinmeyen Ship");
    }

    #[test]
    fn bar_has_fixed_width() {
        assert_eq!(bar(0, 10), "▱▱▱▱▱▱▱▱▱▱");
        assert_eq!(bar(100, 10), "▰▰▰▰▰▰▰▰▰▰");
        assert_eq!(bar(50, 8).chars().count(), 8);
        assert_eq!(bar(250, 4), "▰▰▰▰");
    }

    #[test]
    fn moves_form_a_cycle() {
        for mv in Move::ALL {
            assert!(!mv.beats(mv));
            assert_eq!(Move::from_code(mv.code()), Some(mv));
            let beaten = Move::ALL.iter().filter(|other| mv.beats(**other)).count();
            assert_eq!(beaten, 1, "{mv:?} must beat exactly one move");
        }
    }

    #[test]
    fn duel_is_best_of_three() {
        let mut duel = Duel::new(user(1), user(2), false, Lang::Tr);
        assert_eq!(duel.play(0, Move::Rock), PlayOutcome::Waiting);
        assert_eq!(duel.play(0, Move::Paper), PlayOutcome::AlreadyPicked);
        assert_eq!(duel.play(1, Move::Scissors), PlayOutcome::RoundOver);
        assert_eq!(duel.wins, [1, 0]);
        assert!(duel.result.is_none());

        // A tie does not change the score.
        duel.play(0, Move::Paper);
        duel.play(1, Move::Paper);
        assert_eq!(duel.wins, [1, 0]);

        duel.play(1, Move::Rock);
        duel.play(0, Move::Paper);
        assert_eq!(
            duel.result,
            Some(DuelResult::Winner {
                index: 0,
                forfeit: false
            })
        );
        assert_eq!(duel.rounds.len(), 3);
        let card = duel_card(1, &duel);
        let history = &card["components"][0]["components"][3];
        assert_eq!(history["items"][0]["label"], "Tur geçmişi");
        assert!(
            history["items"][0]["components"][0]["content"]
                .as_str()
                .unwrap()
                .contains("3.")
        );
    }

    #[test]
    fn endless_draws_end_the_duel() {
        let mut duel = Duel::new(user(1), user(2), false, Lang::Tr);
        for _ in 0..MAX_DUEL_ROUNDS {
            duel.play(0, Move::Rock);
            duel.play(1, Move::Rock);
        }
        assert_eq!(duel.result, Some(DuelResult::Draw));
    }

    #[test]
    fn bot_rival_always_has_a_pick_ready() {
        let mut duel = Duel::new(user(1), user(2), true, Lang::Tr);
        assert!(duel.picks[1].is_some());
        assert_eq!(duel.play(0, Move::Rock), PlayOutcome::RoundOver);
        if duel.result.is_none() {
            assert!(
                duel.picks[1].is_some(),
                "the bot must pick for the next round"
            );
        }
    }

    #[test]
    fn forfeit_hands_the_win_to_the_rival() {
        let mut duel = Duel::new(user(1), user(2), false, Lang::Tr);
        duel.forfeit(1);
        assert_eq!(
            duel.result,
            Some(DuelResult::Winner {
                index: 0,
                forfeit: true
            })
        );
    }

    #[test]
    fn guessing_narrows_the_range() {
        let mut game = Guessing::new(user(1), 100, 42, Lang::Tr);
        assert_eq!(game.guess(user(2), 0), GuessOutcome::OutOfRange);
        assert_eq!(game.guess(user(2), 101), GuessOutcome::OutOfRange);
        assert_eq!(game.attempts, 0);

        assert_eq!(game.guess(user(2), 50), GuessOutcome::Wrong(Hint::Lower));
        assert_eq!((game.low, game.high), (1, 49));
        assert_eq!(game.guess(user(3), 30), GuessOutcome::Wrong(Hint::Higher));
        assert_eq!((game.low, game.high), (31, 49));
        // A guess outside the range (but within 1..=max) does not widen it.
        game.guess(user(3), 90);
        assert_eq!((game.low, game.high), (31, 49));

        assert_eq!(game.guess(user(4), 42), GuessOutcome::Correct);
        assert_eq!(game.winner, Some(user(4)));
        assert_eq!(game.attempts, 4);
        assert!(game.finished());
    }

    #[test]
    fn heat_reflects_distance() {
        let game = Guessing::new(user(1), 100, 50, Lang::Tr);
        assert_eq!(game.heat(51), "🔥 kaynıyor");
        assert_eq!(game.heat(1), "🥶 buz gibi");
    }

    #[test]
    fn range_bar_marks_the_open_window() {
        assert_eq!(range_bar(1, 100, 100, 10), "▓▓▓▓▓▓▓▓▓▓");
        assert_eq!(range_bar(31, 49, 100, 10), "░░░▓▓░░░░░");
        assert_eq!(range_bar(42, 42, 100, 10), "░░░░▓░░░░░");
    }

    #[test]
    fn game_store_expires_and_removes() {
        let store: GameStore<Guessing> = GameStore::new();
        store.insert(1, Guessing::new(user(1), 100, 5, Lang::Tr));
        assert_eq!(store.with(1, |game| game.secret), Some(5));
        store.remove(1);
        assert!(store.with(1, |game| game.secret).is_none());

        let mut expired = Guessing::new(user(1), 100, 5, Lang::Tr);
        expired.expires_at = 0;
        store.insert(2, expired);
        assert!(
            store.with(2, |_| ()).is_none(),
            "an expired game must be dropped"
        );
    }

    #[test]
    fn game_store_is_bounded() {
        let store: GameStore<Guessing> = GameStore::new();
        for id in 0..(MAX_GAMES as u64 + 10) {
            store.insert(id, Guessing::new(user(1), 100, 5, Lang::Tr));
        }
        assert_eq!(store.lock().len(), MAX_GAMES);
    }

    #[test]
    fn cards_fit_discord_limits() {
        assert_cards_fit(Lang::Tr);
        assert_cards_fit(Lang::En);
    }

    fn assert_cards_fit(lang: Lang) {
        let long_name = "Ç".repeat(32);
        let profile = |id| Profile {
            id: user(id),
            name: long_name.clone(),
            avatar: "https://cdn.discordapp.com/embed/avatars/0.png".to_string(),
            bot: true,
        };
        let mut duel = Duel::new(user(u64::MAX / 2), user(u64::MAX / 3), false, lang);
        for _ in 0..MAX_DUEL_ROUNDS {
            duel.play(0, Move::Rock);
            duel.play(1, Move::Rock);
        }
        let mut guessing = Guessing::new(user(u64::MAX / 2), 1000, 999, lang);
        for value in 1..30 {
            guessing.guess(user(u64::MAX / 3), value);
        }

        let mut bomb = Bomb::new(user(u64::MAX / 2), user(u64::MAX / 3), false, 8, 0, lang);
        for wire in 0..7 {
            bomb.cut(bomb.turn, wire, lang).unwrap();
        }
        let mut reflex = Reflex::new(user(u64::MAX / 2), lang);
        for id in 1..40 {
            reflex.click(user(u64::MAX - id), 0);
        }
        reflex.phase = ReflexPhase::Go { at_ms: 0 };
        reflex.click(user(1), 180);

        let cards = [
            bomb_card(u64::MAX, &bomb),
            bomb_card(u64::MAX, &Bomb::new(user(1), user(2), false, 0, 0, lang)),
            reflex_card(u64::MAX, &reflex),
            reflex_card(u64::MAX, &Reflex::new(user(1), lang)),
            fortune_response(user(u64::MAX), user(1), u64::MAX / 86_400 - 1, lang)["data"].clone(),
            compat_card(&profile(1), &profile(2), lang),
            compat_card(&profile(1), &profile(1), lang),
            duel_card(u64::MAX, &duel),
            duel_card(u64::MAX, &Duel::new(user(1), user(2), false, lang)),
            guess_card(u64::MAX, &guessing),
            eight_ball_response(user(u64::MAX), &"?".repeat(500), lang)["data"].clone(),
        ];
        for card in &cards {
            assert!(text_chars(card) <= 4000, "text limit exceeded: {card}");
            assert!(
                lang == Lang::Tr || !card.to_string().contains(['ğ', 'ş', 'ı', 'İ', 'ö', 'ü']),
                "Turkish text on an English card: {card}"
            );
            let mut ids = Vec::new();
            custom_ids(card, &mut ids);
            for id in ids {
                assert!(id.len() <= 100, "custom_id too long: {id}");
                assert!(id.starts_with(CUSTOM_ID_PREFIX));
            }
            let children = card["components"][0]["components"].as_array().unwrap();
            assert!(
                children.len() <= 10,
                "a container holds at most 10 components"
            );
        }
    }

    #[test]
    fn guess_modal_fits_discord_limits() {
        let id = 77;
        GUESSES.insert(id, Guessing::new(user(1), 1000, 3, Lang::Tr));
        let modal = guess_modal(&id.to_string(), Lang::Tr);
        assert_eq!(modal["type"], RESPONSE_MODAL);
        assert!(modal["data"]["title"].as_str().unwrap().chars().count() <= 45);
        let label = modal["data"]["components"][0]["components"][0]["label"]
            .as_str()
            .unwrap();
        assert!(label.chars().count() <= 45);
        GUESSES.remove(id);

        // A finished/unknown game opens no modal and returns a hidden warning.
        assert_eq!(
            guess_modal("12345", Lang::Tr)["data"]["flags"],
            EPHEMERAL_FLAG
        );
    }

    #[test]
    fn clues_measure_distance_to_the_bomb() {
        assert_eq!(Clue::between(3, 4), Clue::Adjacent);
        assert_eq!(Clue::between(6, 4), Clue::Near);
        assert_eq!(Clue::between(0, 4), Clue::Far);
    }

    #[test]
    fn bomb_alternates_turns_and_explodes() {
        let mut game = Bomb::new(user(1), user(2), false, 4, 0, Lang::Tr);
        assert_eq!(
            game.cut(1, 0, Lang::Tr),
            Err("Sıra sende değil ⏳ Rakibinin kesmesini bekle.")
        );
        game.cut(0, 0, Lang::Tr).unwrap();
        assert_eq!(game.turn, 1);
        assert_eq!(game.cut(1, 0, Lang::Tr), Err("Bu kablo zaten kesildi ✂️"));
        game.cut(1, 3, Lang::Tr).unwrap();
        assert_eq!(game.cuts[1].2, Clue::Adjacent);
        game.cut(0, 4, Lang::Tr).unwrap();
        assert_eq!(game.result, Some(BombResult::Exploded { loser: 0 }));
        assert!(
            game.cut(1, 5, Lang::Tr).is_err(),
            "an exploded bomb cannot be cut"
        );
    }

    #[test]
    fn suspects_follow_the_clues() {
        let mut game = Bomb::new(user(1), user(2), false, 4, 0, Lang::Tr);
        game.cut(0, 3, Lang::Tr).unwrap(); // adjacent → 2 or 4
        assert_eq!(game.suspects(), vec![2, 4]);
        game.cut(1, 0, Lang::Tr).unwrap(); // far → 2 is ruled out
        assert_eq!(game.suspects(), vec![4]);
    }

    #[test]
    fn bot_never_cuts_a_wire_it_knows_is_the_bomb() {
        for _ in 0..200 {
            let mut game = Bomb::new(user(1), user(2), true, 4, 0, Lang::Tr);
            game.cut(0, 3, Lang::Tr).unwrap();
            // After an "adjacent" hint the bomb is at 2 or 4; the bot cuts a certainly safe wire.
            assert!(game.result.is_none(), "the bot cut a suspicious wire");
            let (_, wire, _) = game.cuts[1];
            assert!(
                ![2, 4].contains(&wire),
                "the bot cut a suspicious wire: {wire}"
            );
            assert_eq!(game.turn, 0);
        }
    }

    #[test]
    fn bot_rival_opens_when_it_moves_first() {
        for _ in 0..50 {
            let game = Bomb::new(user(1), user(2), true, 8, 1, Lang::Tr);
            // There is no hint on the first move: the bot may cut the bomb too (1/9), by the rules
            // of the game.
            match game.result {
                Some(BombResult::Exploded { loser }) => assert_eq!(loser, 1),
                Some(other) => panic!("unexpected result: {other:?}"),
                None => {
                    assert_eq!(game.turn, 0);
                    assert_eq!(game.cuts.len(), 1);
                }
            }
        }
    }

    #[test]
    fn reflex_punishes_false_starts() {
        let mut game = Reflex::new(user(1), Lang::Tr);
        assert_eq!(game.click(user(2), 10), ReflexClick::FalseStart);
        assert_eq!(game.click(user(2), 20), ReflexClick::AlreadyOut);
        game.phase = ReflexPhase::Go { at_ms: 1_000 };
        assert_eq!(game.click(user(2), 1_200), ReflexClick::AlreadyOut);
        assert_eq!(game.click(user(3), 1_234), ReflexClick::Won);
        assert_eq!(game.winner, Some((user(3), 234)));
        assert_eq!(game.click(user(4), 1_300), ReflexClick::TooLate);
    }

    #[test]
    fn fortune_is_stable_within_a_day() {
        let day = fortune_day(1_700_000_000);
        let a = fortune_response(user(42), user(42), day, Lang::Tr);
        assert_eq!(a, fortune_response(user(42), user(42), day, Lang::Tr));
        let days: std::collections::HashSet<String> = (0..10)
            .map(|offset| fortune_response(user(42), user(42), day + offset, Lang::Tr).to_string())
            .collect();
        assert!(days.len() > 1, "the fortune must change from day to day");
        // 21:00 UTC is midnight in Turkey.
        assert_eq!(fortune_day(20 * 3600 + 3599), 0);
        assert_eq!(fortune_day(21 * 3600), 1);
    }

    #[test]
    fn command_definitions_match_discord_schema() {
        let definitions = definitions();
        assert_eq!(definitions.len(), 8);
        for definition in &definitions {
            let json = serde_json::to_value(definition).unwrap();
            let name = json["name"].as_str().unwrap();
            assert!(name.is_ascii(), "{name}");
            let turkish = json["name_localizations"]["tr"].as_str().unwrap();
            for name in [name, turkish] {
                assert!(name.chars().count() <= 32);
                if json["type"] != 2 {
                    assert_eq!(name, name.to_lowercase());
                    assert!(!name.contains(' '));
                }
            }
            assert_eq!(json["contexts"], json!([0, 1, 2]), "{name}");
            assert_eq!(json["integration_types"], json!([0, 1]), "{name}");
            if json["type"] == 2 {
                assert_eq!(json["description"], "");
            } else {
                assert_descriptions(&json);
            }
            for option in json["options"].as_array().into_iter().flatten() {
                assert!(option["name"].as_str().unwrap().is_ascii());
                assert!(option["name_localizations"]["tr"].is_string(), "{name}");
                assert_descriptions(option);
            }
        }
    }

    fn assert_descriptions(json: &Value) {
        for description in [
            &json["description"],
            &json["description_localizations"]["tr"],
        ] {
            let description = description.as_str().unwrap();
            assert!(!description.is_empty() && description.chars().count() <= 100);
        }
    }

    #[test]
    fn a_game_keeps_the_language_of_its_starter() {
        let id = 9_001;
        new_duel(id, user(1), user(2), false, Lang::En);
        // A Turkish rival clicks: the public card stays English, the hidden follow-up is Turkish.
        let (response, followup) = duel_click(&id.to_string(), "r", user(2), Lang::Tr);
        assert_eq!(response["type"], RESPONSE_UPDATE);
        let card = response.to_string();
        assert!(card.contains("Rock · Paper · Scissors") && !card.contains("Taş"));
        assert_eq!(
            followup.as_deref(),
            Some("🤫 Seçimin: 🪨 **Taş**. Rakibin bekleniyor…")
        );
        // A stranger's notice follows the stranger.
        let (notice, _) = duel_click(&id.to_string(), "r", user(3), Lang::Tr);
        assert!(notice.to_string().contains("senin değil"));

        // The finished card offers a rematch in the same language.
        let (response, _) = duel_click(&id.to_string(), "x", user(2), Lang::Tr);
        let mut ids = Vec::new();
        custom_ids(&response, &mut ids);
        assert_eq!(ids, ["fun:tkm:rematch:1:2:en"]);
        assert_eq!(split_lang(&ids[0]), ("fun:tkm:rematch:1:2", Lang::En));
    }

    #[test]
    fn custom_ids_without_a_language_are_turkish() {
        for id in [
            "fun:tkm:rematch:1:2",
            "fun:tahmin:new:500",
            "fun:refleks:new",
        ] {
            assert_eq!(split_lang(id), (id, Lang::Tr));
        }
    }
}
