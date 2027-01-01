//! Slash commands and message (right-click) commands.
//!
//! Commands have an English base name and a Turkish localization: Turkish clients see `/dönüştür`,
//! all others `/convert`. Interactions always carry the base name.
//!
//! Discord **does not send the replied-to message** with a slash command: it has no
//! `message_reference` (only message commands deliver their target in `resolved.messages`). "Reply
//! to a message and type `/convert`" is therefore not possible in the Discord API; the same
//! conversion is offered in two places instead:
//!
//! - `/convert <link>`: takes the link directly as an argument (the `link` option is required, so
//!   pasting works without typing `link:`).
//! - **Right-click a message → Apps → Convert**: converts the link in the target message.
//!
//! Both use the same conversion engine and role filters and ignore the per-platform module switches
//! of the server (an explicit command always converts). X translation is on by default for commands;
//! the target language comes from the server settings.
//!
//! Fun commands are in [`fun`], X video to GIF in [`gif`], Letterboxd following in [`letterboxd`],
//! Steam search in [`steam`] and the settings screen (`/settings`) in [`settings`].

pub mod explain;
pub mod fun;
pub mod gif;
pub mod hooks;
pub mod letterboxd;
pub mod settings;
pub mod steam;

use std::sync::atomic::{AtomicBool, Ordering};

use serenity::all::{
    AuthorizingIntegrationOwner, ChannelType, Command, CommandData, CommandDataOptionValue,
    CommandInteraction, CommandOptionType, CommandType, ComponentInteraction, Context,
    CreateCommand, CreateCommandOption, CreateInteractionResponse,
    CreateInteractionResponseMessage, EditInteractionResponse, GuildId, Http, InstallationContext,
    Interaction, InteractionContext, MessageFlags, MessageId, Permissions,
};
use tracing::{error, info, warn};

use crate::config::Config;
use crate::converters::builtin::{miniflux, pager, raw, spotify};
use crate::converters::{self, CommandSource as Source, ConvertError};
use crate::locale::Lang;
use crate::settings::SharedSettings;

/// Name of the chat input command. Discord command names must be lowercase.
pub const CONVERT_COMMAND: &str = "convert";
/// Name of the command shown when right-clicking a message.
pub const CONVERT_MESSAGE_COMMAND: &str = "Convert";
/// Chat command option that carries the link.
pub const LINK_OPTION: &str = "link";
/// Chat command option that picks the X data source (FxTwitter by default).
pub const SOURCE_OPTION: &str = "source";
/// [`SOURCE_OPTION`] value: the fallback X source (vxTwitter).
const SOURCE_VX: &str = "vx";

/// Message command with which a card is regenerated from its right-click menu.
pub const REFRESH_COMMAND: &str = "Refresh";

/// Message command with which the sharer or a moderator deletes a card.
pub const DELETE_COMMAND: &str = "Delete";

const HELP_COMMAND: &str = "help";
const IGNORE_COMMAND: &str = "ignore-me";

/// Short usage text shown when there is no link.
fn usage(lang: Lang) -> &'static str {
    lang.pick(
        "Bir bağlantı ver: `/dönüştür https://x.com/kullanici/status/123`\n\
         Bir mesajı dönüştürmek için: sağ tık → **Uygulamalar → Dönüştür**. \
         (Discord, slash komutlarına yanıtlanan mesajı eklemez; bu yüzden mesaj komutu kullanılır.)\n\
         X kartında medya (ör. GIF) bozuksa: `/dönüştür https://... kaynak:vxTwitter (yedek)`.",
        "Give a link: `/convert https://x.com/user/status/123`\n\
         To convert a message: right-click → **Apps → Convert**. \
         (Discord does not attach the replied-to message to slash commands, so a message command is used.)\n\
         If media (e.g. a GIF) is broken on an X card: `/convert https://... source:vxTwitter (fallback)`.",
    )
}

fn help(lang: Lang) -> &'static str {
    lang.pick(
        "## Botgek\n\
         X, Instagram, Reddit, TikTok, Bluesky, YouTube, Steam ve diğer sitelerin bağlantılarını karta dönüştürür.\n\
         - Bir kanala bağlantı gönder, kart kendiliğinden gelir. Bağlantıyı `||` arasına alırsan kart gizli olur.\n\
         - `/dönüştür` ya da sağ tık → **Uygulamalar → Dönüştür**: tek bir bağlantıyı dönüştürür.\n\
         - Bağlantının başına `$` koyarsan ya da onu `<` `>` içine alırsan bot ona dokunmaz.\n\
         - Kartına ❌ tepkisi ver: kart silinir. Sağ tık → **Uygulamalar → Yenile**: kartı günceller.\n\
         - Kart gelmedi mi? Mesaja sağ tık → **Uygulamalar → Neden kart yok**\n\
         - `/beni-yoksay`: bot bağlantılarını kendiliğinden dönüştürmez.\n\
         - `/ayarlar`: modüller, çeviri, roller ve mesaj ayarları (yalnızca yöneticiler).\n\
         -# Kartların, Discord uygulamanın dilinde gelir. Bot bu dili sen bir komut ya da düğme kullanınca öğrenir. Artık biliyor.",
        "## Botgek\n\
         Turns links from X, Instagram, Reddit, TikTok, Bluesky, YouTube, Steam and other sites into cards.\n\
         - Post a link in a channel and the card appears by itself. Put the link between `||` to hide the card.\n\
         - `/convert` or right-click → **Apps → Convert**: converts a single link.\n\
         - Put `$` before a link, or the link between `<` and `>`, and the bot leaves it alone.\n\
         - React to your card with ❌ to delete it. Right-click → **Apps → Refresh** updates it.\n\
         - No card? Right-click the message → **Apps → Why no card**\n\
         - `/ignore-me`: the bot stops converting your links by itself.\n\
         - `/settings`: modules, translation, roles and message settings (administrators only).\n\
         -# Your cards use the language of your Discord app. The bot learns it when you use a command or button. It knows now.",
    )
}

