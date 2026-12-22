//! `/letterboxd follow|unfollow|list` (Turkish `takip|bırak|liste`): manages the Letterboxd accounts
//! a channel follows. `/whowatched film` (Turkish `/kimizledi`): asks, account by account and without a cache, who among the server's followed accounts
//! watched a film and how they rated it; anyone can use it. The polling that posts new diary
//! entries is in [`crate::letterboxd_feed`].
//!
//! The commands work only in server channels where the bot is a member (it sends the card itself).
//! By default `/letterboxd` needs Manage Server; server admins can change that in Discord's
//! integration settings.

use serde_json::json;
use serenity::all::{
    ChannelId, CommandDataOptionValue, CommandInteraction, CommandOptionType, CommandType, Context,
    CreateCommand, CreateCommandOption, EditInteractionResponse, GuildId, InstallationContext,
    InteractionContext, Permissions,
};
use tracing::{debug, error, warn};

use super::{bot_is_in_channel, reply_ephemeral};
use crate::converters::builtin::letterboxd::{self, DiaryError};
use crate::converters::parser::letterboxd_profile_user;
use crate::locale::Lang;
use crate::store::{self, FollowOutcome};

pub const LETTERBOXD_COMMAND: &str = "letterboxd";
pub const WHO_WATCHED_COMMAND: &str = "whowatched";
const FILM_OPTION: &str = "film";
/// One query at a time for the whole bot: this public command must not flood Letterboxd and get the
/// shared IP blocked (including previews and the follow feed).
static WHO_WATCHED_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const FOLLOW: &str = "follow";
const UNFOLLOW: &str = "unfollow";
const LIST: &str = "list";
const USER_OPTION: &str = "user";
/// Maximum accounts per command, separated by commas: following fetches each account's feed.
const MAX_USERS_PER_COMMAND: usize = 10;
/// Follow limit per server: bounds the length of a polling round.
const MAX_FOLLOWS_PER_GUILD: i64 = 50;

pub fn definitions() -> Vec<CreateCommand> {
    let user = || {
        CreateCommandOption::new(
            CommandOptionType::String,
            USER_OPTION,
            "Letterboxd username or profile link; separate several with commas",
        )
        .name_localized("tr", "kullanıcı")
        .description_localized(
            "tr",
            "Letterboxd kullanıcı adı ya da profil bağlantısı; birden çoksa virgülle ayır",
        )
        .required(true)
        .max_length(200)
    };
    vec![
        CreateCommand::new(LETTERBOXD_COMMAND)
            .description("Posts what Letterboxd accounts watch in this channel.")
            .description_localized(
                "tr",
                "Letterboxd hesaplarının izlediklerini bu kanala gönderir.",
            )
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .add_integration_type(InstallationContext::Guild)
            .add_context(InteractionContext::Guild)
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::SubCommand,
                    FOLLOW,
                    "Posts an account's new diary entries in this channel",
                )
                .name_localized("tr", "takip")
                .description_localized("tr", "Hesabın yeni izlediklerini bu kanala gönderir")
                .add_sub_option(user()),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::SubCommand,
                    UNFOLLOW,
                    "Stops following an account in this channel",
                )
                .name_localized("tr", "bırak")
                .description_localized("tr", "Hesabın bu kanaldaki takibini bırakır")
                .add_sub_option(user()),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::SubCommand,
                    LIST,
                    "Lists the accounts followed in this server by channel",
                )
                .name_localized("tr", "liste")
                .description_localized(
                    "tr",
                    "Sunucuda takip edilen hesapları kanallara göre listeler",
                ),
            ),
        CreateCommand::new(WHO_WATCHED_COMMAND)
            .name_localized("tr", "kimizledi")
            .description(
                "Who among the Letterboxd accounts followed in this server watched a film?",
            )
            .description_localized(
                "tr",
                "Sunucuda takip edilen Letterboxd hesaplarından filmi kimler izledi?",
            )
            .add_integration_type(InstallationContext::Guild)
            .add_context(InteractionContext::Guild)
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    FILM_OPTION,
                    "Film name or Letterboxd link",
                )
                .description_localized("tr", "Film adı ya da Letterboxd bağlantısı")
                .required(true)
                .max_length(200),
            ),
    ]
}

pub fn is_letterboxd_command(command: &CommandInteraction) -> bool {
    command.data.kind == CommandType::ChatInput
        && matches!(
            command.data.name.as_str(),
            LETTERBOXD_COMMAND | WHO_WATCHED_COMMAND
        )
}

