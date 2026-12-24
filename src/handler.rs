use serenity::all::{
    Channel, ChannelId, Context, CreateAllowedMentions, CreateMessage, EventHandler, GuildId,
    Interaction, Message, MessageId, MessageReference, MessageType, MessageUpdateEvent,
    Permissions, Ready, UserId, async_trait,
};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{error, info, warn};

static AI_COOLDOWNS: LazyLock<Mutex<HashMap<UserId, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static BOT_SOURCE_GUARD: LazyLock<Mutex<HashMap<MessageId, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
const BOT_SOURCE_TTL: Duration = Duration::from_secs(300);

/// Minimum time between two AI requests of the same user.
const AI_USER_COOLDOWN: Duration = Duration::from_secs(3);
const AI_BUDGET_WINDOW: Duration = Duration::from_secs(10);
const AI_GLOBAL_REQUESTS_PER_WINDOW: u32 = 20;
const AI_GUILD_REQUESTS_PER_WINDOW: u32 = 5;

struct RateWindow {
    started: Instant,
    used: u32,
}

impl RateWindow {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            used: 0,
        }
    }

    fn available(&self, now: Instant, limit: u32) -> bool {
        now.duration_since(self.started) >= AI_BUDGET_WINDOW || self.used < limit
    }

    fn consume(&mut self, now: Instant) {
        if now.duration_since(self.started) >= AI_BUDGET_WINDOW {
            self.started = now;
            self.used = 0;
        }
        self.used = self.used.saturating_add(1);
    }
}

struct AiBudgetState {
    global: RateWindow,
    guilds: HashMap<GuildId, RateWindow>,
}

static AI_BUDGETS: LazyLock<Mutex<AiBudgetState>> = LazyLock::new(|| {
    let now = Instant::now();
    Mutex::new(AiBudgetState {
        global: RateWindow::new(now),
        guilds: HashMap::new(),
    })
});

async fn consume_ai_budget(guild_id: Option<GuildId>) -> bool {
    let now = Instant::now();
    let mut budgets = AI_BUDGETS.lock().await;
    budgets
        .guilds
        .retain(|_, window| now.duration_since(window.started) < AI_BUDGET_WINDOW);

    let guild_available = guild_id
        .and_then(|id| budgets.guilds.get(&id))
        .is_none_or(|window| window.available(now, AI_GUILD_REQUESTS_PER_WINDOW));
    if !budgets.global.available(now, AI_GLOBAL_REQUESTS_PER_WINDOW) || !guild_available {
        return false;
    }

    budgets.global.consume(now);
    if let Some(id) = guild_id {
        budgets
            .guilds
            .entry(id)
            .or_insert_with(|| RateWindow::new(now))
            .consume(now);
    }
    true
}

use crate::config::Config;
use crate::converters;
use crate::locale::Lang;
use crate::settings::{GuildSettings, SharedSettings};
use crate::utils::{DISCORD_CONTENT_LIMIT, truncate_chars};

pub struct Handler {
    pub config: Config,
    pub settings: SharedSettings,
    pub http_client: reqwest::Client,
}