static COMMANDS_REGISTERED: AtomicBool = AtomicBool::new(false);

fn all_definitions() -> Vec<CreateCommand> {
    definitions()
        .into_iter()
        .chain(fun::definitions())
        .chain(gif::definitions())
        .chain(letterboxd::definitions())
        .chain(steam::definitions())
        .chain(settings::definitions())
        .chain(explain::definitions())
        .collect()
}

/// Registers the global commands (visible everywhere, DMs included).
///
/// Runs once per process: an `AtomicBool` keeps gateway reconnects from writing the same commands
/// to Discord again. The flag is reset if registration fails.
pub async fn register(http: impl AsRef<Http>, dev_guild: Option<GuildId>) {
    if COMMANDS_REGISTERED.swap(true, Ordering::SeqCst) {
        return;
    }

    // A temporary network error must not leave the commands missing for the whole process lifetime:
    // three quick attempts. A permanent error resets the flag (the next ready tries again).
    for attempt in 0..3 {
        let commands = all_definitions();
        let registered = match dev_guild {
            Some(guild) => guild.set_commands(http.as_ref(), commands).await,
            None => Command::set_global_commands(http.as_ref(), commands).await,
        };
        match registered {
            Ok(commands) => {
                if let Some(guild) = dev_guild {
                    info!(
                        count = commands.len(),
                        guild = %guild,
                        "Commands registered in the development server (DEV_GUILD_ID); visible \
                         immediately, global registration untouched"
                    );
                } else {
                    info!(
                        count = commands.len(),
                        "Global commands registered (/{} and message command {}); reaching all \
                         Discord clients can take a few minutes",
                        CONVERT_COMMAND,
                        CONVERT_MESSAGE_COMMAND
                    );
                }
                return;
            }
            Err(err) => {
                warn!(attempt, "Slash commands could not be registered: {err:?}");
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(2 * (attempt + 1))).await;
                }
            }
        }
    }

    COMMANDS_REGISTERED.store(false, Ordering::SeqCst);
    error!(
        "Slash commands could not be registered with Discord; trying again on the next connection"
    );
}

/// Command definitions sent to Discord.
///
/// `integration_types` is sent **explicitly** as `GUILD_INSTALL + USER_INSTALL`. Both install
/// contexts are enabled in the Portal, but omitting the field does not reliably add the user
/// install context, and the command was missing in DMs when the app was installed to a user
/// account.
///
/// `contexts` is explicit too: `GUILD`, `BOT_DM`, `PRIVATE_CHANNEL`. When omitted, Discord stores
/// `contexts: null`, which also hides the command in DMs.
fn definitions() -> Vec<CreateCommand> {
    vec![
        everywhere(CreateCommand::new(CONVERT_COMMAND))
            .name_localized("tr", "dönüştür")
            .description("Converts a social media link (X, Instagram, Reddit, TikTok, Bluesky and more).")
            .description_localized("tr", "Bir sosyal medya bağlantısını dönüştürür (X, Instagram, Reddit, TikTok, Bluesky ve daha fazlası).")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    LINK_OPTION,
                    "The link to convert",
                )
                .description_localized("tr", "Dönüştürülecek bağlantı")
                // Discord's client selects a required option automatically after `/dönüştür`, so a
                // link can be pasted without typing `link:`. An optional one would have to be
                // selected by hand first.
                .required(true)
                .max_length(2048),
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    SOURCE_OPTION,
                    "Data source of an X post (vxTwitter if FxTwitter breaks the media)",
                )
                .name_localized("tr", "kaynak")
                .description_localized(
                    "tr",
                    "X gönderisinin veri kaynağı (FxTwitter medyayı bozarsa vxTwitter)",
                )
                .required(false)
                .add_string_choice_localized(
                    "FxTwitter (default)",
                    "fx",
                    [("tr", "FxTwitter (varsayılan)")],
                )
                .add_string_choice_localized(
                    "vxTwitter (fallback)",
                    SOURCE_VX,
                    [("tr", "vxTwitter (yedek)")],
                ),
            ),
        // The message command must appear in the right-click → Apps menu in DMs/group DMs too: with
        // user install the target message arrives in `resolved.messages`. GUILD alone removed it
        // from that menu.
        everywhere(CreateCommand::new(CONVERT_MESSAGE_COMMAND))
            .kind(CommandType::Message)
            .name_localized("tr", "Dönüştür")
            // Discord expects an empty description for USER/MESSAGE commands.
            .description(""),
        // Visible to everyone; the sharer or `OWNER_ID` can run it (see `refresh_card`).
        everywhere(CreateCommand::new(REFRESH_COMMAND))
            .kind(CommandType::Message)
            .name_localized("tr", "Yenile")
            .description(""),
        // Visible to everyone; the sharer or a member with Manage Messages can delete (see
        // `delete_card`).
        everywhere(CreateCommand::new(DELETE_COMMAND))
            .kind(CommandType::Message)
            .name_localized("tr", "Sil")
            .description(""),
        everywhere(CreateCommand::new(HELP_COMMAND))
            .name_localized("tr", "yardım")
            .description("What Botgek does and how to use it.")
            .description_localized("tr", "Botgek ne yapar, nasıl kullanılır?"),
        everywhere(CreateCommand::new(IGNORE_COMMAND))
            .name_localized("tr", "beni-yoksay")
            .description("Stops or resumes automatic cards for your links, in every server.")
            .description_localized(
                "tr",
                "Bağlantılarının kendiliğinden karta dönüşmesini her sunucuda durdurur ya da açar.",
            ),
    ]
}

