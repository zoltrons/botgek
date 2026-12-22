//! Impersonation webhook: resolves the target channel, finds or creates the bot's webhook, caches
//! it and sends the card through it.

use std::sync::LazyLock;
use std::time::Duration;

use serenity::all::{Channel, ChannelId, ChannelType, Context, Message, MessageId, WebhookId};
use tracing::{info, warn};

use super::{Impersonation, coordination, is_thread_kind, raw};
use crate::config::Config;
use crate::telemetry::Cache;

/// Webhook name used for impersonation (a single one is kept and reused per channel).
const WEBHOOK_NAME: &str = "Botgek Native Embed";

/// Impersonation webhook of a channel (id + token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NamedWebhook {
    pub(super) id: WebhookId,
    pub(super) token: String,
}

/// Target of the impersonation webhook.
///
/// For threads (including forum posts) the webhook lives in the **parent channel**: Discord does
/// not support creating webhooks in threads, so it is looked up/created in the parent and the
/// message is sent with `thread_id`. Otherwise the impersonated send would be rejected and the card
/// sent as the bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WebhookTarget {
    /// Channel that owns the webhook (for threads the parent: text / announcement / forum).
    pub(super) channel_id: ChannelId,
    /// Thread that receives the message (including forum posts).
    pub(super) thread_id: Option<ChannelId>,
}

/// Resolution state of the impersonation webhook, started while the data is fetched.
///
/// The result is carried over to the send phase, so in cold thread/forum channels the target is not
/// resolved through REST twice and warmup does not race with the actual send. With a warm cache
/// (99% of requests) or in channels known to be unauthorized/DMs it is resolved synchronously
/// without a task (`tokio::spawn`); only a cache miss starts one in the background.
pub(super) enum WebhookResolution {
    Ready(WebhookTarget, NamedWebhook),
    Unavailable,
    Pending(tokio::task::JoinHandle<(WebhookTarget, Option<NamedWebhook>)>),
}

impl WebhookTarget {
    /// Determines the target from the channel type and parent channel. A thread with an unknown
    /// parent falls back to the channel itself.
    pub(super) fn new(
        channel_id: ChannelId,
        kind: ChannelType,
        parent_id: Option<ChannelId>,
    ) -> Self {
        match (is_thread_kind(kind), parent_id) {
            (true, Some(parent)) => Self {
                channel_id: parent,
                thread_id: Some(channel_id),
            },
            _ => Self {
                channel_id,
                thread_id: None,
            },
        }
    }
}

/// Resolves the channel's impersonation target from `ctx.cache` only (no network request).
fn cached_webhook_target(ctx: &Context, msg: &Message) -> Option<WebhookTarget> {
    let channel_id = msg.channel_id;
    let guild = ctx.cache.guild(msg.guild_id?)?;
    let (kind, parent_id) = guild
        .channels
        .get(&channel_id)
        .or_else(|| guild.threads.iter().find(|thread| thread.id == channel_id))
        .map(|channel| (channel.kind, channel.parent_id))?;
    Some(WebhookTarget::new(channel_id, kind, parent_id))
}

/// Resolves the impersonation target of the message's channel. The cache usually suffices (channels
/// and parent ids are in it); otherwise the channel is read through REST.
pub(super) async fn webhook_target(ctx: &Context, msg: &Message) -> WebhookTarget {
    if let Some(target) = cached_webhook_target(ctx, msg) {
        return target;
    }
    let channel_id = msg.channel_id;

    match ctx.http.get_channel(channel_id).await {
        Ok(Channel::Guild(channel)) => {
            WebhookTarget::new(channel_id, channel.kind, channel.parent_id)
        }
        Ok(_) => WebhookTarget {
            channel_id,
            thread_id: None,
        },
        Err(err) => {
            warn!(
                "Channel info could not be fetched ({}): {} — trying the impersonation webhook in the channel itself",
                channel_id, err
            );
            WebhookTarget {
                channel_id,
                thread_id: None,
            }
        }
    }
}

/// How long a resolved webhook stays cached.
const WEBHOOK_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long a channel without a usable webhook (no permission/DM) is remembered: avoids a 403 loop,
/// yet retries reasonably soon after the permission is granted.
const WEBHOOK_NEGATIVE_TTL: Duration = Duration::from_secs(15 * 60);

struct WebhookExpiry;

impl moka::Expiry<ChannelId, Option<NamedWebhook>> for WebhookExpiry {
    fn expire_after_create(
        &self,
        _key: &ChannelId,
        value: &Option<NamedWebhook>,
        _created_at: std::time::Instant,
    ) -> Option<Duration> {
        Some(if value.is_some() {
            WEBHOOK_TTL
        } else {
            WEBHOOK_NEGATIVE_TTL
        })
    }

    fn expire_after_update(
        &self,
        key: &ChannelId,
        value: &Option<NamedWebhook>,
        updated_at: std::time::Instant,
        _duration_until_expiry: Option<Duration>,
    ) -> Option<Duration> {
        self.expire_after_create(key, value, updated_at)
    }
}

