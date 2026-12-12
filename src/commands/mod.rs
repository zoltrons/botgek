//! Slash komutları ve mesaj (sağ tık) komutu.
//!
//! Discord, slash komutu etkileşiminde **yanıtlanan mesajı göndermez**: slash komutu
//! `message_reference` taşımaz (yalnızca mesaj komutları hedef mesajı `resolved.messages`
//! içinde iletir). Bu yüzden "bir mesaja yanıt verip `/dönüştür` yazma" akışı Discord API'sinde
//! doğrudan desteklenmez; onun yerine aynı dönüşümü iki yerden sunuyoruz:
//!
//! - `/dönüştür <bağlantı>`: bağlantıyı doğrudan komut argümanı olarak alır (`link` seçeneği
//!   zorunludur, bu yüzden `link:` yazmadan yapıştırmak yeter).
//! - **Mesaja sağ tık → Apps → Dönüştür**: hedef mesajın metnindeki bağlantıyı dönüştürür.
//!
//! Her iki akış da aynı dönüşüm motorunu ve rol filtrelerini kullanır; WebUI'daki platform
//! modülü açık/kapalı ayarından bağımsızdır (komut açıkça çağrıldığında her zaman dönüştürür).
//! X çevirisi komutta varsayılan olarak açıktır; hedef dil WebUI ayarından gelir.
//!
//! Eğlence komutları (`/uyum`, `/düello`, `/sayı-tahmini`, `/8top`) [`fun`] modülündedir.
//! X videosunu GIF'e çeviren `/gif-yap` [`gif`] modülündedir.
//! Letterboxd takibi (`/letterboxd`) [`letterboxd`] modülündedir.
//! Steam araması (`/steam`) [`steam`] modülündedir.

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
use crate::converters::{self, ConvertError};
use crate::settings::AppSettings;

/// Sohbet girdisi komutunun adı. Discord komut adları küçük harf olmalıdır.
pub const CONVERT_COMMAND: &str = "dönüştür";
/// Mesaja sağ tıklandığında görünen komutun adı.
pub const CONVERT_MESSAGE_COMMAND: &str = "Dönüştür";
/// Bağlantıyı taşıyan sohbet komutu seçeneği.
pub const LINK_OPTION: &str = "link";
/// X verisinin kaynağını seçen sohbet komutu seçeneği (varsayılan FxTwitter).
pub const SOURCE_OPTION: &str = "kaynak";
/// [`SOURCE_OPTION`] değeri: yedek X kaynağı (vxTwitter).
const SOURCE_VX: &str = "vx";

/// Bot sahibinin karta sağ tıklayıp kartı yeniden ürettiği mesaj komutu.
pub const REFRESH_COMMAND: &str = "Yenile";

/// Kartı paylaşan kişinin ya da moderatörün karta sağ tıklayıp kartı sildiği mesaj komutu.
pub const DELETE_COMMAND: &str = "Sil";

/// Komut yokken gösterilen kısa kullanım metni.
pub const USAGE: &str = "Bir bağlantı ver: `/dönüştür https://x.com/kullanici/status/123`\n\
Bir mesajı dönüştürmek için: sağ tık → **Apps → Dönüştür**. \
(Discord, slash komutlarına yanıtlanan mesajı eklemez; bu yüzden mesaj komutu kullanılır.)\n\
X kartında medya (ör. GIF) bozuksa: `/dönüştür https://... kaynak:vxTwitter (yedek)`.";

static COMMANDS_REGISTERED: AtomicBool = AtomicBool::new(false);