#[async_trait]
impl EventHandler for Handler {
    async fn shard_stage_update(&self, _ctx: Context, event: serenity::all::ShardStageUpdateEvent) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::ShardStage);
        crate::telemetry::DISCORD_READY.store(
            event.new == serenity::gateway::ConnectionStage::Connected,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    async fn ready(&self, ctx: Context, ready: Ready) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::Ready);
        crate::telemetry::DISCORD_READY.store(true, std::sync::atomic::Ordering::Relaxed);
        crate::alerts::init(ctx.http.clone(), self.config.owner_id);
        crate::converters::builtin::avatar_emoji::preload(ctx.http.clone());
        info!("===========================================");
        info!("Botgek connected successfully!");
        info!("Logged in as: {}", ready.user.tag());
        info!("Conversion: native cards for all platforms (no proxy)");
        info!(
            "Instagram session cookie: {}",
            if self.config.instagram_sessionid.is_some() {
                "set (reels/videos play on the card)"
            } else {
                "not set (reels show the cover frame + a label)"
            }
        );
        info!(
            "AI integration: {}",
            match (
                self.config.groq_api_key.is_some(),
                self.config.gemini_api_key.is_some(),
            ) {
                (true, true) => "Enabled (Groq + Gemini)",
                (true, false) => "Enabled (Groq; no image reading or fallback)",
                (false, true) => "Enabled (Gemini; no web search)",
                (false, false) => "Disabled (no API key)",
            }
        );
        info!(
            "Delete original message (master switch; server/channel setting in /settings): {}",
            self.config.delete_original
        );
        info!("===========================================");

        // Global slash + message commands, visible everywhere including DMs. Registration is a
        // network request, so the gateway event loop does not wait for it.
        let http = ctx.http;
        let dev_guild = self.config.dev_guild_id;
        tokio::spawn(async move { crate::commands::register(http, dev_guild).await });
    }

    /// Slash and right-click (message) commands.
    async fn interaction_create(&self, ctx: Context, interaction: Interaction) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::Interaction);
        // Fetching data + sending a card can take long. The command side defers the interaction
        // right away, so the handler runs in its own task. `commands::handle` runs it in a task and
        // catches panics.
        tokio::spawn(crate::commands::handle(
            ctx,
            interaction,
            self.http_client.clone(),
            self.config.clone(),
            self.settings.clone(),
        ));
    }

    async fn message(&self, ctx: Context, msg: Message) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::Message);
        let current_user_id = ctx.cache.current_user().id;
        if msg.author.id == current_user_id || msg.webhook_id.is_some() {
            return;
        }
        if !matches!(msg.kind, MessageType::Regular | MessageType::InlineReply) {
            return;
        }

        // In this order: the notice waits for the card of a link in the reply.
        self.answer(&ctx, &msg, current_user_id).await;
        self.notify_sharer(&ctx, &msg, current_user_id).await;
    }

    /// Greets a new server with the setup message. The event also fires for every known server at
    /// startup and after an outage; `joined_at` tells a real join apart.
    async fn guild_create(&self, ctx: Context, guild: serenity::all::Guild, is_new: Option<bool>) {
        let age = crate::utils::unix_secs() as i64 - guild.joined_at.unix_timestamp();
        if is_new == Some(true) && age < 600 {
            info!(guild = %guild.id, "Joined a server");
            crate::commands::settings::welcome(&ctx, &guild, &self.http_client, &self.config).await;
        }
    }

    /// The bot was removed from a server: its settings and follows are deleted. An outage also
    /// sends this event, marked as `unavailable`.
    async fn guild_delete(
        &self,
        _ctx: Context,
        incomplete: serenity::all::UnavailableGuild,
        _full: Option<serenity::all::Guild>,
    ) {
        if incomplete.unavailable {
            return;
        }
        let id = incomplete.id;
        info!(guild = %id, "Left a server; deleting its data");
        crate::store::blocking(move || crate::store::forget_guild(id)).await;
        let cleared = crate::settings::update_guild(&self.settings, id, |_, guild| {
            *guild = crate::settings::GuildOverride::default();
        })
        .await;
        if let Err(err) = cleared {
            error!(guild = %id, "Settings of the left server could not be deleted: {err:?}");
        }
    }

    /// The sharer deletes their card by reacting with ❌.
    async fn reaction_add(&self, ctx: Context, reaction: serenity::all::Reaction) {
        if !reaction.emoji.unicode_eq(DELETE_REACTION) {
            return;
        }
        let Some(user) = reaction.user_id else {
            return;
        };
        if converters::builtin::original_author(reaction.message_id).await == Some(user) {
            info!(%user, message = %reaction.message_id, "Card deletion by reaction");
            converters::tracking::delete_card(&ctx, reaction.channel_id, reaction.message_id).await;
        }
    }

    /// If a source message is deleted, its card is deleted too.
    async fn message_delete(
        &self,
        ctx: Context,
        _channel_id: ChannelId,
        deleted_message_id: MessageId,
        _guild_id: Option<GuildId>,
    ) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::MessageDelete);
        converters::tracking::source_deleted(&ctx, deleted_message_id).await;
    }

    async fn message_delete_bulk(
        &self,
        ctx: Context,
        _channel_id: ChannelId,
        multiple_deleted_messages_ids: Vec<MessageId>,
        _guild_id: Option<GuildId>,
    ) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::MessageDelete);
        converters::tracking::sources_deleted(&ctx, &multiple_deleted_messages_ids).await;
    }

    /// If a source message is edited, its card follows the link (see `converters::tracking`).
    async fn message_update(
        &self,
        ctx: Context,
        _old_if_available: Option<Message>,
        _new: Option<Message>,
        event: MessageUpdateEvent,
    ) {
        crate::telemetry::gateway_event(crate::telemetry::GatewayEvent::MessageUpdate);
        converters::tracking::source_edited(
            &ctx,
            &event,
            &self.http_client,
            &self.config,
            &self.settings,
        )
        .await;
    }
}