static CHANNEL_WEBHOOKS: LazyLock<moka::sync::Cache<ChannelId, Option<NamedWebhook>>> =
    LazyLock::new(|| {
        moka::sync::Cache::builder()
            .max_capacity(1024)
            .expire_after(WebhookExpiry)
            .eviction_listener(|_, _, cause| match cause {
                moka::notification::RemovalCause::Expired => {
                    count(Cache::Expired);
                }
                moka::notification::RemovalCause::Size => {
                    count(Cache::Evict);
                }
                _ => {}
            })
            .build()
    });

fn count(event: Cache) {
    crate::telemetry::cache(crate::telemetry::CacheKind::Webhook, event);
}

fn count_hit(entry: Option<&NamedWebhook>) {
    count(if entry.is_some() {
        Cache::Hit
    } else {
        Cache::NegativeHit
    });
}

/// Returns the impersonation webhook: from the cache, else the bot's own existing webhook, else a
/// new one. `refresh` forces a cache refresh (for a stale token).
///
/// `channel_id` is the channel that **owns** the webhook ([`WebhookTarget::channel_id`]): the
/// parent for threads, where webhooks cannot be created.
pub(super) async fn channel_webhook(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    channel_id: ChannelId,
    refresh: bool,
) -> Option<NamedWebhook> {
    if !refresh && let Some(entry) = CHANNEL_WEBHOOKS.get(&channel_id) {
        count_hit(entry.as_ref());
        return entry;
    }
    let _single_flight = coordination::lock(format!("webhook:{channel_id}")).await;
    if !refresh && let Some(entry) = CHANNEL_WEBHOOKS.get(&channel_id) {
        count_hit(entry.as_ref());
        return entry;
    }
    CHANNEL_WEBHOOKS.invalidate(&channel_id);
    count(Cache::Miss);

    let resolve_started = std::time::Instant::now();
    let resolved = resolve_webhook(ctx, client, config, channel_id).await;
    crate::telemetry::record_phase(
        crate::telemetry::Phase::WebhookResolve,
        resolve_started.elapsed(),
    );
    match resolved {
        Ok(webhook) => {
            count(Cache::Put);
            CHANNEL_WEBHOOKS.insert(channel_id, Some(webhook.clone()));
            Some(webhook)
        }
        Err(err) => {
            warn!(
                "Impersonation webhook unavailable ({}): {} — the message will be sent as the bot",
                channel_id, err
            );
            if matches!(err, raw::DiscordError::Rejected(_)) {
                count(Cache::Put);
                CHANNEL_WEBHOOKS.insert(channel_id, None);
            }
            None
        }
    }
}

async fn resolve_webhook(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    channel_id: ChannelId,
) -> Result<NamedWebhook, raw::DiscordError> {
    let hooks = raw::list_channel_webhooks(client, &config.discord_token, channel_id).await?;
    let bot_id = ctx.cache.current_user().id.get();

    // Only incoming webhooks created by this bot that have a token are reused.
    let existing = hooks.iter().find(|hook| {
        hook.get("type").and_then(serde_json::Value::as_u64) == Some(1)
            && hook
                .get("user")
                .and_then(|user| user.get("id"))
                .and_then(|id| id.as_str())
                == Some(bot_id.to_string().as_str())
    });

    let created;
    let value = if let Some(hook) = existing {
        hook
    } else {
        created =
            raw::create_channel_webhook(client, &config.discord_token, channel_id, WEBHOOK_NAME)
                .await?;
        &created
    };

    match raw::webhook_credentials(value) {
        Some((id, token)) => Ok(NamedWebhook { id, token }),
        None => Err(raw::DiscordError::Unavailable),
    }
}

