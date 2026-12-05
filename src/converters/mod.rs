pub mod builtin;
pub mod parser;
pub mod tracking;

use serenity::all::{
    ChannelId, Context, GuildId, Member, Message, MessageId, MessageReference, User,
};
use std::sync::LazyLock;
use std::sync::OnceLock;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::{self, Sender, error::TrySendError};
use tracing::{error, warn};

use crate::config::Config;
use crate::settings::GuildSettings;

/// Tek tüketicili dönüşüm kuyruğu, Discord olayları başına sınırsız görev birikmesini önler.
/// Kuyruk dolduğunda yeni bağlantı sessizce bekletilmez; özgün mesaj korunarak açıkça reddedilir.
pub const CONVERSION_QUEUE_CAPACITY: usize = 32;

/// Aynı anda yürüyen dönüşüm sayısı. Tek bir yavaş iş (Reddit videosu, 30 sn zaman aşımı)
/// diğer sunucuların kartlarını bekletmesin diye işler paralel yürür; sınır, native akışın
/// kendi kapasitesinin (`builtin::handle`, 16) altında tutulur.
const CONVERSION_WORKERS: usize = 8;

struct ConversionJob {
    ctx: Context,
    msg: Message,
    client: reqwest::Client,
    config: Config,
    settings: GuildSettings,
    parsed: parser::ParsedPost,
    /// Kuyruğa giriş anı; işçi aldığında bekleme süresi metriklenir.
    enqueued_at: std::time::Instant,
    /// Kaynak mesaj iş bitene kadar "dönüşümde" sayılır.
    _in_flight: InFlight,
}

static CONVERSION_QUEUE: OnceLock<Sender<ConversionJob>> = OnceLock::new();

/// Kuyruğa girip kartı henüz kaydedilmemiş kaynak mesajlar. Kart kaydı `finish()` içinde
/// yazıldığı için bu sürede gelen düzenleme kartı bulamaz ve ikinci kart üretirdi
/// (bkz. [`tracking::source_edited`]). En fazla kuyruk + işçi kadar kimlik tutar.
static IN_FLIGHT: LazyLock<std::sync::Mutex<std::collections::HashSet<MessageId>>> =
    LazyLock::new(Default::default);

/// Kimliği iş bitene (ya da görev paniklenene) kadar [`IN_FLIGHT`]'ta tutar.
struct InFlight(MessageId);

impl InFlight {
    fn new(id: MessageId) -> Self {
        in_flight().insert(id);
        Self(id)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        in_flight().remove(&self.0);
    }
}

fn in_flight() -> std::sync::MutexGuard<'static, std::collections::HashSet<MessageId>> {
    IN_FLIGHT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Bu kaynak mesajın dönüşümü hâlâ sürüyor mu?
pub(crate) fn converting(id: MessageId) -> bool {
    in_flight().contains(&id)
}

fn conversion_sender() -> &'static Sender<ConversionJob> {
    CONVERSION_QUEUE.get_or_init(|| {
        let (sender, mut receiver) = mpsc::channel::<ConversionJob>(CONVERSION_QUEUE_CAPACITY);
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(CONVERSION_WORKERS));
        tokio::spawn(async move {
            loop {
                // Kuyruktan yalnızca boş yuva varken alınır: bekleyen işler kanal kapasitesini
                // tüketmeye devam eder, böylece backpressure (`try_send` → Full) korunur.
                let Ok(permit) = slots.clone().acquire_owned().await else {
                    break;
                };
                let Some(job) = receiver.recv().await else {
                    break;
                };
                crate::telemetry::CONVERSION_QUEUE_DEPTH
                    .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                crate::telemetry::record_phase(
                    crate::telemetry::Phase::QueueWait,
                    job.enqueued_at.elapsed(),
                );
                // Her iş kendi görevinde yürür: bir işteki panik yalnızca o kartı düşürür,
                // kuyruk tüketicisini öldürmez.
                tokio::spawn(async move {
                    let _permit = permit;
                    process_message(
                        &job.ctx,
                        &job.msg,
                        &job.client,
                        &job.config,
                        &job.settings,
                        &job.parsed,
                        None,
                    )
                    .await;
                    crate::telemetry::CONVERSION_QUEUE_COMPLETED
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                });
            }
        });
        sender
    })
}