/// Global komutları (DM'ler dâhil her yerde görünür) kaydeder.
///
/// Süreç başına bir kez çalışır: her gateway yeniden bağlanmasında Discord'a aynı komutları
/// yeniden yazmamak için `AtomicBool` ile korunur. Kayıt başarısız olursa bayrak geri alınır.
pub async fn register(http: impl AsRef<Http>, dev_guild: Option<GuildId>) {
    if COMMANDS_REGISTERED.swap(true, Ordering::SeqCst) {
        return;
    }

    // Geçici ağ hataları komutların tüm süreç ömrü boyunca eksik kalmasına yol açmasın:
    // kısa aralıklarla üç kez denenir. Kalıcı hata bayrağı geri alır (sonraki ready tekrar dener).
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
                        "Geliştirme sunucusuna komutlar kaydedildi (DEV_GUILD_ID); anında görünür, \
                         global kayda dokunulmadı"
                    );
                } else {
                    info!(
                        count = commands.len(),
                        "Global komutlar kaydedildi (/{} ve mesaj komutu {}); Discord istemcilerine \
                     yayılması birkaç dakika sürebilir",
                        CONVERT_COMMAND,
                        CONVERT_MESSAGE_COMMAND
                    );
                }
                return;
            }
            Err(err) => {
                warn!(attempt, "Slash komutları kaydedilemedi: {err:?}");
                if attempt < 2 {
                    tokio::time::sleep(std::time::Duration::from_secs(2 * (attempt + 1))).await;
                }
            }
        }
    }

    COMMANDS_REGISTERED.store(false, Ordering::SeqCst);
    error!("Slash komutları Discord'a kaydedilemedi; sonraki bağlantıda yeniden denenecek");
}

/// Discord'a gönderilen komut tanımları.
///
/// `integration_types` **açıkça** `GUILD_INSTALL + USER_INSTALL` olarak gönderilir. Portal'da
/// iki kurulum bağlamı da açık; alanı atlamak Discord API'sinde güvenilir biçimde user install
/// bağlamını eklemiyor ve komut kullanıcı hesabına kurulmuş uygulamada DM'lerde görünmüyordu.
///
/// `contexts` de açıkça gönderilir: `GUILD`, `BOT_DM`, `PRIVATE_CHANNEL`. Alan atlanınca
/// Discord komutu `contexts: null` ile saklıyor ve bu da DM'lerde görünmemesine yol açıyor.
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
                // Zorunlu seçenek, Discord istemcisinde `/dönüştür` yazınca otomatik seçilir:
                // `link:` yazmadan doğrudan bağlantı yapıştırılabilir. İsteğe bağlı olsaydı
                // kullanıcı önce seçeneği elle seçmek zorunda kalırdı.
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
        // Mesaj komutu da DM/grup DM'de sağ tık → Apps menüsünde görünmeli: user install
        // açıkken hedef mesaj `resolved.messages` ile gelir. Yalnızca GUILD yazmak
        // komutu DM'lerdeki sağ tık menüsünden kaldırıyordu.
        everywhere(CreateCommand::new(CONVERT_MESSAGE_COMMAND))
            .kind(CommandType::Message)
            // Discord, USER/MESSAGE komutlarında açıklamayı boş string olarak bekler.
            .description(""),
        // Herkese görünür; kartı paylaşan ya da `OWNER_ID` çalıştırabilir (bkz. `refresh_card`).
        everywhere(CreateCommand::new(REFRESH_COMMAND))
            .kind(CommandType::Message)
            .description(""),
        // Herkese görünür; kartı paylaşan ya da Mesajları Yönet izni olan siler (bkz. `delete_card`).
        everywhere(CreateCommand::new(DELETE_COMMAND))
            .kind(CommandType::Message)
            .description(""),
    ]
}

/// Komutu her kurulum (sunucu + kullanıcı) ve sohbet bağlamında (sunucu, bot DM'i, grup DM)
/// görünür yapar. Alanların neden açıkça gönderildiği [`definitions`] belgesindedir; tüm komut
/// modülleri bu tek tanımı kullanır.
fn everywhere(command: CreateCommand) -> CreateCommand {
    command
        .add_integration_type(InstallationContext::Guild)
        .add_integration_type(InstallationContext::User)
        .add_context(InteractionContext::Guild)
        .add_context(InteractionContext::BotDm)
        .add_context(InteractionContext::PrivateChannel)
}

