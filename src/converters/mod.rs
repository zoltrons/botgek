pub mod builtin;
pub mod parser;
pub mod tracking;

use serenity::all::{
    CommandInteraction, Context, GuildId, Message, MessageId, MessageReference,
    MessageReferenceKind,
};
use std::sync::LazyLock;
use std::sync::OnceLock;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{self, Sender, error::TrySendError};
use tracing::{error, warn};

use crate::config::Config;
use crate::locale::Lang;
use crate::settings::GuildSettings;

/// The single-consumer conversion queue prevents unbounded tasks per Discord event. When it is full
/// a new link is not silently delayed but explicitly rejected, keeping the original message.
pub const CONVERSION_QUEUE_CAPACITY: usize = 32;

/// Number of conversions running at once. Jobs run in parallel so that a single slow one (Reddit
/// video, 30 s timeout) does not delay the cards of other servers; the limit stays below the native
/// flow's own capacity (`builtin::handle`, 16).
const CONVERSION_WORKERS: usize = 8;

/// Jobs (running + queued) one server may hold at once, so a link flood in one server leaves room
/// for the others.
const GUILD_JOBS: usize = 16;

struct ConversionJob {
    ctx: Context,
    msg: Message,
    client: reqwest::Client,
    config: Config,
    settings: GuildSettings,
    /// At least one; each becomes a card.
    posts: Vec<parser::ParsedPost>,
    /// When the job entered the queue; the wait is measured when a worker takes it.
    enqueued_at: std::time::Instant,
    /// The source message counts as "converting" until the job ends.
    _guard: InFlight,
}

static CONVERSION_QUEUE: OnceLock<Sender<ConversionJob>> = OnceLock::new();

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Change {
    #[default]
    None,
    Edited,
    Deleted,
}

#[derive(Default)]
struct Active {
    guild: Option<GuildId>,
    change: Change,
    // Dropping the job drops the sender and wakes the waiting events. The value is the card that
    // took the place of the deleted original.
    done: tokio::sync::watch::Sender<Option<MessageId>>,
}

#[derive(Default)]
struct Jobs {
    active: std::collections::HashMap<MessageId, Active>,
    closing: bool,
}

impl Jobs {
    fn reserve(&mut self, id: MessageId, guild: Option<GuildId>) -> bool {
        if self.closing {
            return false;
        }
        if guild.is_some()
            && self
                .active
                .values()
                .filter(|job| job.guild == guild)
                .count()
                >= GUILD_JOBS
        {
            warn!(
                ?guild,
                "Conversion share of the server is used up; original message preserved"
            );
            return false;
        }
        let std::collections::hash_map::Entry::Vacant(slot) = self.active.entry(id) else {
            return false;
        };
        slot.insert(Active {
            guild,
            ..Default::default()
        });
        true
    }

    fn close(&mut self) -> Vec<tokio::sync::watch::Receiver<Option<MessageId>>> {
        self.closing = true;
        self.active
            .values()
            .map(|job| job.done.subscribe())
            .collect()
    }
}

/// Stop accepting jobs and wait until existing ones, including the queue, are released.
pub async fn drain() {
    let pending = in_flight().close();
    for mut done in pending {
        let _ = done.changed().await;
    }
}

static IN_FLIGHT: LazyLock<std::sync::Mutex<Jobs>> = LazyLock::new(Default::default);

struct InFlight(MessageId);

impl InFlight {
    fn new(id: MessageId, guild: Option<GuildId>) -> Option<Self> {
        if !in_flight().reserve(id, guild) {
            return None;
        }
        Some(Self(id))
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        in_flight().active.remove(&self.0);
    }
}

fn in_flight() -> std::sync::MutexGuard<'static, Jobs> {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn change(id: MessageId) -> Change {
    in_flight()
        .active
        .get(&id)
        .map_or(Change::None, |job| job.change)
}

fn mark(id: MessageId, change: Change) -> Option<tokio::sync::watch::Receiver<Option<MessageId>>> {
    let mut jobs = in_flight();
    let job = jobs.active.get_mut(&id)?;
    if job.change != Change::Deleted {
        job.change = change;
    }
    Some(job.done.subscribe())
}

/// Records the card that took the place of a deleted original.
fn set_replacement(id: MessageId, card: MessageId) {
    if let Some(job) = in_flight().active.get(&id) {
        job.done.send_replace(Some(card));
    }
}