fn module_enabled(settings: &GuildSettings, platform: parser::Platform) -> bool {
    match platform {
        parser::Platform::Twitter => settings.modules.twitter,
        parser::Platform::TikTok => settings.modules.tiktok,
        parser::Platform::Instagram => settings.modules.instagram,
        parser::Platform::Reddit => settings.modules.reddit,
        parser::Platform::Bluesky => settings.modules.bluesky,
        parser::Platform::Spotify => settings.modules.spotify,
        parser::Platform::Twitch => settings.modules.twitch,
        parser::Platform::Xbox => settings.modules.xbox,
        parser::Platform::Pixiv => settings.modules.pixiv,
        parser::Platform::Tumblr => settings.modules.tumblr,
        parser::Platform::Facebook => settings.modules.facebook,
        parser::Platform::YouTube => settings.modules.youtube,
        parser::Platform::Letterboxd => settings.modules.letterboxd,
        parser::Platform::Miniflux => settings.modules.miniflux,
        parser::Platform::Amazon => settings.modules.amazon,
        parser::Platform::Trendyol => settings.modules.trendyol,
        parser::Platform::Hepsiburada => settings.modules.hepsiburada,
    }
}

/// Kullanıcının mesajındaki desteklenen sosyal medya linkini kuyruğa alır.
///
/// Kuyruk doluysa `false` döner. Bu, ölçülebilir backpressure davranışıdır: özgün mesaj
/// korunur ve çağıran taraf AI akışına devam edebilir. Link/module/rol kontrolleri kuyruğa
/// girmeden önce yapılır; böylece yetkisiz işler kapasite tüketmez.
pub async fn enqueue_message(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
) -> bool {
    let Some(job) = prepare_job(ctx, msg, client, config, settings).await else {
        return true;
    };

    crate::telemetry::CONVERSION_QUEUE_DEPTH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match conversion_sender().try_send(job) {
        Ok(()) => {
            crate::telemetry::CONVERSION_QUEUE_ENQUEUED
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            true
        }
        Err(TrySendError::Full(_job)) => {
            crate::telemetry::CONVERSION_QUEUE_DEPTH
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            crate::telemetry::CONVERSION_QUEUE_SATURATED
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::telemetry::OVERLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            warn!(
                capacity = CONVERSION_QUEUE_CAPACITY,
                "Conversion queue capacity reached; original message preserved"
            );
            false
        }
        Err(TrySendError::Closed(_job)) => {
            crate::telemetry::CONVERSION_QUEUE_DEPTH
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            crate::telemetry::CONVERSION_QUEUE_SATURATED
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::telemetry::OVERLOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            error!("Conversion queue worker stopped; original message preserved");
            false
        }
    }
}

/// `/dönüştür` gibi etkileşimlerin **eşzamanlı** dönüşüm sayısı.
///
/// Etkileşim yanıtı kullanıcıyı beklettiği için otomatik mesaj kuyruğundan ayrı, küçük bir
/// kapasiteyle sınırlanır: yoğunlukta komut anında "meşgul" yanıtı alır, kuyruktaki
/// konuşmaların kartları gecikmez.
const INTERACTION_WORKERS: usize = 4;
pub(crate) static INTERACTION_SLOTS: LazyLock<Semaphore> =
    LazyLock::new(|| Semaphore::new(INTERACTION_WORKERS));

/// Etkileşimden (slash/mesaj komutu) yapılan dönüşümün sonucu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    /// Mesajda/argümanda desteklenen bir bağlantı yok.
    Unsupported,
    /// Rol filtresi kullanıcıya bu dönüşümü izin vermiyor.
    RoleDenied,
    /// Eşzamanlı etkileşim dönüşüm kapasitesi dolu.
    Busy,
    /// Bağlantı çözümlenemedi veya kart gönderilemedi.
    Failed,
}