/// Makes a command visible in every install (server + user) and chat context (server, bot DM, group
/// DM). See [`definitions`] for why the fields are explicit; all command modules use this one
/// definition.
fn everywhere(command: CreateCommand) -> CreateCommand {
    command
        .add_integration_type(InstallationContext::Guild)
        .add_integration_type(InstallationContext::User)
        .add_context(InteractionContext::Guild)
        .add_context(InteractionContext::BotDm)
        .add_context(InteractionContext::PrivateChannel)
}

/// Runs an interaction event: calls the hooks, runs the handler in its own task and sends the user
/// a fixed error message if it panics (see [`hooks`]). Interactions that are not commands are
/// ignored silently.
pub async fn handle(
    ctx: Context,
    interaction: Interaction,
    http_client: reqwest::Client,
    config: Config,
    app_settings: SharedSettings,
) {
    // Autocomplete fires on every keystroke: it skips hooks and logs and is answered right away.
    if let Interaction::Autocomplete(autocomplete) = &interaction {
        if steam::is_steam_command(autocomplete) {
            steam::autocomplete(&ctx, autocomplete, &http_client).await;
        }
        return;
    }
    let Some(label) = hooks::label(&interaction) else {
        return;
    };
    hooks::pre_command(&label);
    let started = std::time::Instant::now();

    let task = {
        let ctx = ctx.clone();
        let interaction = interaction.clone();
        tokio::spawn(async move {
            // First, so that the card of this very command already uses the language.
            if let Some((user, locale)) = hooks::user_locale(&interaction) {
                crate::locale::remember(user, locale).await;
            }
            dispatch(&ctx, &interaction, &http_client, &config, &app_settings).await;
        })
    };
    let outcome = match task.await {
        Ok(()) => hooks::Outcome::Completed,
        Err(err) if err.is_panic() => {
            hooks::Outcome::Panicked(hooks::panic_reason(err.into_panic()))
        }
        Err(_) => hooks::Outcome::Cancelled,
    };
    hooks::post_command(&label, &outcome, started.elapsed());
    if matches!(outcome, hooks::Outcome::Panicked(_)) {
        hooks::notify_failure(&ctx, &interaction).await;
    }
}

async fn dispatch(
    ctx: &Context,
    interaction: &Interaction,
    http_client: &reqwest::Client,
    config: &Config,
    app_settings: &SharedSettings,
) {
    let command = match interaction {
        Interaction::Command(command) if fun::is_fun_command(command) => {
            return fun::handle_command(ctx, command).await;
        }
        Interaction::Command(command) if gif::is_gif_command(command) => {
            return gif::handle(ctx, command, http_client, config).await;
        }
        Interaction::Command(command) if letterboxd::is_letterboxd_command(command) => {
            return letterboxd::handle(ctx, command, http_client).await;
        }
        Interaction::Command(command) if steam::is_steam_command(command) => {
            return steam::handle(ctx, command, http_client, config, app_settings).await;
        }
        Interaction::Command(command) if settings::is_settings_command(command) => {
            return settings::handle_command(ctx, command, app_settings).await;
        }
        Interaction::Command(command) if explain::is_explain_command(command) => {
            return explain::handle(ctx, command, app_settings).await;
        }
        Interaction::Command(command) if command.data.name == IGNORE_COMMAND => {
            return toggle_ignored(ctx, command).await;
        }
        Interaction::Command(command) if command.data.name == HELP_COMMAND => {
            return reply_ephemeral(ctx, command, help(Lang::from_locale(&command.locale))).await;
        }
        Interaction::Component(component)
            if component
                .data
                .custom_id
                .starts_with(settings::CUSTOM_ID_PREFIX) =>
        {
            return settings::handle_component(ctx, component, app_settings).await;
        }
        Interaction::Component(component)
            if component.data.custom_id.starts_with(fun::CUSTOM_ID_PREFIX) =>
        {
            return fun::handle_component(ctx, component).await;
        }
        Interaction::Modal(modal) if modal.data.custom_id.starts_with(fun::CUSTOM_ID_PREFIX) => {
            return fun::handle_modal(ctx, modal).await;
        }
        Interaction::Component(component)
            if component
                .data
                .custom_id
                .starts_with(spotify::PAGE_CUSTOM_ID_PREFIX)
                || component
                    .data
                    .custom_id
                    .starts_with(miniflux::CUSTOM_ID_PREFIX)
                || component
                    .data
                    .custom_id
                    .starts_with(pager::CUSTOM_ID_PREFIX)
                || component
                    .data
                    .custom_id
                    .starts_with(pager::TEXT_CUSTOM_ID_PREFIX) =>
        {
            return edit_card_component(ctx, component, http_client, config, app_settings).await;
        }
        Interaction::Command(command)
            if command.data.kind == CommandType::Message
                && command.data.name == REFRESH_COMMAND =>
        {
            return refresh_card(ctx, command, http_client, config, app_settings).await;
        }
        Interaction::Command(command)
            if command.data.kind == CommandType::Message && command.data.name == DELETE_COMMAND =>
        {
            return delete_card(ctx, command).await;
        }
        Interaction::Command(command) => command,
        _ => return,
    };
    if !is_convert_command(command) {
        return;
    }

    // 1. Target content: `link` for the chat command, the target message's text for the message
    //    command.
    let Some(source) = source(&command.data) else {
        let lang = Lang::from_locale(&command.locale);
        let content = match command.data.kind {
            CommandType::ChatInput => usage(lang),
            _ => ConvertError::Unsupported.message(lang),
        };
        reply_ephemeral(ctx, command, content).await;
        return;
    };

    convert_for_command(ctx, command, &source, http_client, config, app_settings).await;
}