impl Handler {
    /// Converts the links of a message and answers with the AI. An ordinary chat message without a
    /// link, bot mention or reply (where the AI is allowed) triggers nothing: it skips resolving the
    /// settings (a full copy) and the channel query.
    async fn answer(&self, ctx: &Context, msg: &Message, current_user_id: UserId) {
        let could_convert = msg.content.contains("://");
        let could_chat =
            msg.message_reference.is_some() || msg.mentions.iter().any(|u| u.id == current_user_id);
        if !could_convert && (!could_chat || !self.settings.read().await.ai_allowed(msg.guild_id)) {
            return;
        }

        let current_settings = crate::locale::resolve(
            ctx,
            &self.settings,
            msg.guild_id,
            msg.channel_id,
            Some(msg.author.id),
        )
        .await;

        // Bot sources can only enter an explicitly enabled conversion. The AI flow below never runs
        // for bot input, and impersonation is forced off for bots.
        if msg.author.bot {
            if !current_settings.engine.respond_to_bots || !claim_bot_source(msg.id).await {
                return;
            }
            let mut bot_settings = current_settings.clone();
            bot_settings.engine.impersonate_user = false;
            converters::enqueue_message(ctx, msg, &self.http_client, &self.config, &bot_settings)
                .await;
            return;
        }

        // 1. Social media link conversion
        converters::enqueue_message(ctx, msg, &self.http_client, &self.config, &current_settings)
            .await;

        // 2. AI chat through a bot mention or a reply. With the module off, no REST/record query is
        //    made for the
        // replied-to message.
        if current_settings.enabled(crate::settings::Module::AiChat) {
            self.reply_with_ai(ctx, msg, current_user_id, &current_settings)
                .await;
        }
    }

    /// A reply to a card notifies nobody, because the card belongs to a webhook or the bot. Mentions
    /// the person who shared it instead. A reply whose link became a card is deleted, so the mention
    /// then answers that card.
    async fn notify_sharer(&self, ctx: &Context, msg: &Message, bot_id: UserId) {
        let Some(card) = msg.referenced_message.as_deref() else {
            return;
        };
        if card.webhook_id.is_none() && card.author.id != bot_id {
            return;
        }
        let Some(sharer) = converters::builtin::original_author(card.id).await else {
            return;
        };
        if !wants_notice(msg, card, sharer) {
            return;
        }
        let settings = crate::locale::resolve(
            ctx,
            &self.settings,
            msg.guild_id,
            msg.channel_id,
            Some(sharer),
        )
        .await;
        if !settings.engine.notify_sharer {
            return;
        }
        let target = converters::replacement(msg.id).await.unwrap_or(msg.id);
        let notice = CreateMessage::new()
            .content(format!("{}<@{sharer}>", converters::builtin::REPLY_NOTICE))
            // Not `soft_reply`: a mention that points at a deleted message is useless.
            .reference_message((msg.channel_id, target))
            .allowed_mentions(
                CreateAllowedMentions::new()
                    .users([sharer])
                    .replied_user(false),
            );
        if let Err(err) = msg.channel_id.send_message(&ctx.http, notice).await {
            warn!("Reply notice could not be sent: {err:?}");
        }
    }