/// Waits for the conversion of a message, if one is running. Returns the card that took its place
/// if the original was deleted.
pub async fn replacement(id: MessageId) -> Option<MessageId> {
    let mut done = in_flight().active.get(&id)?.done.subscribe();
    let _ = done.changed().await;
    *done.borrow()
}

static CONVERSION_SLOTS: LazyLock<std::sync::Arc<Semaphore>> =
    LazyLock::new(|| std::sync::Arc::new(Semaphore::new(CONVERSION_WORKERS)));

fn spawn_job(job: ConversionJob, permit: tokio::sync::OwnedSemaphorePermit) {
    crate::telemetry::record_phase(
        crate::telemetry::Phase::QueueWait,
        job.enqueued_at.elapsed(),
    );
    // Each job runs in its own task: a panic loses only that card and does not kill the queue
    // consumer.
    tokio::spawn(async move {
        let _permit = permit;
        convert_links(&job).await;
        crate::telemetry::CONVERSION_QUEUE_COMPLETED
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    });
}

/// Sends a card for each link of the message, then settles the original.
///
/// shortcut: one after the other, so the cards keep their order; fetch ahead if messages with
/// several slow links become common.
async fn convert_links(job: &ConversionJob) {
    let mut cards = Vec::new();
    for parsed in &job.posts {
        // An edited or deleted source is handled by `tracking` once this job ends.
        if change(job.msg.id) != Change::None {
            break;
        }
        let sent = process_message(
            &job.ctx,
            &job.msg,
            &job.client,
            &job.config,
            &job.settings,
            parsed,
            None,
        )
        .await;
        cards.extend(sent.map(|(message_id, _)| (message_id, parsed)));
    }
    let Some(&(first_card, _)) = cards.first() else {
        return;
    };
    let complete = cards.len() == job.posts.len();
    let deleted = builtin::settle_original(
        &job.ctx,
        &job.msg,
        &job.config,
        &job.settings.engine,
        &cards,
        complete,
    )
    .await;
    if deleted {
        set_replacement(job.msg.id, first_card);
    }
}

fn conversion_sender() -> &'static Sender<ConversionJob> {
    CONVERSION_QUEUE.get_or_init(|| {
        let (sender, mut receiver) = mpsc::channel::<ConversionJob>(CONVERSION_QUEUE_CAPACITY);
        tokio::spawn(async move {
            loop {
                // Jobs are taken only when a slot is free: waiting jobs keep using channel
                // capacity, which preserves the backpressure (`try_send` → Full).
                let Ok(permit) = CONVERSION_SLOTS.clone().acquire_owned().await else {
                    break;
                };
                let Some(job) = receiver.recv().await else {
                    break;
                };
                crate::telemetry::CONVERSION_QUEUE_DEPTH
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                spawn_job(job, permit);
            }
        });
        sender
    })
}

/// Queues the supported social media link in the user's message.
///
/// If the queue is full the job is dropped and counted: the original message stays and the caller
/// can go on to the AI flow. Link/module/role checks run before queueing, so unauthorized jobs use
/// no capacity.
pub async fn enqueue_message(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
) {
    let Some(job) = prepare_job(ctx, msg, client, config, settings).await else {
        return;
    };

    // Fast path: with a free worker slot, skip the `mpsc` channel and the consumer wakeup.
    if let Ok(permit) = CONVERSION_SLOTS.clone().try_acquire_owned() {
        crate::telemetry::CONVERSION_QUEUE_ENQUEUED
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        spawn_job(job, permit);
        return;
    }

    crate::telemetry::CONVERSION_QUEUE_DEPTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let Err(err) = conversion_sender().try_send(job) else {
        crate::telemetry::CONVERSION_QUEUE_ENQUEUED
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return;
    };
    crate::telemetry::CONVERSION_QUEUE_DEPTH.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    crate::telemetry::CONVERSION_QUEUE_SATURATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::telemetry::OVERLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match err {
        TrySendError::Full(_) => warn!(
            capacity = CONVERSION_QUEUE_CAPACITY,
            "Conversion queue capacity reached; original message preserved"
        ),
        TrySendError::Closed(_) => {
            error!("Conversion queue worker stopped; original message preserved");
        }
    }
}