/// Etkileşim olayını yürütür: kancaları çalıştırır, işleyiciyi ayrı görevde koşturur ve panik
/// olursa kullanıcıya sabit bir hata mesajı gönderir (bkz. [`hooks`]). Komut dışındaki
/// etkileşimler sessizce yok sayılır.
pub async fn handle(
    ctx: Context,
    interaction: Interaction,
    http_client: reqwest::Client,
    config: Config,
    app_settings: Arc<RwLock<AppSettings>>,
) {
    // Otomatik tamamlama her tuşta gelir: kancaya ve loga girmez, hemen yanıtlanır.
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

    // 1. Hedef içerik: sohbet komutunda `link`, mesaj komutunda hedef mesajın metni.
    let Some(source) = source(&command.data) else {
        let content = match command.data.kind {
            CommandType::ChatInput => USAGE,
            _ => ConvertError::Unsupported.message(),
        };
        reply_ephemeral(ctx, command, content).await;
        return;
    };

    convert_for_command(
        ctx,
        command,
        &source.content,
        source.reply_to,
        source.alternative_x_source,
        http_client,
        config,
        app_settings,
    )
    .await;
}

/// Komuttan gelen metni karta dönüştürür ve etkileşimi yanıtlar (`/dönüştür`, mesaj komutu,
/// `/steam`). Etkileşim henüz yanıtlanmamış olmalıdır: önce ertelenir.
#[expect(
    clippy::too_many_arguments,
    reason = "Komutun Discord bağlamı ve dönüşüm girdileri çağırandan ayrı alınır"
)]
pub(crate) async fn convert_for_command(
    ctx: &Context,
    command: &CommandInteraction,
    content: &str,
    reply_to: Option<MessageId>,
    alternative_x_source: bool,
    http_client: &reqwest::Client,
    config: &Config,
    app_settings: &Arc<RwLock<AppSettings>>,
) {
    // 2. Üç saniyelik etkileşim penceresini kaçırmamak için dönüşümden **önce** ertelenir.
    //    Bot kanalda yoksa (DM/grup DM veya botun üye olmadığı sunucuda user install) kart
    //    etkileşim yanıtının kendisi olacağı için yanıt herkese görünür (non-ephemeral)
    //    ertelenir; botun üye olduğu sunucu kanalında kart ayrı mesaj olarak gider.
    let private = !bot_can_post_here(ctx, command);
    let deferred = if private {
        command.defer(&ctx.http).await
    } else {
        command.defer_ephemeral(&ctx.http).await
    };
    if let Err(err) = deferred {
        warn!(interaction = %command.id, "Etkileşim ertelenemedi: {err:?}");
        return;
    }

    // 3. Kanal/thread kapsamlı ayarlar (otomatik mesaj akışıyla aynı çözümleme).
    let parent_id =
        crate::handler::discord_thread_parent(ctx, command.guild_id, command.channel_id).await;
    let mut settings = app_settings.read().await.get_message_settings(
        command.guild_id,
        command.channel_id,
        parent_id,
    );
    settings.engine.x_alternative_source = alternative_x_source;

    // Bot kanal üyesi değilse (DM/grup DM, botsuz sunucuda user install) kart normal kanal
    // mesajı olarak gönderilemez, etkileşim yanıtı düzenlenerek teslim edilir.
    // Sunucu kanalında da verilir: kanal kartı 403 ile reddederse kart yanıt olarak gider.
    let delivery = converters::builtin::InteractionDelivery {
        application_id: command.application_id.get(),
        token: command.token.clone(),
        file_limit: u64::from(command.attachment_size_limit),
        fallback_only: !private,
    };

    // Kart her iki akışta da komutu kullanan kişiyi gönderen gösterir; silme yetkisi de ona
    // kaydedilir (mesaj komutunda hedef mesajın yazarına değil).
    let result = converters::convert_now(
        ctx,
        content,
        &command.user,
        command.member.as_deref(),
        command.guild_id,
        command.channel_id,
        reply_to,
        http_client,
        config,
        &settings,
        Some(&delivery),
    )
    .await;

    // Özel kanalda kart, ertelenen etkileşim yanıtının kendisine yazıldı; ayrıca onay
    // mesajı göndermek kartı ikinci kez göndermek olurdu.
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
        error!(interaction = %command.id, "Etkileşim yanıtı güncellenemedi: {err:?}");
    }
}