    /// Produces an AI chat reply when the bot is mentioned or a message of the bot that is not a
    /// card is replied to. Cheap checks (role, empty prompt, slot) come before the user cooldown
    /// and guild/global budget are spent.
    async fn reply_with_ai(
        &self,
        ctx: &Context,
        msg: &Message,
        bot_id: UserId,
        settings: &GuildSettings,
    ) {
        let referenced = referenced_message_info(ctx, msg, bot_id).await;
        let should_trigger = should_trigger_ai_chat(
            msg.mentions.iter().any(|u| u.id == bot_id),
            referenced.as_ref().map(|r| r.message.author.id),
            referenced.as_ref().is_some_and(|r| r.bot_output),
            bot_id,
        );
        if !should_trigger {
            return;
        }
        if !crate::policy::allows(
            ctx,
            msg.guild_id,
            msg.author.id,
            msg.member.as_ref().map(|m| m.roles.as_slice()),
            &settings.role_filter(crate::settings::Module::AiChat),
        )
        .await
        {
            return;
        }
        let keys = crate::ai::Keys {
            groq: self.config.groq_api_key.as_deref(),
            gemini: self.config.gemini_api_key.as_deref(),
        };
        if !keys.any() {
            info!(
                "The bot was mentioned or replied to, but neither GROQ_API_KEY nor GEMINI_API_KEY is set in .env."
            );
            return;
        }

        // An empty mention makes sense only with a replied-to message or an image ("@bot" + reply =
        // "what do you think of this?"). The context itself is collected after the budget checks.
        let bare_mention = msg
            .content
            .replace(&format!("<@{bot_id}>"), "")
            .replace(&format!("<@!{bot_id}>"), "")
            .trim()
            .is_empty();
        if bare_mention && referenced.is_none() && !crate::ai::discord::has_images(msg) {
            return;
        }
        if !crate::ai::has_capacity() {
            warn!(
                "AI provider slots are full, request skipped: {}",
                msg.author.id
            );
            return;
        }
        if !claim_ai_cooldown(msg.author.id).await {
            warn!("AI rate limit exceeded, request skipped: {}", msg.author.id);
            return;
        }
        if !consume_ai_budget(msg.guild_id).await {
            warn!(
                guild_id = ?msg.guild_id,
                "AI guild/global budget exhausted, request skipped"
            );
            return;
        }

        // Discord "typing..." indicator
        let _ = msg.channel_id.broadcast_typing(&ctx.http).await;

        // Reply chain, replied-to message, images and server emojis; identities become pseudonyms
        // (see `ai::discord`).
        let emojis = crate::ai::discord::GuildEmojis::from_cache(ctx, msg.guild_id);
        let Some(gathered) = crate::ai::discord::gather(
            ctx,
            &self.http_client,
            msg,
            referenced.as_ref().map(|r| &r.message),
            bot_id,
            &emojis,
        )
        .await
        else {
            return;
        };
        let prompt = crate::ai::ChatPrompt {
            model: &settings.ai.model,
            system_prompt: &settings.ai.system_prompt,
            user_prompt: &gathered.query,
            conversation: &gathered.conversation,
        };
        let content = match crate::ai::query(&self.http_client, &keys, &prompt).await {
            Ok(reply) => truncate_chars(
                &sanitize_mentions(&emojis.render(&reply)),
                DISCORD_CONTENT_LIMIT,
            ),
            Err(e) => {
                // The details go only to the log: Discord users must not learn about the server
                // configuration (.env, API key).
                error!("Error while producing the AI reply: {e}");
                ai_error_notice(&e, settings.engine.lang).to_string()
            }
        };
        // Safety: @everyone, role or user mentions in LLM output do not notify anyone.
        let allowed_mentions = CreateAllowedMentions::new()
            .empty_roles()
            .empty_users()
            .everyone(false)
            .replied_user(true);
        let builder = CreateMessage::new()
            .content(content)
            .reference_message(soft_reply(msg))
            .allowed_mentions(allowed_mentions);
        if let Err(e) = msg.channel_id.send_message(&ctx.http, builder).await {
            error!("AI reply could not be sent to Discord: {:?}", e);
        }
    }
}

const DELETE_REACTION: &str = "❌";

/// Should a reply to a card mention its sharer? Not for their own reply, a silent message, a reply
/// with its ping turned off, or when the reply mentions them already.
fn wants_notice(reply: &Message, card: &Message, sharer: UserId) -> bool {
    // A reply ping puts the card's author in `mentions`. Discord never lists a webhook there, so
    // the ping choice is unknown for a webhook card.
    let ping_off =
        card.webhook_id.is_none() && !reply.mentions.iter().any(|user| user.id == card.author.id);
    let silent = reply
        .flags
        .is_some_and(|flags| flags.contains(serenity::all::MessageFlags::SUPPRESS_NOTIFICATIONS));
    reply.guild_id.is_some()
        && !reply.author.bot
        && reply.author.id != sharer
        && !silent
        && !ping_off
        && !reply.mentions.iter().any(|user| user.id == sharer)
}