/// **Concurrent** conversions from interactions such as `/dönüştür`.
///
/// An interaction keeps the user waiting, so it has a small capacity of its own, separate from the
/// automatic queue: under load the command answers "busy" right away and queued cards are not
/// delayed.
const INTERACTION_WORKERS: usize = 4;
pub(crate) static INTERACTION_SLOTS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(INTERACTION_WORKERS));

/// Result of a conversion from an interaction (slash/message command).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    /// No supported link in the message/argument.
    Unsupported,
    /// The role filter does not allow this conversion for the user.
    RoleDenied,
    /// The capacity for concurrent interaction conversions is full.
    Busy,
    /// The link could not be resolved or the card could not be sent.
    Failed,
}

impl ConvertError {
    /// Short explanation without secrets for Discord.
    pub fn message(self, lang: Lang) -> &'static str {
        match self {
            Self::Unsupported => lang.pick(
                "Desteklenen bir bağlantı bulunamadı. Örnek: `/dönüştür link:https://x.com/kullanici/status/123`",
                "No supported link was found. Example: `/convert link:https://x.com/user/status/123`",
            ),
            Self::RoleDenied => lang.pick(
                "Sunucunun rol filtresi bu dönüştürmeye izin vermiyor.",
                "The role filter of this server does not allow this conversion.",
            ),
            Self::Busy => lang.pick(
                "Dönüşüm kapasitesi şu an dolu; birkaç saniye sonra tekrar dene.",
                "The bot is at capacity right now. Try again in a few seconds.",
            ),
            Self::Failed => lang.pick(
                "Bağlantı dönüştürülemedi (gönderi silinmiş veya kaynağa erişilemiyor olabilir).",
                "The link could not be converted (the post may be deleted or its site unreachable).",
            ),
        }
    }
}

/// Settings copy for an interaction conversion.
///
/// X translation is **on by default** for the command: even with `auto_translate` off for the
/// server, the command translates. The target and the excluded languages stay.
///
/// Impersonation follows the server's choice alone: the reply reference of a message command is
/// made by the bot, so the "reply as the bot" exception does not apply.
fn interaction_settings(settings: &GuildSettings) -> GuildSettings {
    let mut settings = settings.clone();
    settings.engine.auto_translate = true;
    settings.engine.impersonate_skip_replies = false;
    settings
}

/// Extracts the text to convert and the message to reply to from the command.
pub(crate) struct CommandSource {
    pub content: String,
    /// The target message of a message command; `None` for a chat command.
    pub reply_to: Option<MessageId>,
    /// `kaynak:vxTwitter` was chosen: X data comes from the fallback source.
    pub alternative_x_source: bool,
}

/// Converts a link from an interaction and **waits** for the result.
///
/// Differences from the automatic message flow:
/// - **Ignores the platform module switch:** the user called the command explicitly, so it converts
///   even if the platform is off for the server. The role filter and channel/thread engine settings
///   still apply.
/// - **X translation is on by default**, even with `auto_translate` off for the server; the target
///   language (`translation_target`) stays.
/// - There is no user message to delete, so `delete_original` is off for this job. The target
///   message of a message command stays, but its link preview is hidden.
/// - Impersonation follows the server setting; the identity is the user of the command.
/// - The result goes back to the caller, which updates the command response with it.
///
/// `actor` is the user **of the command**: they pass the role filter, appear in the card's
/// "Gönderen" mention and get the permission to delete the card (not the author of the target
/// message).
pub async fn convert_now(
    ctx: &Context,
    source: &CommandSource,
    command: &CommandInteraction,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
    delivery: Option<&builtin::InteractionDelivery>,
) -> Result<(parser::Platform, bool), ConvertError> {
    let content = source.content.as_str();
    let reply_to = source.reply_to;
    let actor = &command.user;
    let actor_member = command.member.as_deref();
    let guild_id = command.guild_id;
    let channel_id = command.channel_id;
    let Some(parsed) = parser::parse_message(content) else {
        return Err(ConvertError::Unsupported);
    };

    // The command was called explicitly, so a platform switched off for the server is no obstacle.
    // The role filter still applies: the module key determines the platform of card and role
    // filter.
    let role_filter = settings.role_filter(parsed.platform.into());
    if !crate::policy::allows(
        ctx,
        guild_id,
        actor.id,
        actor_member.map(|member| member.roles.as_slice()),
        &role_filter,
    )
    .await
    {
        return Err(ConvertError::RoleDenied);
    }

    let Ok(_slot) = INTERACTION_SLOTS.try_acquire() else {
        return Err(ConvertError::Busy);
    };

    let mut msg = Message::default();
    msg.id = generated_message_id();
    msg.channel_id = channel_id;
    msg.guild_id = guild_id;
    msg.author = actor.clone();
    msg.member = actor_member.cloned().map(|member| Box::new(member.into()));
    msg.content = content.to_string();
    if let Some(target_id) = reply_to {
        let mut reference = MessageReference::new(MessageReferenceKind::default(), channel_id)
            .message_id(target_id)
            .fail_if_not_exists(false);
        if let Some(guild_id) = guild_id {
            reference = reference.guild_id(guild_id);
        }
        msg.message_reference = Some(reference);
    }

    // There is no source message, so no user message to delete. X translation is on by default for
    // interactions (see `interaction_settings`).
    let mut job_config = config.clone();
    job_config.delete_original = false;
    let job_settings = interaction_settings(settings);

    let delivered = process_message(
        ctx,
        &msg,
        client,
        &job_config,
        &job_settings,
        &parsed,
        delivery,
    )
    .await;
    if delivered.is_some_and(|(_, in_interaction)| !in_interaction)
        && let Some(target) = reply_to
    {
        let resolved = command.data.resolved.messages.get(&target);
        let flags = resolved.and_then(|message| message.flags);
        builtin::hide_link_preview(ctx, guild_id, channel_id, target, flags).await;
    }
    // `bool`: the card is the interaction response itself (must not be overwritten with a
    // confirmation).
    delivered
        .map(|(_, in_interaction)| (parsed.platform, in_interaction))
        .ok_or(ConvertError::Failed)
}