/// Turns text from a command into a card and answers the interaction (`/dönüştür`, the message
/// command, `/steam`). The interaction must not have been answered yet: it is deferred first.
async fn convert_for_command(
    ctx: &Context,
    command: &CommandInteraction,
    source: &Source,
    http_client: &reqwest::Client,
    config: &Config,
    app_settings: &SharedSettings,
) {
    // 2. Deferred **before** the conversion to stay within the three-second interaction window. If
    //    the bot is not
    //    in the channel (DM/group DM, or a user install in a server without the bot), the card is
    //    the interaction
    //    response itself, so it is deferred publicly (non-ephemeral); in a server channel with the
    //    bot the card
    //    is a separate message.
    let private = !bot_can_post_here(ctx, command);
    let deferred = if private {
        command.defer(&ctx.http).await
    } else {
        command.defer_ephemeral(&ctx.http).await
    };
    if let Err(err) = deferred {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }

    // 3. Channel/thread-scoped settings (same resolution as the automatic message flow).
    let lang = Lang::from_locale(&command.locale);
    let mut settings = crate::locale::resolve(
        ctx,
        app_settings,
        command.guild_id,
        command.channel_id,
        Some(command.user.id),
    )
    .await;
    settings.engine.x_alternative_source = source.alternative_x_source;

    // If the bot is not a channel member (DM/group DM, user install in a server without the bot)
    // the card cannot be sent as a normal message and is delivered by editing the interaction
    // response. Also passed in a server channel: if the channel rejects the card with 403, it goes
    // out as the response.
    let delivery = converters::builtin::InteractionDelivery {
        application_id: command.application_id.get(),
        token: command.token.clone(),
        file_limit: u64::from(command.attachment_size_limit),
        fallback_only: !private,
    };

    // In both flows the card names the user of the command as its sender, who also gets the delete
    // permission (not the author of the target message).
    let result = converters::convert_now(
        ctx,
        source,
        command,
        http_client,
        config,
        &settings,
        Some(&delivery),
    )
    .await;

    // In a private channel the card was written into the deferred response itself; a confirmation
    // would send it a second time.
    if matches!(result, Ok((_, true))) {
        return;
    }

    let content = match result {
        Ok((platform, _)) => {
            let name = platform.display_name();
            lang.pick(
                format!("✅ {name} bağlantısı karta dönüştürüldü."),
                format!("✅ The {name} link was turned into a card."),
            )
        }
        Err(err) => err.message(lang).to_string(),
    };

    if let Err(err) = command
        .edit_response(&ctx.http, EditInteractionResponse::new().content(content))
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

/// Can the bot send normal messages to the channel where the command ran?
///
/// It is a member of a server channel only through a server install (`GUILD_INSTALL`). An app
/// installed to a user account can run in any server, so the bot may be absent even though
/// `guild_id` is set; it has no channel membership in DMs/group DMs either.
fn bot_is_in_channel(command: &CommandInteraction) -> bool {
    command.guild_id.is_some()
        && command
            .authorizing_integration_owners
            .0
            .iter()
            .any(|owner| matches!(owner, AuthorizingIntegrationOwner::GuildInstall(Some(_))))
}

/// Can the card go to the channel as a normal message? If the bot is in the server but cannot see
/// or write to the channel, the card is delivered through the interaction response (Discord fills
/// `app_permissions` with the bot's permissions in that channel).
fn bot_can_post_here(ctx: &Context, command: &CommandInteraction) -> bool {
    let kind = command.channel.as_ref().map(|channel| channel.kind);
    // Discord syncs a private thread only to its members and to MANAGE_THREADS holders: if it is
    // cached, the bot can see it.
    let thread_synced = command
        .guild_id
        .and_then(|guild_id| ctx.cache.guild(guild_id))
        .is_some_and(|guild| {
            guild
                .threads
                .iter()
                .any(|thread| thread.id == command.channel_id)
        });
    bot_is_in_channel(command) && can_send(command.app_permissions, kind, thread_synced)
}

fn can_send(perms: Option<Permissions>, kind: Option<ChannelType>, thread_synced: bool) -> bool {
    let Some(perms) = perms else {
        return true;
    };
    if perms.contains(Permissions::ADMINISTRATOR) {
        return true;
    }
    let mut needed = Permissions::VIEW_CHANNEL;
    match kind {
        // Only members and MANAGE_THREADS holders see a private thread. Membership is not part of
        // `app_permissions`; if the thread is not cached either, the card goes out through the
        // interaction response.
        Some(ChannelType::PrivateThread) if !thread_synced => {
            needed |= Permissions::SEND_MESSAGES_IN_THREADS | Permissions::MANAGE_THREADS;
        }
        Some(kind) if converters::builtin::is_thread_kind(kind) => {
            needed |= Permissions::SEND_MESSAGES_IN_THREADS;
        }
        _ => needed |= Permissions::SEND_MESSAGES,
    }
    perms.contains(needed)
}

/// Is this interaction one of our conversion commands?
fn is_convert_command(command: &CommandInteraction) -> bool {
    match command.data.kind {
        CommandType::ChatInput => command.data.name == CONVERT_COMMAND,
        CommandType::Message => command.data.name == CONVERT_MESSAGE_COMMAND,
        _ => false,
    }
}

fn source(data: &CommandData) -> Option<Source> {
    match data.kind {
        CommandType::ChatInput => {
            let link = string_option(data, LINK_OPTION)?;
            (!link.trim().is_empty()).then(|| Source {
                content: link.to_string(),
                reply_to: None,
                alternative_x_source: string_option(data, SOURCE_OPTION) == Some(SOURCE_VX),
            })
        }
        CommandType::Message => {
            let target_id = data.target_id?;
            let target = data
                .resolved
                .messages
                .get(&MessageId::new(target_id.get()))?;
            Some(Source {
                content: target.content.clone(),
                reply_to: Some(MessageId::new(target_id.get())),
                alternative_x_source: false,
            })
        }
        _ => None,
    }
}

/// Reads a text value from the command options (used by all command modules).
fn string_option<'a>(data: &'a CommandData, name: &str) -> Option<&'a str> {
    data.options.iter().find_map(|option| match &option.value {
        CommandDataOptionValue::String(value) if option.name == name => Some(value.as_str()),
        _ => None,
    })
}