/// The replied-to message and what the AI trigger decision needs from it.
struct ReferencedMessage {
    message: Message,
    /// Card, embed, feed entry or command response (see `builtin::is_bot_output`).
    bot_output: bool,
}

/// Reads the replied-to message from the gateway payload, otherwise through REST.
async fn referenced_message_info(
    ctx: &Context,
    msg: &Message,
    bot_id: UserId,
) -> Option<ReferencedMessage> {
    let fetched;
    let referenced = if let Some(referenced) = msg.referenced_message.as_deref() {
        referenced
    } else {
        let id = msg.message_reference.as_ref()?.message_id?;
        fetched = msg.channel_id.message(&ctx.http, id).await.ok()?;
        &fetched
    };
    Some(ReferencedMessage {
        bot_output: crate::converters::builtin::is_bot_output(referenced, bot_id).await,
        message: referenced.clone(),
    })
}

/// Claims the AI cooldown of a user; `false` if it has not passed yet.
async fn claim_ai_cooldown(user: UserId) -> bool {
    let mut cooldowns = AI_COOLDOWNS.lock().await;
    cooldowns.retain(|_, at| at.elapsed() < AI_USER_COOLDOWN);
    if cooldowns.contains_key(&user) {
        return false;
    }
    cooldowns.insert(user, Instant::now());
    true
}

/// Turns a provider error into a user-facing notice without secrets.
fn ai_error_notice(error: &crate::ai::AiError, lang: Lang) -> &'static str {
    use crate::ai::AiError;
    match error {
        AiError::Busy | AiError::RateLimited(_) => {
            lang.pick(
                "Model sağlayıcısı şu an yoğunluk veya hız sınırı nedeniyle yanıt veremedi. Birkaç saniye sonra tekrar dene.",
                "The model provider is too busy or hit a rate limit and could not reply. Try again in a few seconds.",
            )
        }
        AiError::Auth(_)
        | AiError::BadRequest(_)
        | AiError::InvalidModel(_)
        | AiError::NoProvider(_) => {
            lang.pick(
                "AI servisinin yapılandırmasında bir sorun var; bot sahibinin bakması gerekiyor.",
                "The AI service is not set up correctly; the bot owner needs to take a look.",
            )
        }
        AiError::Blocked(_) => {
            lang.pick(
                "Bu mesaja yanıt veremiyorum; model sağlayıcısının içerik filtresine takıldı.",
                "I can't reply to this message; the model provider's content filter blocked it.",
            )
        }
        AiError::Truncated => {
            lang.pick(
                "Model uzun uzun düşündü ama bir cevaba varamadı 🤔 Soruyu biraz daha kısa sorar mısın?",
                "The model thought long and hard but never got to an answer 🤔 Could you ask a shorter question?",
            )
        }
        AiError::Network(_)
        | AiError::Timeout
        | AiError::Unavailable(_)
        | AiError::Empty
        | AiError::Malformed(_) => {
            lang.pick(
                "AI servisi şu an geçici olarak yanıt veremedi. Biraz sonra tekrar dene.",
                "The AI service is temporarily unavailable. Try again in a bit.",
            )
        }
    }
}

pub(crate) async fn discord_thread_parent(
    ctx: &Context,
    guild_id: Option<GuildId>,
    channel_id: ChannelId,
) -> Option<ChannelId> {
    // DM channels have no threads: `None` without a REST call.
    let guild_id = guild_id?;
    let cached = ctx.cache.guild(guild_id).and_then(|guild| {
        guild
            .channels
            .get(&channel_id)
            .or_else(|| guild.threads.iter().find(|thread| thread.id == channel_id))
            .map(|channel| (channel.kind, channel.parent_id))
    });
    if let Some((kind, parent)) = cached {
        return parent.filter(|_| crate::converters::builtin::is_thread_kind(kind));
    }
    let fetched = tokio::time::timeout(Duration::from_secs(3), ctx.http.get_channel(channel_id))
        .await
        .ok()?
        .ok()?;
    match fetched {
        Channel::Guild(channel) if crate::converters::builtin::is_thread_kind(channel.kind) => {
            channel.parent_id
        }
        _ => None,
    }
}