pub async fn handle(ctx: &Context, command: &CommandInteraction, http_client: &reqwest::Client) {
    let lang = Lang::from_locale(&command.locale);
    let Some(guild_id) = command.guild_id.filter(|_| bot_is_in_channel(command)) else {
        reply_ephemeral(
            ctx,
            command,
            lang.pick(
                "Letterboxd takibi yalnızca botun ekli olduğu sunucu kanallarında çalışır.",
                "Letterboxd commands only work in server channels the bot has been added to.",
            ),
        )
        .await;
        return;
    };
    if command.data.name == WHO_WATCHED_COMMAND {
        return who_watched(ctx, command, http_client, guild_id).await;
    }
    let Some(sub) = command.data.options.first() else {
        return;
    };
    let raw_user = match &sub.value {
        CommandDataOptionValue::SubCommand(options) => options
            .iter()
            .find(|option| option.name == USER_OPTION)
            .and_then(|option| option.value.as_str()),
        _ => None,
    };
    // Following fetches the feed to verify the account, which can exceed the three-second window.
    if let Err(err) = command.defer_ephemeral(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }
    let channel_id = command.channel_id;

    let content = match (sub.name.as_str(), raw_user) {
        (LIST, _) => {
            let follows = store::blocking(move || store::letterboxd_follows(Some(guild_id))).await;
            guild_list(&follows, lang)
        }
        (FOLLOW | UNFOLLOW, Some(raw)) => {
            let users = usernames(raw);
            if users.is_empty() {
                lang.pick(
                    "Geçerli bir Letterboxd kullanıcı adı ya da profil bağlantısı ver.",
                    "Enter a valid Letterboxd username or profile link.",
                )
                .to_string()
            } else if users.len() > MAX_USERS_PER_COMMAND {
                lang.pick(
                    format!("Tek seferde en fazla {MAX_USERS_PER_COMMAND} hesap verebilirsin."),
                    format!("You can enter at most {MAX_USERS_PER_COMMAND} accounts at a time."),
                )
            } else {
                let mut lines = Vec::with_capacity(users.len());
                for user in users {
                    lines.push(match user {
                        Err(raw) => lang.pick(
                            format!("`{raw}` geçerli bir Letterboxd hesabı değil."),
                            format!("`{raw}` is not a valid Letterboxd account."),
                        ),
                        Ok(user) if sub.name == FOLLOW => {
                            follow(http_client, guild_id, channel_id, user, lang).await
                        }
                        Ok(user) => unfollow(channel_id, user, lang).await,
                    });
                }
                lines.join("\n")
            }
        }
        _ => return,
    };

    if let Err(err) = command
        .edit_response(&ctx.http, EditInteractionResponse::new().content(content))
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

async fn who_watched(
    ctx: &Context,
    command: &CommandInteraction,
    http_client: &reqwest::Client,
    guild_id: GuildId,
) {
    let Some(query) = command
        .data
        .options
        .iter()
        .find(|option| option.name == FILM_OPTION)
        .and_then(|option| option.value.as_str())
        .map(str::to_string)
    else {
        return;
    };
    // One request per account: exceeds the three-second window.
    if let Err(err) = command.defer(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }
    let lang = Lang::from_locale(&command.locale);
    let users = store::blocking(move || store::letterboxd_guild_users(guild_id)).await;
    let notice =
        |content: String| json!({ "content": content, "allowed_mentions": { "parse": [] } });
    let body = if users.is_empty() {
        notice(
            lang.pick(
                "Bu sunucu henüz bir Letterboxd hesabı takip etmiyor. Önce `/letterboxd takip` ile ekle.",
                "This server does not follow any Letterboxd accounts yet. Add one with `/letterboxd follow` first.",
            )
            .to_string(),
        )
    } else {
        match letterboxd::find_film(http_client, &query).await {
            Ok(Some(film)) => {
                let mut watched = Vec::new();
                let mut failed = 0;
                let _turn = WHO_WATCHED_LOCK.lock().await;
                for (index, user) in users.iter().enumerate() {
                    match letterboxd::viewing(http_client, user, &film.slug).await {
                        Ok(Some(viewing)) => watched.push((user.clone(), viewing)),
                        Ok(None) => {}
                        // When rate limited the rest are not requested; they count as unreadable.
                        Err(DiaryError::Throttled) => {
                            warn!("Letterboxd rate limit: /whowatched was cut short");
                            failed += users.len() - index;
                            break;
                        }
                        Err(err) => {
                            debug!(
                                "Letterboxd entry could not be read ({user}, {}): {err:?}",
                                film.slug
                            );
                            failed += 1;
                        }
                    }
                }
                letterboxd::who_watched_card(&film, watched, users.len(), failed, lang)
            }
            Ok(None) => {
                let query = query.replace('`', "");
                notice(lang.pick(
                    format!("`{query}` için Letterboxd'da film bulunamadı."),
                    format!("No film found on Letterboxd for `{query}`."),
                ))
            }
            Err(err) => {
                debug!("Letterboxd film search failed ({query}): {err}");
                notice(
                    lang.pick(
                        "Letterboxd şu an yanıt vermiyor, biraz sonra yeniden dene.",
                        "Letterboxd is not responding right now. Try again in a moment.",
                    )
                    .to_string(),
                )
            }
        }
    };
    // A deferred response can be edited into a V2 card (as `/convert` does in private channels).
    if let Err(err) = ctx
        .http
        .edit_original_interaction_response(&command.token, &body, Vec::new())
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

async fn follow(
    http_client: &reqwest::Client,
    guild_id: GuildId,
    channel_id: ChannelId,
    user: String,
    lang: Lang,
) -> String {
    match letterboxd::diary(http_client, &user).await {
        Ok(entries) => {
            // Existing entries are not sent, only those from now on.
            let last = entries.iter().map(|entry| entry.id).max().unwrap_or(0);
            let name = user.clone();
            let outcome = store::blocking(move || {
                store::follow_letterboxd(guild_id, channel_id, &name, last, MAX_FOLLOWS_PER_GUILD)
            })
            .await;
            match outcome {
                FollowOutcome::Added => lang.pick(
                    format!("✅ `{user}` takip ediliyor. Yeni izledikleri bu kanala gelecek."),
                    format!("✅ Following `{user}`. New diary entries will be posted in this channel."),
                ),
                FollowOutcome::Exists => lang.pick(
                    format!("Bu kanal `{user}` hesabını zaten takip ediyor."),
                    format!("This channel already follows `{user}`."),
                ),
                FollowOutcome::Full => lang.pick(
                    format!("`{user}` eklenemedi: bu sunucu en fazla {MAX_FOLLOWS_PER_GUILD} Letterboxd hesabı takip edebilir."),
                    format!("Could not add `{user}`: a server can follow at most {MAX_FOLLOWS_PER_GUILD} Letterboxd accounts."),
                ),
                FollowOutcome::Failed => lang.pick(
                    format!("`{user}` takibi kaydedilemedi, biraz sonra yeniden dene."),
                    format!("Could not save the follow for `{user}`. Try again in a moment."),
                ),
            }
        }
        Err(DiaryError::NotFound) => lang.pick(
            format!("`{user}` adlı bir Letterboxd hesabı bulunamadı."),
            format!("No Letterboxd account named `{user}` was found."),
        ),
        Err(err) => {
            debug!("Letterboxd feed could not be verified ({user}): {err:?}");
            lang.pick(
                format!("`{user}` doğrulanamadı: Letterboxd şu an yanıt vermiyor, biraz sonra yeniden dene."),
                format!("Could not check `{user}`: Letterboxd is not responding right now. Try again in a moment."),
            )
        }
    }
}

async fn unfollow(channel_id: ChannelId, user: String, lang: Lang) -> String {
    let name = user.clone();
    if store::blocking(move || store::unfollow_letterboxd(channel_id, &name)).await {
        lang.pick(
            format!("`{user}` artık bu kanalda takip edilmiyor."),
            format!("`{user}` is no longer followed in this channel."),
        )
    } else {
        lang.pick(
            format!("Bu kanal `{user}` hesabını takip etmiyor."),
            format!("This channel does not follow `{user}`."),
        )
    }
}

/// Comma-separated input → usernames in order, without duplicates; an invalid part is returned as
/// `Err` (trimmed). Empty parts are skipped.
fn guild_list(follows: &[store::LetterboxdFollow], lang: Lang) -> String {
    if follows.is_empty() {
        return lang
            .pick(
                "Bu sunucuda henüz takip edilen Letterboxd hesabı yok.",
                "No Letterboxd accounts are followed in this server yet.",
            )
            .to_string();
    }
    let mut by_channel: std::collections::BTreeMap<ChannelId, Vec<&str>> =
        std::collections::BTreeMap::default();
    for follow in follows {
        by_channel
            .entry(follow.channel_id)
            .or_default()
            .push(&follow.username);
    }
    let count = follows.len();
    let mut text = lang.pick(
        format!("Sunucuda {count}/{MAX_FOLLOWS_PER_GUILD} takip:"),
        format!("Followed in this server ({count}/{MAX_FOLLOWS_PER_GUILD}):"),
    );
    for (channel, names) in by_channel {
        let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
        let line = format!("\n<#{channel}>: {}", names.join(", "));
        if text.len() + line.len() > 1_900 {
            text.push_str("\n…");
            break;
        }
        text.push_str(&line);
    }
    text
}

fn usernames(raw: &str) -> Vec<Result<String, String>> {
    let mut out: Vec<Result<String, String>> = Vec::new();
    for part in raw
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let user = username(part).ok_or_else(|| part.replace('`', ""));
        if !out.contains(&user) {
            out.push(user);
        }
    }
    out
}

/// Username or profile link → lowercase Letterboxd username.
fn username(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_start_matches('@');
    let url = if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else if raw.contains("letterboxd.com/") {
        format!("https://{raw}")
    } else {
        format!("https://letterboxd.com/{raw}/")
    };
    letterboxd_profile_user(&url).map(|user| user.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guild_list_groups_by_channel_and_stays_under_discord_limit() {
        let follow = |channel: u64, name: &str| store::LetterboxdFollow {
            guild_id: GuildId::new(1),
            channel_id: ChannelId::new(channel),
            username: name.to_string(),
            last_entry: 0,
        };
        assert_eq!(
            guild_list(
                &[follow(2, "bob"), follow(1, "ana"), follow(2, "cem")],
                Lang::Tr
            ),
            "Sunucuda 3/50 takip:\n<#1>: `ana`\n<#2>: `bob`, `cem`"
        );
        assert_eq!(
            guild_list(&[follow(1, "ana")], Lang::En),
            "Followed in this server (1/50):\n<#1>: `ana`"
        );
        assert!(guild_list(&[], Lang::Tr).contains("henüz"));
        let many: Vec<_> = (1..=50)
            .map(|i| follow(10_000_000_000_000_000_000 + i, "uzun_bir_kullanici_adi"))
            .collect();
        let text = guild_list(&many, Lang::Tr);
        assert!(text.len() <= 2_000 && text.ends_with('…'), "{}", text.len());
    }

    #[test]
    fn username_accepts_names_and_profile_links() {
        assert_eq!(
            username("  @DavidEhrlich ").as_deref(),
            Some("davidehrlich")
        );
        assert_eq!(
            username("https://letterboxd.com/davidehrlich/").as_deref(),
            Some("davidehrlich")
        );
        assert_eq!(username("letterboxd.com/ana_b").as_deref(), Some("ana_b"));
        assert_eq!(username("film/parasite"), None);
        assert_eq!(username("films"), None);
        assert_eq!(username("a b"), None);
    }

    #[test]
    fn comma_separated_users_are_deduplicated_in_order() {
        assert_eq!(
            usernames(" ana, @Bob ,, letterboxd.com/ana/, film/x "),
            vec![
                Ok("ana".to_string()),
                Ok("bob".to_string()),
                Err("film/x".to_string())
            ]
        );
        assert!(usernames(" , ").is_empty());
    }

    #[test]
    fn command_is_guild_only_with_three_subcommands() {
        let json =
            serde_json::to_value(&definitions()[0]).expect("the command must serialize to JSON");
        assert_eq!(json["contexts"], serde_json::json!([0]));
        assert_eq!(json["integration_types"], serde_json::json!([0]));
        assert_eq!(json["options"].as_array().map(Vec::len), Some(3));
        assert_eq!(json["options"][0]["options"][0]["name"], USER_OPTION);
        // Turkish clients keep today's names.
        for (index, name) in ["takip", "bırak", "liste"].iter().enumerate() {
            assert_eq!(json["options"][index]["name_localizations"]["tr"], *name);
        }

        // The query command is public: it needs no admin permission.
        let who =
            serde_json::to_value(&definitions()[1]).expect("the command must serialize to JSON");
        assert_eq!(who["name"], WHO_WATCHED_COMMAND);
        assert_eq!(who["name_localizations"]["tr"], "kimizledi");
        assert!(who["default_member_permissions"].is_null());
        assert_eq!(who["contexts"], serde_json::json!([0]));
    }
}