/// Bot, komutun çalıştığı kanala normal mesaj gönderebilir mi?
///
/// Yalnızca sunucuya kurulu uygulama (`GUILD_INSTALL`) için sunucu kanalında üyedir. Uygulama
/// kullanıcı hesabına kurulduysa komut herhangi bir sunucuda çalışabilir ama `guild_id` dolu
/// olsa da bot orada yoktur; DM/grup DM'de de kanal üyeliği yoktur.
fn bot_is_in_channel(command: &CommandInteraction) -> bool {
    command.guild_id.is_some()
        && command
            .authorizing_integration_owners
            .0
            .iter()
            .any(|owner| matches!(owner, AuthorizingIntegrationOwner::GuildInstall(Some(_))))
}

/// Kart kanala normal mesaj olarak gidebilir mi? Bot sunucuda olsa da kanalı göremiyor ya da
/// oraya yazamıyorsa kart etkileşim yanıtıyla teslim edilir (Discord `app_permissions`'ı
/// botun o kanaldaki izinleriyle doldurur).
fn bot_can_post_here(ctx: &Context, command: &CommandInteraction) -> bool {
    let kind = command.channel.as_ref().map(|channel| channel.kind);
    // Discord özel alt başlığı yalnız üyesine ya da MANAGE_THREADS sahibine eşitler: önbellekte
    // varsa bot onu görüyordur.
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
        // Özel alt başlığı yalnız üyeler ve MANAGE_THREADS sahipleri görür; üyelik
        // `app_permissions`'ta görünmez, önbellekte de yoksa kart etkileşim yanıtıyla gider.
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

/// Bu etkileşim bizim dönüştürme komutlarımızdan biri mi?
fn is_convert_command(command: &CommandInteraction) -> bool {
    match command.data.kind {
        CommandType::ChatInput => command.data.name == CONVERT_COMMAND,
        CommandType::Message => command.data.name == CONVERT_MESSAGE_COMMAND,
        _ => false,
    }
}

/// Komuttan dönüştürülecek metni ve yanıtlanacak mesajı çıkarır.
struct Source {
    content: String,
    /// Mesaj komutunda hedef mesaj; sohbet komutunda `None`.
    reply_to: Option<MessageId>,
    /// `kaynak:vxTwitter` seçildi: X verisi yedek kaynaktan çekilir.
    alternative_x_source: bool,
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

/// Komut seçeneklerinden bir metin değeri okur (tüm komut modülleri bunu kullanır).
fn string_option<'a>(data: &'a CommandData, name: &str) -> Option<&'a str> {
    data.options.iter().find_map(|option| match &option.value {
        CommandDataOptionValue::String(value) if option.name == name => Some(value.as_str()),
        _ => None,
    })
}