/// Apps → Sil decision: the recorded sharer or a member who can manage messages. A bot message
/// without a record (an AI reply) can be deleted only by a moderator.
pub(crate) fn may_delete_card(author: Option<UserId>, user: UserId, moderator: bool) -> bool {
    author == Some(user) || moderator
}

/// Can the member manage messages (or administrate) in this channel?
///
/// Threads are cached in `guild.threads` and inherit permissions from their parent channel; looking
/// only at `guild.channels` ignored channel overwrites in threads and fell back to server-wide
/// permissions.
pub(crate) fn can_manage_messages(
    ctx: &Context,
    guild_id: GuildId,
    channel_id: ChannelId,
    member: &serenity::all::Member,
) -> bool {
    let allowed = |perms: Permissions| {
        perms.contains(Permissions::MANAGE_MESSAGES) || perms.contains(Permissions::ADMINISTRATOR)
    };
    if let Some(guild) = ctx.cache.guild(guild_id) {
        let channel = guild.channels.get(&channel_id).or_else(|| {
            guild
                .threads
                .iter()
                .find(|thread| thread.id == channel_id)
                .and_then(|thread| thread.parent_id)
                .and_then(|parent| guild.channels.get(&parent))
        });
        if let Some(channel) = channel {
            return allowed(guild.user_permissions_in(channel, member));
        }
    }
    #[allow(
        deprecated,
        reason = "If the channel is not cached, fall back to the member permissions"
    )]
    member.permissions(&ctx.cache).is_ok_and(allowed)
}

/// Reply reference: if the target message is gone (e.g. a link converted with `DELETE_ORIGINAL`),
/// Discord sends the reply as a normal message instead of rejecting it with "Unknown message".
fn soft_reply(msg: &Message) -> MessageReference {
    MessageReference::from(msg).fail_if_not_exists(false)
}

async fn claim_bot_source(message_id: MessageId) -> bool {
    let now = Instant::now();
    let mut guard = BOT_SOURCE_GUARD.lock().await;
    guard.retain(|_, seen| now.duration_since(*seen) < BOT_SOURCE_TTL);
    if guard.contains_key(&message_id) {
        return false;
    }
    guard.insert(message_id, now);
    true
}

/// Decides whether a message triggers the AI chat. Rules:
/// 1. Reply to a bot output (card, embed, feed entry, command response; see
///    `builtin::is_bot_output`) -> NEVER (even with a mention).
/// 2. Reply to an AI chat reply of the bot -> yes.
/// 3. Not a reply to the bot but the bot is mentioned -> yes.
/// 4. Anything else -> no.
pub fn should_trigger_ai_chat(
    is_mentioned: bool,
    referenced_author_id: Option<UserId>,
    referenced_is_bot_output: bool,
    bot_id: UserId,
) -> bool {
    // Impersonated messages are not authored by the bot and are checked separately.
    if referenced_is_bot_output {
        return false;
    }

    referenced_author_id == Some(bot_id) || is_mentioned
}