/// `/ignore-me`: the choice belongs to the user and holds in every server.
async fn toggle_ignored(ctx: &Context, command: &CommandInteraction) {
    let lang = Lang::from_locale(&command.locale);
    let user = command.user.id;
    let content = match crate::store::blocking(move || crate::store::toggle_ignored(user)).await {
        Some(true) => lang.pick(
            "Tamam, bağlantılarına artık kendiliğimden dokunmam. `/dönüştür` yine çalışır. Geri almak için aynı komutu tekrar yaz.",
            "Done. I will not convert your links by myself anymore. `/convert` still works. Use this command again to undo it.",
        ),
        Some(false) => lang.pick(
            "Tamam, bağlantılarını yeniden karta dönüştürürüm.",
            "Done. I will turn your links into cards again.",
        ),
        None => lang.pick(
            "Seçimin kaydedilemedi, biraz sonra tekrar dene.",
            "Your choice could not be saved. Try again in a moment.",
        ),
    };
    reply_ephemeral(ctx, command, content).await;
}

fn spotify_target(id: &str, kind: &serenity::all::ComponentInteractionDataKind) -> Option<String> {
    use serenity::all::ComponentInteractionDataKind;
    match (id.strip_suffix(":jump"), kind) {
        (None, ComponentInteractionDataKind::Button) => Some(id.to_owned()),
        (Some(prefix), ComponentInteractionDataKind::StringSelect { values }) => {
            let [value] = values.as_slice() else {
                return None;
            };
            let page = value.parse::<usize>().ok()?;
            (page < 25).then(|| format!("{prefix}:{page}"))
        }
        _ => None,
    }
}

/// Page button of the Spotify track list and the Miniflux "Devamını oku" button: updates the
/// message in place.
///
/// Answers "update deferred" (type 6) first, because fetching the embed again could miss the
/// three-second window. Then the message is read as raw JSON, only the list + page buttons are
/// replaced and `@original` is edited. The page changes for everyone; the clicking user needs no
/// permission.
///
/// "Devamını oku" of Reddit and Steam news and "Tam gönderiyi gör" of a quoted tweet do not change
/// the card: they open a new message visible only to the clicking user (type 5, ephemeral), whose
/// ◀ ▶ buttons edit only that message.
async fn edit_card_component(
    ctx: &Context,
    component: &ComponentInteraction,
    client: &reqwest::Client,
    config: &Config,
    app_settings: &SharedSettings,
) {
    let custom_id = &component.data.custom_id;
    let reading = custom_id.starts_with(pager::TEXT_CUSTOM_ID_PREFIX);
    let opening = reading
        && !component
            .message
            .flags
            .is_some_and(|flags| flags.contains(MessageFlags::EPHEMERAL));
    let ack = if opening {
        serde_json::json!({ "type": 5, "data": { "flags": 64 } })
    } else {
        serde_json::json!({ "type": 6 })
    };
    let deferred = ctx
        .http
        .create_interaction_response(component.id, &component.token, &ack, Vec::new())
        .await;
    if let Err(err) = deferred {
        warn!(interaction = %component.id, "card interaction could not be deferred: {err:?}");
        return;
    }

    let application_id = component.application_id.get();
    let lang = Lang::from_locale(&component.locale);
    // Hidden text is for the clicking user; a public card keeps the language of its sharer.
    let engine = async || {
        let reader = if reading {
            Some(component.user.id)
        } else {
            converters::builtin::original_author(component.message.id).await
        };
        crate::locale::resolve(
            ctx,
            app_settings,
            component.guild_id,
            component.channel_id,
            reader,
        )
        .await
        .engine
    };
    let result = async {
        if reading {
            let selected;
            let target =
                if let serenity::all::ComponentInteractionDataKind::StringSelect { values } =
                    &component.data.kind
                {
                    selected = pager::thread_selection(custom_id, values)
                        .ok_or("invalid thread selection")?;
                    &selected
                } else {
                    custom_id
                };
            let payload = pager::text_page(client, config, &engine().await, target).await?;
            return raw::edit_interaction_response(
                client,
                application_id,
                &component.token,
                &payload,
                &[],
            )
            .await
            .map_err(|err| format!("message could not be edited: {err:?}"));
        }
        let message = raw::get_interaction_original(client, application_id, &component.token)
            .await
            .map_err(|err| format!("message could not be read: {err:?}"))?;
        let mut components = message
            .get("components")
            .cloned()
            .ok_or("the message has no components")?;
        if custom_id.starts_with(miniflux::CUSTOM_ID_PREFIX) {
            miniflux::toggle(custom_id, &mut components, engine().await.lang).await?;
        } else if custom_id.starts_with(pager::CUSTOM_ID_PREFIX) {
            pager::turn_page(client, config, &engine().await, custom_id, &mut components).await?;
        } else {
            let target = spotify_target(custom_id, &component.data.kind)
                .ok_or("invalid Spotify selection")?;
            spotify::turn_page(client, &target, &mut components, engine().await.lang).await?;
        }
        let payload = serde_json::json!({
            "components": components,
            "allowed_mentions": { "parse": [] },
        });
        raw::edit_interaction_response(client, application_id, &component.token, &payload, &[])
            .await
            .map_err(|err| format!("message could not be edited: {err:?}"))
    }
    .await;

    if let Err(err) = result {
        warn!(interaction = %component.id, "card component could not be replaced: {err}");
        if opening {
            let notice = lang.pick(
                "Metin açılamadı, biraz sonra tekrar dene.",
                "The text could not be opened. Try again in a moment.",
            );
            // The deferred response must not stay at "thinking…": the error is written into it.
            let body = serde_json::json!({ "content": notice });
            let _ = raw::edit_interaction_response(
                client,
                application_id,
                &component.token,
                &body,
                &[],
            )
            .await;
        } else {
            let notice = lang.pick(
                "Kart güncellenemedi, biraz sonra tekrar dene.",
                "The card could not be updated. Try again in a moment.",
            );
            let body = serde_json::json!({ "content": notice, "flags": 64 });
            let _ = ctx
                .http
                .create_followup_message(&component.token, &body, Vec::new())
                .await;
        }
    }
}