/// Id of the artificial message made for an interaction.
///
/// It points at no real Discord message and only fills the required field of `Message`. Deletion
/// and impersonation are off for this job, so no REST call uses it. Still, it is a non-zero
/// snowflake with a plausible time.
fn generated_message_id() -> serenity::all::MessageId {
    let now_ms = crate::utils::unix_millis();
    serenity::all::MessageId::new(now_ms.saturating_sub(crate::utils::DISCORD_EPOCH_MS) << 22)
}

async fn prepare_job(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
) -> Option<ConversionJob> {
    // Without a supported link there is nothing to do.
    if parser::shared_links(&msg.content, &[]).is_empty() {
        return None;
    }
    let guard = InFlight::new(msg.id, msg.guild_id)?;
    let posts = allowed_links(ctx, msg, settings).await;
    if posts.is_empty() {
        return None;
    }

    Some(ConversionJob {
        ctx: ctx.clone(),
        msg: msg.clone(),
        client: client.clone(),
        config: config.clone(),
        settings: settings.clone(),
        posts,
        enqueued_at: std::time::Instant::now(),
        _guard: guard,
    })
}

/// The links of a shared message that get a card: supported, module on, role filter passed, author
/// not opted out.
async fn allowed_links(
    ctx: &Context,
    msg: &Message,
    settings: &GuildSettings,
) -> Vec<parser::ParsedPost> {
    let author = msg.author.id;
    if crate::store::blocking(move || crate::store::is_ignored(author)).await {
        return Vec::new();
    }
    let mut checked: Vec<parser::Platform> = Vec::new();
    let mut refused: Vec<parser::Platform> = Vec::new();
    // A refused platform makes room for a later link, so the list is read again until it is clean.
    loop {
        let posts = parser::shared_links(&msg.content, &refused);
        let Some(platform) = posts
            .iter()
            .map(|post| post.platform)
            .find(|platform| !checked.contains(platform))
        else {
            return posts;
        };
        checked.push(platform);
        let allowed = settings.enabled(platform.into())
            && crate::policy::allows(
                ctx,
                msg.guild_id,
                author,
                msg.member.as_ref().map(|m| m.roles.as_slice()),
                &settings.role_filter(platform.into()),
            )
            .await;
        if !allowed {
            refused.push(platform);
        }
    }
}