/// Neutralizes @everyone, @here and role mentions from LLM or user input by inserting a zero-width
/// space (U+200B): Discord shows the text but never parses it as a mention.
pub fn sanitize_mentions(text: &str) -> String {
    static RE_EVERYONE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)@\s*everyone").unwrap());
    static RE_HERE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)@\s*here").unwrap());
    static RE_ROLES: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"<@&(\d+)>").unwrap());

    let step1 = RE_EVERYONE.replace_all(text, "@\u{200b}everyone");
    let step2 = RE_HERE.replace_all(&step1, "@\u{200b}here");
    let step3 = RE_ROLES.replace_all(&step2, "<@&\u{200b}$1>");

    step3.into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ai_cooldown_blocks_only_the_same_user() {
        let user = UserId::new(9_000_000_000_000_001);
        assert!(claim_ai_cooldown(user).await);
        assert!(!claim_ai_cooldown(user).await);
        assert!(claim_ai_cooldown(UserId::new(9_000_000_000_000_002)).await);
    }

    #[test]
    fn sharer_is_mentioned_only_for_somebody_elses_loud_reply() {
        let sharer = UserId::new(1);
        let mut card = Message::default();
        card.author.id = UserId::new(4);
        card.webhook_id = Some(serenity::all::WebhookId::new(4));
        let mut reply = Message::default();
        reply.guild_id = Some(GuildId::new(3));
        reply.author.id = UserId::new(2);
        assert!(wants_notice(&reply, &card, sharer));
        assert!(!wants_notice(&reply, &card, UserId::new(2)), "own card");
        reply.flags = Some(serenity::all::MessageFlags::SUPPRESS_NOTIFICATIONS);
        assert!(!wants_notice(&reply, &card, sharer), "@silent");
        reply.flags = None;
        let mut mentioned = reply.author.clone();
        mentioned.id = sharer;
        reply.mentions.push(mentioned);
        assert!(!wants_notice(&reply, &card, sharer), "already mentioned");
        reply.mentions.clear();
        card.webhook_id = None;
        assert!(!wants_notice(&reply, &card, sharer), "reply ping off");
        reply.mentions.push(card.author.clone());
        assert!(wants_notice(&reply, &card, sharer), "reply ping on");
        reply.guild_id = None;
        assert!(!wants_notice(&reply, &card, sharer), "DM");
    }

    #[test]
    fn ai_error_notice_never_leaks_provider_details() {
        use crate::ai::AiError;
        let notice = ai_error_notice(&AiError::Auth("invalid API key gsk_123".into()), Lang::Tr);
        assert!(!notice.contains("gsk_") && !notice.contains("401"));
        let notice = ai_error_notice(
            &AiError::NoProvider("model nope not found".into()),
            Lang::En,
        );
        assert!(!notice.contains("nope") && !notice.contains("404"));
        let limited = AiError::RateLimited(String::new());
        assert!(ai_error_notice(&limited, Lang::Tr).contains("hız sınırı"));
        assert!(ai_error_notice(&limited, Lang::En).contains("rate limit"));
    }

    #[test]
    fn test_sanitize_mentions() {
        let input = "Hi @everyone and @HERE, also @ everyone gather! Role: <@&123456789>";
        let cleaned = sanitize_mentions(input);

        assert!(!cleaned.contains("@everyone"));
        assert!(!cleaned.contains("@HERE"));
        assert!(!cleaned.contains("@ everyone"));
        assert!(!cleaned.contains("<@&123456789>"));

        assert!(cleaned.contains("@\u{200b}everyone"));
        assert!(cleaned.contains("@\u{200b}here"));
        assert!(cleaned.contains("<@&\u{200b}123456789>"));
    }

    #[test]
    fn test_should_trigger_ai_chat() {
        let bot_id = UserId::new(100);
        let user_id = UserId::new(200);

        // 1. Reply to a bot output: NEVER, whether the author is the bot or the impersonation
        //    webhook, even with a
        // mention.
        assert!(!should_trigger_ai_chat(true, Some(bot_id), true, bot_id));
        assert!(!should_trigger_ai_chat(true, Some(user_id), true, bot_id));

        // 2. A reply to the bot's AI reply triggers even without a mention.
        assert!(should_trigger_ai_chat(true, Some(bot_id), false, bot_id));
        assert!(should_trigger_ai_chat(false, Some(bot_id), false, bot_id));

        // 3. Mentioning the bot directly.
        assert!(should_trigger_ai_chat(true, None, false, bot_id));

        // 4. Replying to another user's message while mentioning the bot.
        assert!(should_trigger_ai_chat(true, Some(user_id), false, bot_id));

        // 5. Normal message: no mention, no reply to the bot.
        assert!(!should_trigger_ai_chat(false, None, false, bot_id));
        assert!(!should_trigger_ai_chat(false, Some(user_id), false, bot_id));
    }

    /// Sil: the sharer and moderators can delete; anyone else cannot, not even a message without a
    /// record.
    #[test]
    fn only_the_author_or_a_moderator_may_delete_a_card() {
        let author = UserId::new(1);
        let stranger = UserId::new(2);
        assert!(may_delete_card(Some(author), author, false));
        assert!(may_delete_card(Some(author), stranger, true));
        assert!(may_delete_card(None, stranger, true));
        assert!(!may_delete_card(Some(author), stranger, false));
        assert!(!may_delete_card(None, stranger, false));
    }

    #[tokio::test]
    async fn bot_duplicate_guard_is_bounded_and_idempotent() {
        let id = MessageId::new(987654321);
        assert!(claim_bot_source(id).await);
        assert!(!claim_bot_source(id).await);
    }
}
