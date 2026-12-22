//! Slash commands and message (right-click) commands.
//!
//! Discord **does not send the replied-to message** with a slash command: it has no
//! `message_reference` (only message commands deliver their target in `resolved.messages`). "Reply
//! to a message and type `/dönüştür`" is therefore not possible in the Discord API; the same
//! conversion is offered in two places instead:
//!
//! - `/dönüştür <link>`: takes the link directly as an argument (the `link` option is required, so
//!   pasting works without typing `link:`).
//! - **Right-click a message → Apps → Dönüştür**: converts the link in the target message.
//!
//! Both use the same conversion engine and role filters and ignore the per-platform module switches
//! of the WebUI (an explicit command always converts). X translation is on by default for commands;
//! the target language comes from the WebUI setting.
//!
//! Fun commands (`/uyum`, `/düello`, `/sayı-tahmini`, `/8top`) are in [`fun`], `/gif-yap` (X video
//! to GIF) in [`gif`], Letterboxd following (`/letterboxd`) in [`letterboxd`] and Steam search
//! (`/steam`) in [`steam`].

pub mod fun;
pub mod gif;
pub mod hooks;
pub mod letterboxd;
pub mod steam;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serenity::all::{
    AuthorizingIntegrationOwner, ChannelType, Command, CommandData, CommandDataOptionValue,
    CommandInteraction, CommandOptionType, CommandType, ComponentInteraction, Context,
    CreateCommand, CreateCommandOption, CreateInteractionResponse,
    CreateInteractionResponseMessage, EditInteractionResponse, GuildId, Http, InstallationContext,
    Interaction, InteractionContext, MessageFlags, MessageId, Permissions,
};
use tokio::sync::RwLock;
use tracing::{error, info, warn};

use crate::config::Config;
use crate::converters::builtin::{miniflux, pager, raw, spotify};
use crate::converters::{self, CommandSource as Source, ConvertError};
use crate::settings::AppSettings;

/// Name of the chat input command. Discord command names must be lowercase.
pub const CONVERT_COMMAND: &str = "dönüştür";
/// Name of the command shown when right-clicking a message.
pub const CONVERT_MESSAGE_COMMAND: &str = "Dönüştür";
/// Chat command option that carries the link.
pub const LINK_OPTION: &str = "link";
/// Chat command option that picks the X data source (FxTwitter by default).
pub const SOURCE_OPTION: &str = "kaynak";
/// [`SOURCE_OPTION`] value: the fallback X source (vxTwitter).
const SOURCE_VX: &str = "vx";

/// Message command with which a card is regenerated from its right-click menu.
pub const REFRESH_COMMAND: &str = "Yenile";

/// Message command with which the sharer or a moderator deletes a card.
pub const DELETE_COMMAND: &str = "Sil";

/// Short usage text shown when there is no link.
pub const USAGE: &str = "Bir bağlantı ver: `/dönüştür https://x.com/kullanici/status/123`\n\
Bir mesajı dönüştürmek için: sağ tık → **Apps → Dönüştür**. \
(Discord, slash komutlarına yanıtlanan mesajı eklemez; bu yüzden mesaj komutu kullanılır.)\n\
X kartında medya (ör. GIF) bozuksa: `/dönüştür https://... kaynak:vxTwitter (yedek)`.";