/// Sends a raw body through the webhook; if the token is stale, refreshes it and tries once more.
///
/// If the message's channel is a thread or forum post, the webhook is resolved in the **parent
/// channel** and the message is sent there with `thread_id` (see [`webhook_target`]).
pub(super) async fn send_via_webhook(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    msg: &Message,
    payload: &serde_json::Value,
    files: &[serenity::all::CreateAttachment],
    webhook: WebhookPlan<'_>,
) -> Result<MessageId, raw::DiscordError> {
    let WebhookPlan { warmup, wait, .. } = webhook;
    let _webhook_send = crate::telemetry::PhaseTimer::new(crate::telemetry::Phase::WebhookSend);
    let mut last_error = raw::DiscordError::Unavailable;
    let (target, mut warmed) = match warmup {
        Some(WebhookResolution::Ready(target, webhook)) => (target, Some(webhook)),
        Some(WebhookResolution::Unavailable) => return Err(raw::DiscordError::Unavailable),
        Some(WebhookResolution::Pending(handle)) => {
            let wait_started = std::time::Instant::now();
            let result = tokio::time::timeout(wait, handle).await;
            crate::telemetry::record_phase(
                crate::telemetry::Phase::WebhookWait,
                wait_started.elapsed(),
            );
            match result {
                Ok(Ok((target, Some(webhook)))) => (target, Some(webhook)),
                Ok(Ok((_, None))) => return Err(raw::DiscordError::Unavailable),
                Ok(Err(err)) => {
                    warn!(
                        "Webhook warmup task failed: {err}; it will be resolved again when sending"
                    );
                    let target = webhook_target(ctx, msg).await;
                    let webhook =
                        channel_webhook(ctx, client, config, target.channel_id, false).await;
                    (target, webhook)
                }
                Err(_) => {
                    // The data is ready but the webhook is still being resolved: send as the bot
                    // instead of holding the card. The warmup task goes on in the background and
                    // caches its result for the next card.
                    info!(
                        "Impersonation webhook not ready within {} ms; the card will be sent as the bot ({})",
                        wait.as_millis(),
                        msg.id
                    );
                    return Err(raw::DiscordError::Unavailable);
                }
            }
        }
        None => {
            let target = webhook_target(ctx, msg).await;
            let webhook = channel_webhook(ctx, client, config, target.channel_id, false).await;
            (target, webhook)
        }
    };

    for attempt in 0..2 {
        let webhook = if attempt == 0 {
            // If warmup failed (e.g. a temporary network error), resolve once more at send time;
            // with a persistent negative cache entry that is only a cheap cache hit.
            match warmed.take() {
                Some(webhook) => Some(webhook),
                None => channel_webhook(ctx, client, config, target.channel_id, false).await,
            }
        } else {
            channel_webhook(ctx, client, config, target.channel_id, true).await
        };
        let Some(webhook) = webhook else {
            return Err(last_error);
        };

        match raw::execute_webhook(
            client,
            webhook.id,
            &webhook.token,
            target.thread_id,
            payload,
            files,
        )
        .await
        {
            Ok(Some(message_id)) => return Ok(message_id),
            Ok(None) => return Err(raw::DiscordError::Ambiguous),
            Err(err) if err.expired_webhook() => last_error = err,
            Err(err) => return Err(err),
        }
    }

    // Both attempts failed: drop the cache entry so the next message resolves it again.
    CHANNEL_WEBHOOKS.invalidate(&target.channel_id);
    Err(last_error)
}

/// Reads from the cache whether the bot has `MANAGE_WEBHOOKS` in the channel. `None` if the server,
/// channel or bot member is not cached (the REST path is used).
fn cached_can_manage_webhooks(
    ctx: &Context,
    guild_id: serenity::all::GuildId,
    channel_id: ChannelId,
) -> Option<bool> {
    let bot_id = ctx.cache.current_user().id;
    let guild = ctx.cache.guild(guild_id)?;
    let member = guild.members.get(&bot_id)?;
    let channel = guild.channels.get(&channel_id)?;
    let perms = guild.user_permissions_in(channel, member);
    Some(
        perms.contains(serenity::all::Permissions::MANAGE_WEBHOOKS)
            || perms.contains(serenity::all::Permissions::ADMINISTRATOR),
    )
}

/// Resolves the impersonation webhook ahead of time, **in parallel with fetching** (and caches it).
///
/// In a cold channel this takes 1-2 REST calls (list + create if needed); resolving early keeps
/// them off the critical path. A failure is cached ([`channel_webhook`]), so sending falls back to
/// a bot message in one step.
pub(super) fn spawn_webhook_warmup(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    msg: &Message,
) -> WebhookResolution {
    let Some(guild_id) = msg.guild_id else {
        return WebhookResolution::Unavailable;
    };
    // Hot path: with target and webhook cached, return in 0 ms without a task or cloning.
    if let Some(target) = cached_webhook_target(ctx, msg) {
        if let Some(entry) = CHANNEL_WEBHOOKS.get(&target.channel_id) {
            count_hit(entry.as_ref());
            return entry.map_or(WebhookResolution::Unavailable, |webhook| {
                WebhookResolution::Ready(target, webhook)
            });
        }
        if cached_can_manage_webhooks(ctx, guild_id, target.channel_id) == Some(false) {
            return WebhookResolution::Unavailable;
        }
    }

    let ctx = ctx.clone();
    let client = client.clone();
    let config = config.clone();
    let msg = msg.clone();
    WebhookResolution::Pending(tokio::spawn(async move {
        let target = webhook_target(&ctx, &msg).await;
        if cached_can_manage_webhooks(&ctx, guild_id, target.channel_id) == Some(false) {
            return (target, None);
        }
        let webhook = channel_webhook(&ctx, &client, &config, target.channel_id, false).await;
        (target, webhook)
    }))
}

pub(super) struct WebhookPlan<'a> {
    pub(super) identity: Option<&'a Impersonation>,
    pub(super) warmup: Option<WebhookResolution>,
    pub(super) wait: Duration,
}