impl ConvertError {
    /// Discord'a gösterilecek kısa, sır içermeyen açıklama.
    pub fn message(self) -> &'static str {
        match self {
            Self::Unsupported => {
                "Desteklenen bir bağlantı bulunamadı. Örnek: `/dönüştür link:https://x.com/kullanici/status/123`"
            }
            Self::RoleDenied => "Sunucunun rol filtresi bu dönüştürmeye izin vermiyor.",
            Self::Busy => "Dönüşüm kapasitesi şu an dolu; birkaç saniye sonra tekrar dene.",
            Self::Failed => {
                "Bağlantı dönüştürülemedi (gönderi silinmiş veya kaynağa erişilemiyor olabilir)."
            }
        }
    }
}

/// Etkileşim dönüşümünün ayar kopyası.
///
/// - Kaynak mesaj/taklit yok: `impersonate_user` kapatılır.
/// - X çevirisi komut için **varsayılan olarak açıktır**: WebUI'daki `auto_translate`
///   anahtarı kapalı olsa bile `/dönüştür` Türkçe/İngilizce olmayan tweetleri hedef dile çevirir.
///   Hedef dil ayarı korunur (varsayılan `tr`).
fn interaction_settings(settings: &GuildSettings) -> GuildSettings {
    let mut settings = settings.clone();
    settings.engine.impersonate_user = false;
    settings.engine.auto_translate = true;
    settings
}

/// Etkileşimden gelen bağlantıyı **bekleyerek** dönüştürür.
///
/// Otomatik mesaj akışından farkları:
/// - **Platform modülü açık/kapalı ayarına bakmaz:** komut kullanıcı tarafından açıkça
///   çağrıldığı için, WebUI'da o platform kapalı olsa bile dönüştürür. Rol filtresi ve
///   kanal/thread motor ayarları yine uygulanır.
/// - **X çevirisi varsayılan olarak açıktır:** WebUI'daki `auto_translate` kapalı olsa bile
///   tweetler hedef dile çevrilir; hedef dil ayarı (`translation_target`) korunur.
/// - Kullanıcının yazdığı bir mesaj yoktur: silinecek kaynak ve taklit edilecek gönderen
///   bulunmaz, bu yüzden `delete_original` ve `impersonate_user` bu iş için kapatılır.
/// - Sonuç çağırana döner; slash komutu yanıtı bu sonuca göre güncellenir.
///
/// `actor` **komutu kullanan** kullanıcıdır: rol filtresinden o geçer, kartın "Gönderen"
/// etiketinde o görünür ve kartı silme yetkisi ona kaydedilir (mesaj komutunda da hedef
/// mesajın yazarı değil).
#[allow(clippy::too_many_arguments)]
pub async fn convert_now(
    ctx: &Context,
    content: &str,
    actor: &User,
    actor_member: Option<&Member>,
    guild_id: Option<GuildId>,
    channel_id: ChannelId,
    // Mesaj komutunda kartın yanıt olarak bağlanacağı hedef mesaj.
    reply_to: Option<MessageId>,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
    delivery: Option<&builtin::InteractionDelivery>,
) -> Result<(parser::Platform, bool), ConvertError> {
    let Some(parsed) = parser::parse_message(content) else {
        return Err(ConvertError::Unsupported);
    };

    // Komut açıkça çağrıldığı için platform modülünün WebUI'da kapalı olması engel değildir.
    // Rol filtresi yine uygulanır: modül anahtarı kartın/rol filtresinin platformunu belirler.
    let module_key = builtin::platform_key(parsed.platform);

    let role_filter = settings.get_role_filter(module_key);
    if !crate::policy::allows(
        ctx,
        guild_id,
        actor.id,
        actor_member.map(|member| member.roles.as_slice()),
        role_filter,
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
    msg.content = content.to_string();
    if let Some(target_id) = reply_to {
        let mut reference = MessageReference::new(Default::default(), channel_id)
            .message_id(target_id)
            .fail_if_not_exists(false);
        if let Some(guild_id) = guild_id {
            reference = reference.guild_id(guild_id);
        }
        msg.message_reference = Some(reference);
    }

    // Kaynak mesaj yok: ne silinecek bir kullanıcı mesajı ne de taklit edilecek bir gönderen var.
    // X çevirisi etkileşim dönüşümünde varsayılan olarak açıktır (bkz. `interaction_settings`).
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
    // `bool`: kart etkileşim yanıtının kendisi (onay mesajıyla üzerine yazılmamalı).
    delivered
        .map(|in_interaction| (parsed.platform, in_interaction))
        .ok_or(ConvertError::Failed)
}

/// Etkileşim için üretilen yapay mesajın kimliği.
///
/// Gerçek bir Discord mesajına işaret etmez; yalnızca `Message` tipinin zorunlu alanını
/// doldurur. Bu işte silme ve taklit kapalıdır, dolayısıyla kimlik hiçbir REST çağrısında
/// kullanılmaz. Yine de sıfır olmayan, tarihçe olarak tutarlı bir snowflake üretilir.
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
    let parsed = match parser::parse_message(&msg.content) {
        Some(p) => p,
        None => return None, // Desteklenen bir bağlantı bulunamadı
    };

    // 1. Modül Etkinlik Kontrolü
    if !module_enabled(settings, parsed.platform) {
        return None;
    }

    // 2. Modüle Özel Rol Tabanlı Allowlist / Blacklist Filtresi
    let role_filter = settings.get_role_filter(builtin::platform_key(parsed.platform));
    if !crate::policy::allows(
        ctx,
        msg.guild_id,
        msg.author.id,
        msg.member.as_ref().map(|m| m.roles.as_slice()),
        role_filter,
    )
    .await
    {
        return None;
    }

    Some(ConversionJob {
        ctx: ctx.clone(),
        msg: msg.clone(),
        client: client.clone(),
        config: config.clone(),
        settings: settings.clone(),
        parsed,
        enqueued_at: std::time::Instant::now(),
        _in_flight: InFlight::new(msg.id),
    })
}