static COMMANDS_REGISTERED: AtomicBool = AtomicBool::new(false);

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
        let commands = definitions()
            .into_iter()
            .chain(fun::definitions())
            .chain(gif::definitions())
            .chain(letterboxd::definitions())
            .chain(steam::definitions())
            .collect();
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
            .description("Bir sosyal medya bağlantısını dönüştürür (X, Instagram, Reddit, TikTok, Bluesky ve daha fazlası).")
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    LINK_OPTION,
                    "Dönüştürülecek bağlantı",
                )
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
                    "X gönderisinin veri kaynağı (FxTwitter medyayı bozarsa vxTwitter)",
                )
                .required(false)
                .add_string_choice("FxTwitter (varsayılan)", "fx")
                .add_string_choice("vxTwitter (yedek)", SOURCE_VX),
            ),
        // The message command must appear in the right-click → Apps menu in DMs/group DMs too: with
        // user install the target message arrives in `resolved.messages`. GUILD alone removed it
        // from that menu.
        everywhere(CreateCommand::new(CONVERT_MESSAGE_COMMAND))
            .kind(CommandType::Message)
            // Discord expects an empty description for USER/MESSAGE commands.
            .description(""),
        // Visible to everyone; the sharer or `OWNER_ID` can run it (see `refresh_card`).
        everywhere(CreateCommand::new(REFRESH_COMMAND))
            .kind(CommandType::Message)
            .description(""),
        // Visible to everyone; the sharer or a member with Manage Messages can delete (see
        // `delete_card`).
        everywhere(CreateCommand::new(DELETE_COMMAND))
            .kind(CommandType::Message)
            .description(""),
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
    app_settings: Arc<RwLock<AppSettings>>,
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
    app_settings: &Arc<RwLock<AppSettings>>,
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
        let content = match command.data.kind {
            CommandType::ChatInput => USAGE,
            _ => ConvertError::Unsupported.message(),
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
    app_settings: &Arc<RwLock<AppSettings>>,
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
    let parent_id =
        crate::handler::discord_thread_parent(ctx, command.guild_id, command.channel_id).await;
    let mut settings = app_settings.read().await.get_message_settings(
        command.guild_id,
        command.channel_id,
        parent_id,
    );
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
        Ok((platform, _)) => format!(
            "✅ {} bağlantısı karta dönüştürüldü.",
            platform.display_name()
        ),
        Err(err) => err.message().to_string(),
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

/// Page button of the Spotify track list and the Miniflux "Devamını oku" button: updates the
/// message in place.
///
/// Answers "update deferred" (type 6) first, because fetching the embed again could miss the
/// three-second window. Then the message is read as raw JSON, only the list + page buttons are
/// replaced and `@original` is edited. The page changes for everyone; the clicking user needs no
/// permission.
///
/// "Devamını oku" of Reddit and Steam news does not change the card: it opens a new message visible
/// only to the clicking user (type 5, ephemeral), whose ◀ ▶ buttons edit only that message.
async fn edit_card_component(
    ctx: &Context,
    component: &ComponentInteraction,
    client: &reqwest::Client,
    config: &Config,
    app_settings: &Arc<RwLock<AppSettings>>,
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
    let engine = async || {
        let parent_id =
            crate::handler::discord_thread_parent(ctx, component.guild_id, component.channel_id)
                .await;
        app_settings
            .read()
            .await
            .get_message_settings(component.guild_id, component.channel_id, parent_id)
            .engine
    };
    let result = async {
        if reading {
            let payload = pager::text_page(client, config, &engine().await, custom_id).await?;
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
            miniflux::toggle(custom_id, &mut components).await?;
        } else if custom_id.starts_with(pager::CUSTOM_ID_PREFIX) {
            pager::turn_page(client, config, &engine().await, custom_id, &mut components).await?;
        } else {
            spotify::turn_page(client, custom_id, &mut components).await?;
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
            let notice = "Metin açılamadı, biraz sonra tekrar dene.";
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
            let notice = "Kart güncellenemedi, biraz sonra tekrar dene.";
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
    app_settings: &Arc<RwLock<AppSettings>>,
) {
    let Some(message_id) = command.data.target_id.map(|id| MessageId::new(id.get())) else {
        return;
    };
    // The owner can refresh any card, others only those they shared (same record as Sil).
    if config.owner_id != Some(command.user.id)
        && converters::builtin::original_author(message_id).await != Some(command.user.id)
    {
        reply_ephemeral(
            ctx,
            command,
            "Bu kartı yalnızca paylaşan kişi ya da bot sahibi yenileyebilir.",
        )
        .await;
        return;
    }
    // A refresh skips the cache and downloads the media again: it uses the same slots as
    // `/dönüştür`.
    let Ok(_slot) = converters::INTERACTION_SLOTS.try_acquire() else {
        reply_ephemeral(ctx, command, converters::ConvertError::Busy.message()).await;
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
        .map_err(|err| format!("Mesaj okunamadı (bot bu kanalda mı?): {err}"))?;
        let parent_id = crate::handler::discord_thread_parent(ctx, guild_id, channel_id).await;
        let settings = app_settings
            .read()
            .await
            .get_message_settings(guild_id, channel_id, parent_id);
        converters::builtin::regenerate(ctx, client, config, &settings.engine, guild_id, &card)
            .await
    }
    .await;

    let content = match result {
        Ok((platform, false)) => {
            format!("✅ {} kartı yeniden oluşturuldu.", platform.display_name())
        }
        Ok((platform, true)) => format!(
            "✅ {} kartı yeniden oluşturuldu. Eski webhook artık olmadığı için kart aynı \
             gönderenle yeniden gönderildi, eskisi silindi.",
            platform.display_name()
        ),
        Err(err) => {
            warn!(message = %message_id, "Kart yeniden oluşturulamadı: {err}");
            format!("❌ {err}")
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
        reply_ephemeral(ctx, command, "Yalnızca botun kartları silinebilir.").await;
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
            "Bu kartı yalnızca paylaşan kişi ya da Mesajları Yönet izni olan biri silebilir.",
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
            "🗑️ Kart silindi."
        }
        Err(err) => {
            error!(message = %message_id, "Card could not be deleted: {err:?}");
            "❌ Kart silinemedi (bot bu kanalda mı, Mesajları Yönet izni var mı?)."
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
        assert_eq!(definitions.len(), 4);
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

    #[test]
    fn usage_mentions_both_entry_points() {
        assert!(USAGE.contains("/dönüştür"));
        assert!(USAGE.contains("Apps"));
    }
}