/// Runs the conversion end to end. Returns the card and whether it is the interaction response if it
/// was sent, and `None` if the source could not be resolved, capacity was full or Discord rejected it.
/// Every platform gets a native card; a failed conversion leaves the original message as is.
async fn process_message(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
    parsed: &parser::ParsedPost,
    delivery: Option<&builtin::InteractionDelivery>,
) -> Option<(MessageId, bool)> {
    match builtin::handle(ctx, msg, client, parsed, config, &settings.engine, delivery).await {
        builtin::HandleResult::Sent {
            message_id,
            in_interaction,
        } => Some((message_id, in_interaction)),
        builtin::HandleResult::Busy | builtin::HandleResult::Ambiguous => None,
        builtin::HandleResult::Failed => {
            warn!(
                "Native card could not be made, conversion skipped: {}",
                parsed.original_url
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shutdown_rejects_new_jobs_and_waits_for_existing_ones() {
        let mut jobs = Jobs::default();
        let id = MessageId::new(1);
        assert!(jobs.reserve(id, None));
        let mut pending = jobs.close();
        assert!(!jobs.reserve(MessageId::new(2), None));
        assert_eq!(pending.len(), 1);
        assert!(!pending[0].has_changed().unwrap());
        jobs.active.remove(&id);
        assert!(pending[0].changed().await.is_err());
    }

    #[test]
    fn one_server_cannot_take_the_whole_queue() {
        let mut jobs = Jobs::default();
        let guild = |id| Some(GuildId::new(id));
        for id in 1..=GUILD_JOBS as u64 {
            assert!(jobs.reserve(MessageId::new(id), guild(1)));
        }
        assert!(!jobs.reserve(MessageId::new(100), guild(1)));
        assert!(jobs.reserve(MessageId::new(100), guild(2)));
        assert!(jobs.reserve(MessageId::new(101), None));
    }

    #[tokio::test]
    async fn edits_wait_for_release_and_deletion_wins() {
        let id = MessageId::new(424_242);
        let guard = InFlight::new(id, None).unwrap();
        assert!(InFlight::new(id, None).is_none());
        let mut waiter = mark(id, Change::Edited).unwrap();
        assert_eq!(change(id), Change::Edited);
        mark(id, Change::Deleted);
        mark(id, Change::Edited);
        assert_eq!(change(id), Change::Deleted);
        assert!(!waiter.has_changed().unwrap());
        drop(guard);
        assert!(waiter.changed().await.is_err());
        assert!(InFlight::new(id, None).is_some());
    }

    #[tokio::test]
    async fn replacement_waits_for_the_card_of_a_deleted_original() {
        let (deleted, kept) = (MessageId::new(424_243), MessageId::new(424_244));
        assert_eq!(replacement(deleted).await, None, "no conversion");

        let guard = InFlight::new(deleted, None).unwrap();
        let (card, ()) = tokio::join!(biased; replacement(deleted), async {
            set_replacement(deleted, MessageId::new(7));
            drop(guard);
        });
        assert_eq!(card, Some(MessageId::new(7)));

        let guard = InFlight::new(kept, None).unwrap();
        let (card, ()) = tokio::join!(biased; replacement(kept), async { drop(guard) });
        assert_eq!(card, None, "original kept");
    }

    #[tokio::test]
    async fn conversion_queue_rejects_after_fixed_capacity_and_keeps_fifo_order() {
        let (sender, mut receiver) = mpsc::channel(CONVERSION_QUEUE_CAPACITY);

        for value in 0..CONVERSION_QUEUE_CAPACITY {
            sender
                .try_send(value)
                .expect("capacity should admit each slot");
        }
        assert!(matches!(
            sender.try_send(CONVERSION_QUEUE_CAPACITY),
            Err(TrySendError::Full(value)) if value == CONVERSION_QUEUE_CAPACITY
        ));

        for expected in 0..CONVERSION_QUEUE_CAPACITY {
            assert_eq!(receiver.recv().await, Some(expected));
        }
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn interaction_settings_force_translation_and_keep_the_rest() {
        let mut settings = GuildSettings::default();
        settings.engine.auto_translate = false;
        settings.engine.impersonate_user = true;
        settings.engine.translation_target = "de".to_string();

        let resolved = interaction_settings(&settings);

        assert!(
            resolved.engine.auto_translate,
            "an interaction conversion must turn X translation on by default"
        );
        assert!(
            resolved.engine.impersonate_user,
            "impersonation follows the server setting"
        );
        assert!(
            !resolved.engine.impersonate_skip_replies,
            "a message command is not a reply of the user"
        );
        assert_eq!(
            resolved.engine.translation_target, "de",
            "the target language setting must be kept"
        );
    }
}