/// Dönüşümü uçtan uca yürütür. Kart gerçekten gönderildiyse `true` döner; kaynak
/// çözümlenemediğinde, kapasite dolduğunda veya Discord gönderimi reddettiğinde `None`;
/// gönderildiyse kartın etkileşim yanıtı olup olmadığı.
/// Bütün platformlar native karttır: başarısız dönüşümde özgün mesaj olduğu gibi kalır.
async fn process_message(
    ctx: &Context,
    msg: &Message,
    client: &reqwest::Client,
    config: &Config,
    settings: &GuildSettings,
    parsed: &parser::ParsedPost,
    delivery: Option<&builtin::InteractionDelivery>,
) -> Option<bool> {
    match builtin::handle(ctx, msg, client, parsed, config, &settings.engine, delivery).await {
        builtin::HandleResult::Sent { in_interaction } => Some(in_interaction),
        builtin::HandleResult::Busy | builtin::HandleResult::Ambiguous => None,
        builtin::HandleResult::Failed => {
            warn!(
                "Native kart üretilemedi, dönüştürme atlandı: {}",
                parsed.original_url
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_stays_in_flight_until_its_job_is_dropped() {
        let id = MessageId::new(424_242);
        assert!(!converting(id));
        let guard = InFlight::new(id);
        assert!(converting(id), "kuyruktaki iş düzenlemeyi bekletmeli");
        drop(guard);
        assert!(
            !converting(id),
            "iş bitince (ya da kuyruk reddedince) kimlik bırakılmalı"
        );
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
    fn interaction_settings_force_translation_and_disable_impersonation() {
        let mut settings = GuildSettings::default();
        settings.engine.auto_translate = false;
        settings.engine.impersonate_user = true;
        settings.engine.translation_target = "de".to_string();

        let resolved = interaction_settings(&settings);

        assert!(
            resolved.engine.auto_translate,
            "etkileşim dönüşümü X çevirisini varsayılan olarak açmalı"
        );
        assert!(
            !resolved.engine.impersonate_user,
            "etkileşim dönüşümünde taklit kapalı olmalı"
        );
        assert!(
            !resolved.engine.translate_english,
            "etkileşim dönüşümü İngilizce gönderileri çevirmemeli"
        );
        assert_eq!(
            resolved.engine.translation_target, "de",
            "hedef dil ayarı korunmalı"
        );
    }
}