/// Yalnızca komutu kullanan kişiye görünen kısa yanıt.
/// Spotify parça listesi sayfa butonu ve Miniflux "Devamını oku" butonu: mesaj yerinde güncellenir.
///
/// Önce "güncelleme ertelendi" (type 6) yanıtı verilir (embed yeniden çekilirken üç saniyelik
/// pencere kaçmasın), mesaj ham JSON olarak okunur, yalnızca liste + sayfa butonları değiştirilir
/// ve `@original` düzenlenir. Sayfa herkes için değişir; tıklayan kişiye yetki aranmaz.
///
/// Reddit "Devamını oku" kartı değiştirmez: tıklayana görünen yeni bir mesaj (type 5, ephemeral)
/// açılır, o mesajdaki ◀ ▶ butonları yalnızca onu düzenler.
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
        warn!(interaction = %component.id, "kart etkileşimi ertelenemedi: {err:?}");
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
            .map_err(|err| format!("mesaj düzenlenemedi: {err:?}"));
        }
        let message = raw::get_interaction_original(client, application_id, &component.token)
            .await
            .map_err(|err| format!("mesaj okunamadı: {err:?}"))?;
        let mut components = message
            .get("components")
            .cloned()
            .ok_or("mesajda bileşen yok")?;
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
            .map_err(|err| format!("mesaj düzenlenemedi: {err:?}"))
    }
    .await;

    if let Err(err) = result {
        warn!(interaction = %component.id, "kart bileşeni değiştirilemedi: {err}");
        if opening {
            let notice = "Metin açılamadı, biraz sonra tekrar dene.";
            // Ertelenmiş yanıt "düşünüyor…" olarak kalmasın: hata o mesaja yazılır.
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

/// Apps → Yenile: kartı paylaşan kişi ya da bot sahibi, sağ tıkladığı kartı yeniden üretir (bkz. `builtin::regenerate`).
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
    // Sahip her kartı, diğerleri yalnızca kendi paylaştığı kartı yeniler (Sil ile aynı kayıt).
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
    // Yenileme önbelleği atlayıp medyayı yeniden indirir: `/dönüştür` ile aynı yuvaları kullanır.
    let Ok(_slot) = converters::INTERACTION_SLOTS.try_acquire() else {
        reply_ephemeral(ctx, command, converters::ConvertError::Busy.message()).await;
        return;
    };
    let (guild_id, channel_id) = (command.guild_id, command.channel_id);
    if let Err(err) = command.defer_ephemeral(&ctx.http).await {
        warn!(interaction = %command.id, "Etkileşim ertelenemedi: {err:?}");
        return;
    }

    let result = async {
        // `resolved.messages` Components V2 bileşenlerini taşımaz: kart ham JSON olarak okunur.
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
        error!(interaction = %command.id, "Etkileşim yanıtı güncellenemedi: {err:?}");
    }
}

/// Apps → Sil: kartı paylaşan kişi (kalıcı kayıttan) ya da kanalda Mesajları Yönet izni olan
/// üye kartı siler. Kaydı olmayan bot mesajını (AI yanıtı) yalnızca moderatör siler; botun
/// olmayan mesajlara dokunulmaz.
async fn delete_card(ctx: &Context, command: &CommandInteraction) {
    let Some(message_id) = command.data.target_id.map(|id| MessageId::new(id.get())) else {
        return;
    };
    let user_id = command.user.id;
    // Taklit webhook kartlarında mesajın yazarı paylaşan değildir: paylaşan kayıttan okunur.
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
    // Yazar zaten yetkili: üye/izin sorgusu yapılmaz.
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
        warn!(user = %user_id, message = %message_id, "Yetkisiz kart silme denemesi");
        reply_ephemeral(
            ctx,
            command,
            "Bu kartı yalnızca paylaşan kişi ya da Mesajları Yönet izni olan biri silebilir.",
        )
        .await;
        return;
    }

    info!(user = %user_id, author = ?recorded_author, message = %message_id, "Kart silme onaylandı");
    // Silme rate-limit'e takılıp 3 sn yanıt penceresini aşabilir: önce ertelenir.
    if let Err(err) = command.defer_ephemeral(&ctx.http).await {
        warn!(interaction = %command.id, "Etkileşim ertelenemedi: {err:?}");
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
            // Kart artık yok: kaydı da bırakma (veritabanı temiz kalır).
            converters::builtin::forget_author(message_id).await;
            "🗑️ Kart silindi."
        }
        Err(err) => {
            error!(message = %message_id, "Kart silinemedi: {err:?}");
            "❌ Kart silinemedi (bot bu kanalda mı, Mesajları Yönet izni var mı?)."
        }
    };
    if let Err(err) = command
        .edit_response(&ctx.http, EditInteractionResponse::new().content(content))
        .await
    {
        error!(interaction = %command.id, "Etkileşim yanıtı güncellenemedi: {err:?}");
    }
}

