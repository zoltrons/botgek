//! Taklit webhook'u: hedef kanalı çözer, botun webhook'unu bulur ya da oluşturur, önbellekte tutar
//! ve kartı onunla gönderir.

use std::sync::LazyLock;
use std::time::Duration;

use serenity::all::{Channel, ChannelId, ChannelType, Context, Message, MessageId, WebhookId};
use tracing::{info, warn};

use super::{Impersonation, coordination, is_thread_kind, raw};
use crate::config::Config;
use crate::telemetry::Cache;

/// Taklit için kullanılan webhook adı (kanalda tek bir tane tutulup yeniden kullanılır).
const WEBHOOK_NAME: &str = "Botgek Native Embed";

/// Kanaldaki taklit webhook'u (kimlik + token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NamedWebhook {
    pub(super) id: WebhookId,
    pub(super) token: String,
}

/// Taklit webhook'unun hedefi.
///
/// Alt başlıklarda (`thread`, forum gönderileri) webhook **üst kanalda** tutulur: Discord bu
/// kanallarda webhook oluşturmayı desteklemez, bu yüzden webhook üst kanalda aranır/oluşturulur
/// ve mesaj `thread_id` ile alt başlığa gönderilir. Aksi hâlde taklit gönderimi reddedilir ve
/// kart bot adına gönderiliyordu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WebhookTarget {
    /// Webhook'un sahibi olan kanal (alt başlıklarda üst kanal: metin / duyuru / forum).
    pub(super) channel_id: ChannelId,
    /// Mesajın gönderileceği alt başlık (forum gönderisi dâhil).
    pub(super) thread_id: Option<ChannelId>,
}

/// Veri çekilirken başlatılan webhook çözümlemesinin sonucu.
///
/// Sonuç gönderim aşamasına taşınır; böylece soğuk thread/forum kanallarında hedef kanal
/// ikinci kez REST'ten çözülmez ve warmup ile gerçek gönderim arasında yarış oluşmaz.
/// Taklit webhook'unun gönderim öncesi çözüm durumu.
///
/// Sıcak önbellekte (99% istek) ya da kesin yetkisiz/DM kanallarda görev (`tokio::spawn`)
/// açılmadan eşzamanlı çözülür; yalnızca önbellek ıskasında arka plan görevi başlar.
pub(super) enum WebhookResolution {
    Ready(WebhookTarget, NamedWebhook),
    Unavailable,
    Pending(tokio::task::JoinHandle<(WebhookTarget, Option<NamedWebhook>)>),
}

impl WebhookTarget {
    /// Kanal türü ve üst kanalına göre hedefi belirler.
    ///
    /// Üst kanalı bilinmeyen bir alt başlıkta eski davranışa düşülür (kanalın kendisi denenir).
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

/// Kanalın taklit hedefini yalnızca `ctx.cache`'ten (ağ isteği atmadan) çözer.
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

/// Mesajın bulunduğu kanalın taklit hedefini çözer.
///
/// Önbellek çoğu durumda yeterli (kanallar ve üst kanal kimlikleri önbellekte durur); soğuk
/// önbellekte kanal REST'ten okunur.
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
                "Kanal bilgisi alınamadı ({}): {} — taklit webhook'u kanalın kendisinde denenecek",
                channel_id, err
            );
            WebhookTarget {
                channel_id,
                thread_id: None,
            }
        }
    }
}

/// Çözülmüş webhook'un önbellekte kalma süresi.
const WEBHOOK_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Webhook kullanılamayan kanal (yetki yok/DM) kaydının süresi: 403 döngüsünü önler,
/// izin verilince makul sürede yeniden denenir.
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

/// Taklit webhook'unu döner: önbellekte yoksa botun kendi webhook'unu arar,
/// hiç yoksa oluşturur. `refresh` önbelleği zorla yeniler (eskimiş token için).
///
/// `channel_id` webhook'un **sahibi** olan kanaldır ([`WebhookTarget::channel_id`]): alt
/// başlıklarda webhook oluşturulamadığı için orada üst kanal verilir.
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
                "Taklit webhook'u kullanılamıyor ({}): {} — mesaj bot adına gönderilecek",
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

    // Yalnızca bu botun oluşturduğu, token'ı olan gelen (incoming) webhook'lar yeniden kullanılır.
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

/// Webhook üzerinden ham gövde gönderir; token eskimişse bir kez yenileyip tekrar dener.
///
/// Mesajın bulunduğu kanal bir alt başlık veya forum gönderisiyse webhook **üst kanalda**
/// çözümlenir ve gönderim `thread_id` ile o alt başlığa yapılır (bkz. [`webhook_target`]).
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
                        "Webhook warmup görevi başarısız oldu: {err}; gönderim sırasında yeniden çözümlenecek"
                    );
                    let target = webhook_target(ctx, msg).await;
                    let webhook =
                        channel_webhook(ctx, client, config, target.channel_id, false).await;
                    (target, webhook)
                }
                Err(_) => {
                    // Veri hazır ama webhook hâlâ çözümleniyor: kartı bekletmek yerine bot adına
                    // gönder. Warmup görevi arka planda sürer ve sonucu önbelleğe yazar, böylece
                    // sonraki kart yeniden çözümleme maliyeti ödemez.
                    info!(
                        "Taklit webhook'u {} ms içinde hazır olmadı; kart bot adına gönderilecek ({})",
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
            // Warmup başarısızsa (ör. geçici ağ hatası) mevcut davranışı koru ve gönderim
            // anında bir kez daha çözümle; kalıcı negatif önbellek varsa bu yalnızca ucuz bir
            // cache hit olur.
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

    // İki denemede de başarısız: önbelleği bırak, sonraki mesajda yeniden çözümlenir.
    CHANNEL_WEBHOOKS.invalidate(&target.channel_id);
    Err(last_error)
}

/// Botun ilgili kanalda `MANAGE_WEBHOOKS` iznine sahip olup olmadığını önbellekten okur.
/// Sunucu, kanal veya bot üyesi önbellekte yoksa `None` döner (REST yolu çalışır).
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

/// Taklit webhook'unu **veri çekmeyle paralel** önceden çözer (önbelleğe yazar).
///
/// Soğuk kanalda webhook çözümlemesi 1-2 REST çağrısıdır (listele + gerekirse oluştur) ve
/// eskiden gönderim anında bekleniyordu; artık dönüşümün kritik yolundan çıkar: kart
/// gönderilirken webhook hazır olur. Başarısızlık önbelleğe yazılır ([`channel_webhook`]),
/// bu yüzden gönderim yine tek denemede bot mesajına düşer.
pub(super) fn spawn_webhook_warmup(
    ctx: &Context,
    client: &reqwest::Client,
    config: &Config,
    msg: &Message,
) -> WebhookResolution {
    let Some(guild_id) = msg.guild_id else {
        return WebhookResolution::Unavailable;
    };
    // Sıcak yol: hedef ve webhook önbellekteyse görev açmadan, klonlamadan 0 ms'de dön.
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