/// Apps → Yenile: the sharer or the bot owner regenerates the card they right-clicked (see
/// `builtin::regenerate`).
async fn refresh_card(
    ctx: &Context,
    command: &CommandInteraction,
    client: &reqwest::Client,
    config: &Config,
    app_settings: &SharedSettings,
) {
    let lang = Lang::from_locale(&command.locale);
    let Some(message_id) = command.data.target_id.map(|id| MessageId::new(id.get())) else {
        return;
    };
    // The owner can refresh any card, others only those they shared (same record as Sil).
    let sharer = converters::builtin::original_author(message_id).await;
    if config.owner_id != Some(command.user.id) && sharer != Some(command.user.id) {
        reply_ephemeral(
            ctx,
            command,
            lang.pick(
                "Bu kartı yalnızca paylaşan kişi ya da bot sahibi yenileyebilir.",
                "Only the person who shared this card or the bot owner can refresh it.",
            ),
        )
        .await;
        return;
    }
    // A refresh skips the cache and downloads the media again: it uses the same slots as
    // `/dönüştür`.
    let Ok(_slot) = converters::INTERACTION_SLOTS.try_acquire() else {
        reply_ephemeral(ctx, command, converters::ConvertError::Busy.message(lang)).await;
        return;
    };
    let (guild_id, channel_id) = (command.guild_id, command.channel_id);
    if let Err(err) = command.defer_ephemeral(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }

    let result = async {
        // `resolved.messages` has no Components V2 components: the card is read as raw JSON.
        let card = raw::get_channel_messages(
            client,
            &config.discord_token,
            channel_id,
            Some(message_id),
            1,
        )
        .await
        .map_err(|err| converters::builtin::RefreshError::Unreadable(err.to_string()))?;
        // The card keeps the language of its sharer.
        let settings =
            crate::locale::resolve(ctx, app_settings, guild_id, channel_id, sharer).await;
        converters::builtin::regenerate(ctx, client, config, &settings.engine, guild_id, &card)
            .await
    }
    .await;

    let content = match result {
        Ok((platform, false)) => {
            let name = platform.display_name();
            lang.pick(
                format!("✅ {name} kartı yeniden oluşturuldu."),
                format!("✅ The {name} card was refreshed."),
            )
        }
        Ok((platform, true)) => {
            let name = platform.display_name();
            lang.pick(
                format!(
                    "✅ {name} kartı yeniden oluşturuldu. Eski webhook artık olmadığı için kart aynı \
                     gönderenle yeniden gönderildi, eskisi silindi."
                ),
                format!(
                    "✅ The {name} card was refreshed. Its old webhook no longer exists, so the card \
                     was sent again with the same sender and the old one was deleted."
                ),
            )
        }
        Err(err) => {
            warn!(message = %message_id, "Card could not be refreshed: {err:?}");
            format!("❌ {}", err.message(lang))
        }
    };
    if let Err(err) = command
        .edit_response(&ctx.http, EditInteractionResponse::new().content(content))
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

/// Apps → Sil: the sharer (from the persistent record) or a member with Manage Messages in the
/// channel deletes the card. A bot message without a record (an AI reply) can be deleted only by a
/// moderator; messages of others are left alone.
async fn delete_card(ctx: &Context, command: &CommandInteraction) {
    let lang = Lang::from_locale(&command.locale);
    let Some(message_id) = command.data.target_id.map(|id| MessageId::new(id.get())) else {
        return;
    };
    let user_id = command.user.id;
    // The author of an impersonated webhook card is not its sharer: the sharer comes from the
    // record.
    let recorded_author = converters::builtin::original_author(message_id).await;
    let bot_id = ctx.cache.current_user().id;
    let is_bot_message = command
        .data
        .resolved
        .messages
        .get(&message_id)
        .is_some_and(|msg| msg.author.id == bot_id);
    if recorded_author.is_none() && !is_bot_message {
        reply_ephemeral(
            ctx,
            command,
            lang.pick(
                "Yalnızca botun kartları silinebilir.",
                "Only cards of the bot can be deleted.",
            ),
        )
        .await;
        return;
    }

    let is_author = recorded_author == Some(user_id);
    // The author is authorized anyway: no member/permission query.
    let is_moderator = match command.guild_id {
        Some(guild_id) if !is_author => {
            let member = match command.member.as_deref() {
                Some(member) => Ok(member.clone()),
                None => guild_id.member(&ctx.http, user_id).await,
            };
            member.is_ok_and(|member| {
                crate::handler::can_manage_messages(ctx, guild_id, command.channel_id, &member)
            })
        }
        _ => false,
    };
    if !crate::handler::may_delete_card(recorded_author, user_id, is_moderator) {
        warn!(user = %user_id, message = %message_id, "Unauthorized attempt to delete a card");
        reply_ephemeral(
            ctx,
            command,
            lang.pick(
                "Bu kartı yalnızca paylaşan kişi ya da Mesajları Yönet izni olan biri silebilir.",
                "Only the person who shared this card or someone with Manage Messages can delete it.",
            ),
        )
        .await;
        return;
    }

    info!(user = %user_id, author = ?recorded_author, message = %message_id, "Card deletion authorized");
    // Deletion can hit a rate limit and miss the 3 s response window: defer first.
    if let Err(err) = command.defer_ephemeral(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }
    let started = std::time::Instant::now();
    let deleted = command
        .channel_id
        .delete_message(&ctx.http, message_id)
        .await;
    crate::telemetry::record_phase(crate::telemetry::Phase::Delete, started.elapsed());
    let content = match deleted {
        Ok(()) => {
            // The card is gone: drop its record too.
            converters::builtin::forget_author(message_id).await;
            lang.pick("🗑️ Kart silindi.", "🗑️ Card deleted.")
        }
        Err(err) => {
            error!(message = %message_id, "Card could not be deleted: {err:?}");
            lang.pick(
                "❌ Kart silinemedi (bot bu kanalda mı, Mesajları Yönet izni var mı?).",
                "❌ The card could not be deleted (is the bot in this channel, does it have Manage Messages?).",
            )
        }
    };
    if let Err(err) = command
        .edit_response(&ctx.http, EditInteractionResponse::new().content(content))
        .await
    {
        error!(interaction = %command.id, "Interaction response could not be updated: {err:?}");
    }
}

async fn reply_ephemeral(ctx: &Context, command: &CommandInteraction, content: &str) {
    let builder = CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .content(content)
            .ephemeral(true),
    );
    if let Err(err) = command.create_response(&ctx.http, builder).await {
        error!(interaction = %command.id, "Interaction response could not be sent: {err:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_send_needs_view_and_the_right_send_permission() {
        let view = Permissions::VIEW_CHANNEL;
        let send = view | Permissions::SEND_MESSAGES;
        let thread_send = view | Permissions::SEND_MESSAGES_IN_THREADS;
        let text = Some(ChannelType::Text);
        let thread = Some(ChannelType::PublicThread);
        let private = Some(ChannelType::PrivateThread);

        assert!(
            can_send(None, text, false),
            "without permission info the old behavior applies"
        );
        assert!(can_send(Some(send), text, false));
        assert!(!can_send(Some(Permissions::SEND_MESSAGES), text, false));
        assert!(!can_send(Some(send), thread, false));
        assert!(can_send(Some(thread_send), thread, false));
        assert!(
            !can_send(Some(thread_send), private, false),
            "membership unknown"
        );
        assert!(can_send(
            Some(thread_send | Permissions::MANAGE_THREADS),
            private,
            false
        ));
        assert!(can_send(Some(Permissions::ADMINISTRATOR), private, false));
        assert!(
            can_send(Some(thread_send), private, true),
            "cached: the bot is a member"
        );
    }

    #[test]
    fn command_names_are_discord_compatible() {
        assert!(CONVERT_COMMAND.len() <= 32);
        assert_eq!(CONVERT_COMMAND, CONVERT_COMMAND.to_lowercase());
        assert!(!CONVERT_COMMAND.contains(' '));
        assert!(CONVERT_MESSAGE_COMMAND.len() <= 32);

        let definitions = definitions();
        assert_eq!(definitions.len(), 6);
        assert!(REFRESH_COMMAND.len() <= 32);
        assert!(DELETE_COMMAND.len() <= 32);
    }

    #[test]
    fn chat_input_link_option_is_extracted() {
        let data: CommandData = serde_json::from_value(serde_json::json!({
            "id": "1",
            "name": CONVERT_COMMAND,
            "type": 1,
            "options": [{ "name": LINK_OPTION, "type": 3, "value": "https://x.com/u/status/1" }]
        }))
        .expect("the command data must parse");

        let source = source(&data).expect("the link option must be found");
        assert_eq!(source.content, "https://x.com/u/status/1");
        assert!(
            !source.alternative_x_source,
            "the default source is FxTwitter"
        );
    }

    #[test]
    fn vx_source_option_selects_the_alternative_x_source() {
        let data: CommandData = serde_json::from_value(serde_json::json!({
            "id": "1",
            "name": CONVERT_COMMAND,
            "type": 1,
            "options": [
                { "name": LINK_OPTION, "type": 3, "value": "https://x.com/u/status/1" },
                { "name": SOURCE_OPTION, "type": 3, "value": SOURCE_VX }
            ]
        }))
        .expect("the command data must parse");

        assert!(
            source(&data)
                .expect("the link must be found")
                .alternative_x_source
        );

        let chat =
            serde_json::to_value(&definitions()[0]).expect("the command must serialize to JSON");
        assert_eq!(chat["options"][1]["name"], SOURCE_OPTION);
        assert_eq!(chat["options"][1]["choices"][1]["value"], SOURCE_VX);
    }

    #[test]
    fn blank_link_option_is_treated_as_missing() {
        let data: CommandData = serde_json::from_value(serde_json::json!({
            "id": "1",
            "name": CONVERT_COMMAND,
            "type": 1,
            "options": [{ "name": LINK_OPTION, "type": 3, "value": "   " }]
        }))
        .expect("the command data must parse");

        assert!(source(&data).is_none());
    }

    #[test]
    fn message_command_uses_the_target_message() {
        use serenity::all::{ChannelId, Message};

        let mut target = Message::default();
        target.id = MessageId::new(42);
        target.channel_id = ChannelId::new(7);
        target.content = "bak https://x.com/u/status/1".to_string();

        let data: CommandData = serde_json::from_value(serde_json::json!({
            "id": "1",
            "name": CONVERT_MESSAGE_COMMAND,
            "type": 3,
            "target_id": "42",
            "resolved": { "messages": { "42": target } }
        }))
        .expect("the message command data must parse");

        let source = source(&data).expect("the target message must be found");
        assert_eq!(source.content, "bak https://x.com/u/status/1");
        assert_eq!(source.reply_to, Some(MessageId::new(42)));
    }

    #[test]
    fn spotify_page_choice_only_replaces_the_page() {
        use serenity::all::ComponentInteractionDataKind as Kind;
        let id = "spotify:page:album:abc:jump";
        let pick = |value: &str| {
            spotify_target(
                id,
                &Kind::StringSelect {
                    values: vec![value.into()],
                },
            )
        };
        assert_eq!(pick("2").as_deref(), Some("spotify:page:album:abc:2"));
        assert!(pick("25").is_none());
        assert!(pick("other:1").is_none());
        assert!(spotify_target(id, &Kind::Button).is_none());
    }

    #[test]
    fn command_payloads_match_discord_schema() {
        let definitions = definitions();

        let chat =
            serde_json::to_value(&definitions[0]).expect("the command must serialize to JSON");
        assert_eq!(chat["name"], CONVERT_COMMAND);
        assert!(
            chat["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "the chat command must have a description"
        );
        assert_eq!(chat["options"][0]["name"], LINK_OPTION);
        assert_eq!(chat["options"][0]["type"], 3);
        assert_eq!(
            chat["options"][0]["required"], true,
            "link must be required so that `/dönüştür <link>` works without typing link:"
        );
        assert_ne!(
            chat["options"][1]["required"], true,
            "the source must stay optional"
        );

        let message =
            serde_json::to_value(&definitions[1]).expect("the command must serialize to JSON");
        assert_eq!(message["name"], CONVERT_MESSAGE_COMMAND);
        assert_eq!(message["type"], 3);
        assert!(
            message["options"].as_array().is_none_or(Vec::is_empty),
            "a message command has no options: {message}"
        );
    }

    #[test]
    fn slash_command_is_available_in_guild_and_user_dm_contexts() {
        let definitions = definitions();
        let chat =
            serde_json::to_value(&definitions[0]).expect("the command must serialize to JSON");

        // Without the contexts field Discord stores `null` and the command is missing in DMs.
        assert_eq!(chat["contexts"], serde_json::json!([0, 1, 2]));
        // User install is enabled: USER_INSTALL must be sent explicitly, otherwise the command is
        // missing in user contexts/DMs.
        assert_eq!(chat["integration_types"], serde_json::json!([0, 1]));

        let message =
            serde_json::to_value(&definitions[1]).expect("the command must serialize to JSON");
        // The message command must appear in the right-click menu of DMs/group DMs too.
        assert_eq!(message["contexts"], serde_json::json!([0, 1, 2]));
        assert_eq!(message["integration_types"], serde_json::json!([0, 1]));
    }

    /// Limits from Discord's application command reference; one bad definition makes Discord reject
    /// the registration of all commands.
    #[test]
    fn all_definitions_respect_discord_limits() {
        fn check(value: &serde_json::Value, slash: bool) {
            let (name, tr) = (&value["name"], &value["name_localizations"]["tr"]);
            for name in [name, tr].into_iter().filter_map(serde_json::Value::as_str) {
                assert!((1..=32).contains(&name.chars().count()), "{name}");
                if slash {
                    assert_eq!(name, name.to_lowercase());
                    assert!(
                        name.chars()
                            .all(|c| c.is_alphanumeric() || "-_".contains(c))
                    );
                } else {
                    // The reference allows mixed case and spaces here, nothing else.
                    assert!(
                        name.chars()
                            .all(|c| c.is_alphanumeric() || "-_ ".contains(c))
                    );
                }
            }
            let descriptions = [
                &value["description"],
                &value["description_localizations"]["tr"],
            ];
            for text in descriptions
                .into_iter()
                .filter_map(serde_json::Value::as_str)
            {
                assert!(text.chars().count() <= 100, "{text}");
            }
            let options = value["options"].as_array().map_or(&[][..], Vec::as_slice);
            let mut names: Vec<_> = options
                .iter()
                .map(|option| option["name"].as_str())
                .collect();
            names.extend(
                options
                    .iter()
                    .filter_map(|option| option["name_localizations"]["tr"].as_str())
                    .map(Some),
            );
            let total = names.len();
            names.sort_unstable();
            names.dedup();
            assert_eq!(names.len(), total, "option names clash in {name}");
            for option in options {
                check(option, true);
            }
        }
        let commands = serde_json::to_value(all_definitions()).unwrap();
        let commands = commands.as_array().unwrap();
        let mut seen = std::collections::HashSet::new();
        for command in commands {
            let kind = command["type"].as_u64().unwrap_or(1);
            check(command, kind == 1);
            assert!(command.to_string().chars().count() < 8000);
            assert!(seen.insert((kind, command["name"].to_string())));
            if let Some(tr) = command["name_localizations"]["tr"].as_str() {
                assert!(seen.insert((kind, format!("{tr:?}"))), "{tr}");
            }
        }
    }

    #[test]
    fn help_fits_into_a_message() {
        for lang in [Lang::Tr, Lang::En] {
            assert!(help(lang).chars().count() <= 2000);
        }
    }

    #[test]
    fn usage_mentions_both_entry_points() {
        assert!(usage(Lang::Tr).contains("/dönüştür"));
        assert!(usage(Lang::Tr).contains("Uygulamalar"));
        assert!(usage(Lang::En).contains("/convert") && usage(Lang::En).contains("Apps"));
    }
}