async fn reply_ephemeral(ctx: &Context, command: &CommandInteraction, content: &str) {
    let builder = CreateInteractionResponse::Message(
        CreateInteractionResponseMessage::new()
            .content(content)
            .ephemeral(true),
    );
    if let Err(err) = command.create_response(&ctx.http, builder).await {
        error!(interaction = %command.id, "Etkileşim yanıtı gönderilemedi: {err:?}");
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
            "izin bilgisi yoksa eski davranış"
        );
        assert!(can_send(Some(send), text, false));
        assert!(!can_send(Some(Permissions::SEND_MESSAGES), text, false));
        assert!(!can_send(Some(send), thread, false));
        assert!(can_send(Some(thread_send), thread, false));
        assert!(
            !can_send(Some(thread_send), private, false),
            "üyelik bilinmiyor"
        );
        assert!(can_send(
            Some(thread_send | Permissions::MANAGE_THREADS),
            private,
            false
        ));
        assert!(can_send(Some(Permissions::ADMINISTRATOR), private, false));
        assert!(
            can_send(Some(thread_send), private, true),
            "önbellekte: bot üye"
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
        .expect("komut verisi çözümlenmeli");

        let source = source(&data).expect("link seçeneği bulunmalı");
        assert_eq!(source.content, "https://x.com/u/status/1");
        assert!(!source.alternative_x_source, "varsayılan kaynak FxTwitter");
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
        .expect("komut verisi çözümlenmeli");

        assert!(source(&data).expect("link bulunmalı").alternative_x_source);

        let chat = serde_json::to_value(&definitions()[0]).expect("komut JSON'a çevrilmeli");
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
        .expect("komut verisi çözümlenmeli");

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
        .expect("mesaj komutu verisi çözümlenmeli");

        let source = source(&data).expect("hedef mesaj bulunmalı");
        assert_eq!(source.content, "bak https://x.com/u/status/1");
        assert_eq!(source.reply_to, Some(MessageId::new(42)));
    }

    #[test]
    fn command_payloads_match_discord_schema() {
        let definitions = definitions();

        let chat = serde_json::to_value(&definitions[0]).expect("komut JSON'a çevrilmeli");
        assert_eq!(chat["name"], CONVERT_COMMAND);
        assert!(
            chat["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "sohbet komutu açıklama taşımalı"
        );
        assert_eq!(chat["options"][0]["name"], LINK_OPTION);
        assert_eq!(chat["options"][0]["type"], 3);
        assert_eq!(
            chat["options"][0]["required"], true,
            "link zorunlu olmalı: `/dönüştür <bağlantı>` link: yazmadan çalışsın"
        );
        assert_ne!(
            chat["options"][1]["required"], true,
            "kaynak isteğe bağlı kalmalı"
        );

        let message = serde_json::to_value(&definitions[1]).expect("komut JSON'a çevrilmeli");
        assert_eq!(message["name"], CONVERT_MESSAGE_COMMAND);
        assert_eq!(message["type"], 3);
        assert!(
            message["options"].as_array().is_none_or(Vec::is_empty),
            "mesaj komutu seçenek taşımaz: {message}"
        );
    }

    #[test]
    fn slash_command_is_available_in_guild_and_user_dm_contexts() {
        let definitions = definitions();
        let chat = serde_json::to_value(&definitions[0]).expect("komut JSON'a çevrilmeli");

        // contexts alanı atlanırsa Discord `null` saklıyor ve komut DM'lerde görünmüyor.
        assert_eq!(chat["contexts"], serde_json::json!([0, 1, 2]));
        // Kullanıcı hesabına kurulum (user install) açık: USER_INSTALL açıkça gönderilmeli,
        // aksi halde komut kullanıcı bağlamlarında/DM'lerde görünmüyor.
        assert_eq!(chat["integration_types"], serde_json::json!([0, 1]));

        let message = serde_json::to_value(&definitions[1]).expect("komut JSON'a çevrilmeli");
        // Mesaj komutu DM/grup DM'deki sağ tık menüsünde de görünmeli.
        assert_eq!(message["contexts"], serde_json::json!([0, 1, 2]));
        assert_eq!(message["integration_types"], serde_json::json!([0, 1]));
    }

    #[test]
    fn usage_mentions_both_entry_points() {
        assert!(USAGE.contains("/dönüştür"));
        assert!(USAGE.contains("Apps"));
    }
}
