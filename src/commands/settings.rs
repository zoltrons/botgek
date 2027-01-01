//! `/settings` (Turkish clients: `/ayarlar`): the settings screen and the setup steps of a server,
//! drawn with Components V2 in a message only the clicking admin sees.
//!
//! The screen keeps no state in the bot: every control carries its page, scope and action in the
//! `custom_id` (see [`View`]), so it keeps working after a restart. A click checks the permission
//! again, saves the change through `settings::update_guild` and redraws the message.
//!
//! The setup (`wizard`) shows the same pages one after another. It starts from the message sent
//! when the bot joins a server ([`welcome`]) or from the settings screen.

use serde_json::{Value, json};
use serenity::all::{
    ChannelId, ChannelType, CommandInteraction, CommandType, ComponentInteraction,
    ComponentInteractionDataKind, Context, CreateCommand, Guild, GuildChannel, GuildId,
    InstallationContext, InteractionContext, InteractionId, Permissions,
};
use tracing::{error, info, warn};

use crate::config::Config;
use crate::converters::builtin::components::{self, action_button, row, section, separator, text};
use crate::converters::builtin::raw;
use crate::locale::Lang;
use crate::settings::{
    AppSettings, EngineSettings, FilterMode, GuildOverride, GuildSettings, Module, SensitiveMode,
    SharedSettings, TARGET_AUTO, update_guild,
};

pub const CUSTOM_ID_PREFIX: &str = "cfg:";
const SETTINGS_COMMAND: &str = "settings";
/// Who may open the screen and change settings.
const REQUIRED: Permissions = Permissions::ADMINISTRATOR;
const ACCENT: u32 = 0x0058_65F2;
/// Channels people write in: text, voice, announcement, stage, forum, media.
const CHANNEL_TYPES: [u8; 6] = [0, 2, 5, 13, 15, 16];
/// Ephemeral + Components V2.
const FLAGS: u64 = 64 | COMPONENTS_V2;
const COMPONENTS_V2: u64 = 1 << 15;

/// Translation languages offered in the menus, with their own names. Discord allows 25 options and
/// the target menu also has "server language".
const LANGUAGES: [(&str, &str); 24] = [
    ("tr", "Türkçe"),
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("pt", "Português"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("ru", "Русский"),
    ("uk", "Українська"),
    ("ar", "العربية"),
    ("az", "Azərbaycanca"),
    ("fa", "فارسی"),
    ("hi", "हिन्दी"),
    ("id", "Bahasa Indonesia"),
    ("ja", "日本語"),
    ("ko", "한국어"),
    ("zh", "中文"),
    ("el", "Ελληνικά"),
    ("sv", "Svenska"),
    ("ro", "Română"),
    ("vi", "Tiếng Việt"),
    ("th", "ไทย"),
];

pub fn definitions() -> Vec<CreateCommand> {
    vec![
        CreateCommand::new(SETTINGS_COMMAND)
            .name_localized("tr", "ayarlar")
            .description("Botgek settings of this server.")
            .description_localized("tr", "Botgek'in bu sunucudaki ayarları.")
            .default_member_permissions(REQUIRED)
            .add_integration_type(InstallationContext::Guild)
            .add_context(InteractionContext::Guild),
    ]
}

pub fn is_settings_command(command: &CommandInteraction) -> bool {
    command.data.kind == CommandType::ChatInput && command.data.name == SETTINGS_COMMAND
}

// View

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Language,
    Modules,
    Channels,
    Translation,
    Roles,
    Messages,
    /// End of the setup.
    Done,
    /// Confirmation before settings are deleted.
    Reset,
}

const PAGES: [(Page, &str); 9] = [
    (Page::Home, "home"),
    (Page::Language, "language"),
    (Page::Modules, "modules"),
    (Page::Channels, "channels"),
    (Page::Translation, "translation"),
    (Page::Roles, "roles"),
    (Page::Messages, "messages"),
    (Page::Done, "done"),
    (Page::Reset, "reset"),
];

const STEPS: [Page; 6] = [
    Page::Language,
    Page::Modules,
    Page::Channels,
    Page::Translation,
    Page::Roles,
    Page::Messages,
];

/// What the message shows; travels in every `custom_id` as
/// `cfg:<w|s>:<page>:<channel or 0>:<module or *>:<action>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    wizard: bool,
    page: Page,
    /// Channel whose own settings are edited; `None` edits the server.
    channel: Option<ChannelId>,
    /// Module whose role filter is edited; `None` edits all of them.
    module: Option<Module>,
}

impl View {
    const HOME: Self = Self {
        wizard: false,
        page: Page::Home,
        channel: None,
        module: None,
    };
    const SETUP: Self = Self {
        wizard: true,
        page: Page::Language,
        ..Self::HOME
    };

    fn at(self, page: Page) -> Self {
        Self {
            page,
            module: None,
            ..self
        }
    }

    fn id(self, action: &str) -> String {
        let page = PAGES
            .iter()
            .find(|(page, _)| *page == self.page)
            .map_or("home", |(_, key)| key);
        format!(
            "{CUSTOM_ID_PREFIX}{}:{page}:{}:{}:{action}",
            if self.wizard { "w" } else { "s" },
            self.channel.map_or(0, ChannelId::get),
            self.module.map_or_else(|| "*".to_string(), Module::key),
        )
    }

    fn parse(custom_id: &str) -> Option<(Self, &str)> {
        let mut parts = custom_id.strip_prefix(CUSTOM_ID_PREFIX)?.splitn(5, ':');
        let wizard = parts.next()? == "w";
        let key = parts.next()?;
        let page = PAGES.iter().find(|(_, name)| *name == key)?.0;
        let channel = parts.next()?.parse::<u64>().ok()?;
        let module = Module::from_key(parts.next()?);
        let view = Self {
            wizard,
            page,
            channel: (channel > 0).then(|| ChannelId::new(channel)),
            module,
        };
        Some((view, parts.next()?))
    }

    /// Navigation: a click that changes only what is shown. `None` for a click that saves.
    fn navigate(self, action: &str, values: &[String]) -> Option<Self> {
        let first = values.first().map(String::as_str);
        Some(match action {
            "open" | "start" => self,
            "server" => Self::HOME,
            "channel" => Self {
                channel: first.and_then(|id| id.parse().ok()).map(ChannelId::new),
                ..Self::HOME
            },
            "module" => Self {
                module: first.and_then(Module::from_key),
                ..self
            },
            _ => return None,
        })
    }
}

fn scoped(settings: &AppSettings, guild_id: GuildId, channel: Option<ChannelId>) -> GuildSettings {
    match channel {
        Some(channel) => settings.get_message_settings(Some(guild_id), channel, None),
        None => settings.get_guild_settings(Some(guild_id)),
    }
}

/// Modules the server can switch: the AI chat is listed only where the operator allows it.
fn modules_for(ai_allowed: bool) -> impl Iterator<Item = Module> {
    Module::ALL
        .into_iter()
        .filter(move |module| ai_allowed || *module != Module::AiChat)
}

/// Saves the choice of a control into the server record. Returns `false` for an unknown action.
fn apply(
    view: View,
    (action, values): (&str, &[String]),
    guild_id: GuildId,
    current: &AppSettings,
    record: &mut GuildOverride,
) -> bool {
    let chosen = |key: &str| values.iter().any(|value| value == key);
    match action {
        "language" => {
            record.language = [Lang::Tr, Lang::En]
                .into_iter()
                .find(|lang| chosen(lang.code()));
            return true;
        }
        "only" => {
            record.only_channels = values.to_vec();
            return true;
        }
        "reset" => {
            match view.channel {
                Some(channel) => drop(record.channels.remove(&channel.to_string())),
                None => *record = GuildOverride::default(),
            }
            return true;
        }
        _ => {}
    }

    let mut settings = scoped(current, guild_id, view.channel);
    let sections = match view.channel {
        Some(channel) => record.channels.entry(channel.to_string()).or_default(),
        None => &mut record.sections,
    };
    match action {
        "modules" => {
            for module in modules_for(current.ai_allowed(Some(guild_id))) {
                *settings.modules.get_mut(module) = chosen(&module.key());
            }
            sections.modules = Some(settings.modules);
        }
        "mode" | "roles" => {
            for module in Module::ALL {
                if view.module.is_some_and(|only| only != module) {
                    continue;
                }
                let filter = settings.role_filters.get_mut(module);
                if action == "roles" {
                    filter.roles = values.to_vec();
                } else {
                    filter.mode = FILTER_MODES
                        .into_iter()
                        .find(|(_, key)| chosen(key))
                        .map_or(FilterMode::Disabled, |(mode, _)| mode);
                }
            }
            sections.role_filters = Some(settings.role_filters);
        }
        _ => {
            if !apply_engine(&mut settings.engine, action, values) {
                return false;
            }
            sections.engine = Some(settings.engine);
        }
    }
    true
}

fn apply_engine(engine: &mut EngineSettings, action: &str, values: &[String]) -> bool {
    match action {
        "translate" => engine.auto_translate = !engine.auto_translate,
        "target" => {
            engine.translation_target = values
                .first()
                .cloned()
                .unwrap_or_else(|| TARGET_AUTO.to_string());
        }
        "skip" => engine.translation_skip = values.to_vec(),
        "options" => {
            for (key, _, _, field) in OPTIONS {
                *field(engine) = values.iter().any(|value| value == key);
            }
            engine.sensitive_mode = if values.iter().any(|value| value == SENSITIVE_OPTION) {
                SensitiveMode::AllowInNsfw
            } else {
                SensitiveMode::HideAlways
            };
        }
        _ => return false,
    }
    true
}

const FILTER_MODES: [(FilterMode, &str); 3] = [
    (FilterMode::Disabled, "disabled"),
    (FilterMode::Allowlist, "allowlist"),
    (FilterMode::Blacklist, "blacklist"),
];

type OptionField = fn(&mut EngineSettings) -> &mut bool;

/// Switches of the message page: value, Turkish label, English label, field.
const OPTIONS: [(&str, &str, &str, OptionField); 9] = [
    (
        "delete",
        "Orijinal mesajı sil",
        "Delete the original message",
        |engine| &mut engine.delete_original,
    ),
    (
        "impersonate",
        "Kartı paylaşanın adı ve avatarıyla gönder",
        "Send the card with the sharer's name and avatar",
        |engine| &mut engine.impersonate_user,
    ),
    (
        "replies",
        "Yanıt olarak paylaşılan bağlantıda botun adını kullan",
        "Use the bot's name for links posted as a reply",
        |engine| &mut engine.impersonate_skip_replies,
    ),
    (
        "notify",
        "Karta yanıt gelince paylaşanı etiketle",
        "Mention the sharer when someone replies to their card",
        |engine| &mut engine.notify_sharer,
    ),
    (
        "metrics",
        "Beğeni ve görüntülenme sayılarını göster",
        "Show like and view counts",
        |engine| &mut engine.show_metrics,
    ),
    (
        "timestamp",
        "Gönderi tarihini göster",
        "Show the post date",
        |engine| &mut engine.show_timestamp,
    ),
    (
        "quote",
        "Alıntıları göster",
        "Show quoted posts",
        |engine| &mut engine.show_quote,
    ),
    (
        "note",
        "X topluluk notlarını göster",
        "Show X community notes",
        |engine| &mut engine.show_community_note,
    ),
    (
        "bots",
        "Diğer botların bağlantılarını da dönüştür",
        "Also convert links from other bots",
        |engine| &mut engine.respond_to_bots,
    ),
];
const SENSITIVE_OPTION: &str = "sensitive";

// Interactions

pub async fn handle_command(
    ctx: &Context,
    command: &CommandInteraction,
    app_settings: &SharedSettings,
) {
    let lang = Lang::from_locale(&command.locale);
    let member = command.member.as_deref();
    let data = match command.guild_id {
        Some(guild_id) if is_admin(member) => {
            let settings = app_settings.read().await;
            Screen::new(&settings, guild_id, lang, command.app_permissions).message(View::HOME)
        }
        _ => denied(lang),
    };
    respond(ctx, command.id, &command.token, 4, &data).await;
}

pub async fn handle_component(
    ctx: &Context,
    component: &ComponentInteraction,
    app_settings: &SharedSettings,
) {
    let lang = Lang::from_locale(&component.locale);
    let (id, token) = (component.id, component.token.as_str());
    let Some(guild_id) = component
        .guild_id
        .filter(|_| is_admin(component.member.as_ref()))
    else {
        return respond(ctx, id, token, 4, &denied(lang)).await;
    };
    let Some((view, action)) = View::parse(&component.data.custom_id) else {
        return;
    };
    let values = selected(&component.data.kind);

    let next = if let Some(next) = view.navigate(action, &values) {
        next
    } else {
        let action = action.to_string();
        let changed = update_guild(app_settings, guild_id, move |current, record| {
            apply(view, (&action, &values), guild_id, current, record);
        })
        .await;
        if let Err(err) = changed {
            error!(guild = %guild_id, "Server settings could not be saved: {err:?}");
            let notice = notice(lang.pick(
                "Ayar kaydedilemedi, biraz sonra tekrar dene.",
                "The setting could not be saved. Try again in a moment.",
            ));
            return respond(ctx, id, token, 4, &notice).await;
        }
        info!(guild = %guild_id, user = %component.user.id, "Server settings changed");
        if view.page == Page::Reset {
            View::HOME
        } else {
            view
        }
    };

    let data = {
        let settings = app_settings.read().await;
        Screen::new(&settings, guild_id, lang, component.app_permissions).message(next)
    };
    // The public join message stays for other admins: the setup opens in a new hidden message.
    let kind = if action == "start" { 4 } else { 7 };
    respond(ctx, id, token, kind, &data).await;
}

fn is_admin(member: Option<&serenity::all::Member>) -> bool {
    member
        .and_then(|member| member.permissions)
        .is_some_and(|permissions| permissions.contains(REQUIRED))
}

fn selected(kind: &ComponentInteractionDataKind) -> Vec<String> {
    match kind {
        ComponentInteractionDataKind::StringSelect { values } => values.clone(),
        ComponentInteractionDataKind::RoleSelect { values } => {
            values.iter().map(ToString::to_string).collect()
        }
        ComponentInteractionDataKind::ChannelSelect { values } => {
            values.iter().map(ToString::to_string).collect()
        }
        _ => Vec::new(),
    }
}

async fn respond(ctx: &Context, id: InteractionId, token: &str, kind: u8, data: &Value) {
    let body = json!({ "type": kind, "data": data });
    if let Err(err) = ctx
        .http
        .create_interaction_response(id, token, &body, Vec::new())
        .await
    {
        warn!(interaction = %id, "Settings screen could not be shown: {err:?}");
    }
}

fn notice(content: &str) -> Value {
    json!({ "flags": 64, "content": content })
}

fn denied(lang: Lang) -> Value {
    notice(lang.pick(
        "Bu ayarları yalnızca sunucuda **Yönetici** yetkisi olanlar değiştirebilir.",
        "Only members with the **Administrator** permission can change these settings.",
    ))
}

// Join message

/// Sends the setup message to a server the bot just joined: the system channel, otherwise the first
/// text channel the bot can write to.
pub async fn welcome(ctx: &Context, guild: &Guild, client: &reqwest::Client, config: &Config) {
    let bot = ctx.cache.current_user().id;
    let writable = |channel: &GuildChannel| {
        channel.kind == ChannelType::Text
            && guild.members.get(&bot).is_some_and(|member| {
                guild
                    .user_permissions_in(channel, member)
                    .contains(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES)
            })
    };
    let mut channels: Vec<&GuildChannel> = guild
        .channels
        .values()
        .filter(|channel| writable(channel))
        .collect();
    channels.sort_by_key(|channel| {
        (
            guild.system_channel_id != Some(channel.id),
            channel.position,
            channel.id,
        )
    });
    let Some(channel) = channels.first() else {
        info!(guild = %guild.id, "No channel for the setup message; /settings still works");
        return;
    };
    let payload = welcome_message(Lang::from_locale(&guild.preferred_locale));
    let token = &config.discord_token;
    if let Err(err) = raw::send_channel_message(client, token, channel.id, &payload, &[]).await {
        warn!(guild = %guild.id, "Setup message could not be sent: {err}");
    }
}

fn welcome_message(lang: Lang) -> Value {
    let mut start = action_button(
        lang.pick("Kurulumu başlat", "Start setup"),
        View::SETUP.id("start"),
        false,
    );
    start["style"] = json!(1);
    json!({
        "flags": COMPONENTS_V2,
        "allowed_mentions": { "parse": [] },
        "components": [container(vec![
            text(lang.pick(
                "## Botgek hazır\nX, Instagram, Reddit, TikTok ve diğer sitelerin bağlantılarını gönder, bot gönderiyi karta dönüştürsün. Kart paylaşanın adıyla gelir ve orijinal mesaj silinir.",
                "## Botgek is ready\nPost a link from X, Instagram, Reddit, TikTok and other sites and the bot turns it into a card. The card carries the sharer's name and replaces the original message.",
            )),
            text(lang.pick(
                "Bir yönetici kurulumda modülleri, çeviriyi, rolleri ve mesaj silmeyi seçebilir. Ayarlar sonra `/ayarlar` ile değişir.",
                "An administrator can choose modules, translation, roles and message deletion in the setup. Change them later with `/settings`.",
            )),
            row(vec![start]),
        ])],
    })
}

// Drawing

fn container(components: Vec<Value>) -> Value {
    json!({ "type": components::CONTAINER, "accent_color": ACCENT, "components": Value::Array(components) })
}

/// Text menu. `options`: `(value, label, selected)`.
fn select(
    id: String,
    placeholder: &str,
    (min, max): (usize, usize),
    options: Vec<(String, String, bool)>,
) -> Value {
    let options: Vec<Value> = options
        .into_iter()
        .map(
            |(value, label, default)| json!({ "value": value, "label": label, "default": default }),
        )
        .collect();
    let mut menu = json!({
        "type": 3,
        "custom_id": Value::String(id),
        "min_values": min,
        "max_values": max.min(options.len()),
        "options": Value::Array(options),
        "required": min > 0,
    });
    if !placeholder.is_empty() {
        menu["placeholder"] = json!(placeholder);
    }
    row(vec![menu])
}

fn language_name(code: &str) -> &str {
    LANGUAGES
        .iter()
        .find(|(known, _)| *known == code)
        .map_or(code, |(_, name)| name)
}

struct Screen<'a> {
    settings: &'a AppSettings,
    guild_id: GuildId,
    lang: Lang,
    /// Permissions of the bot in the channel where the screen is open.
    permissions: Option<Permissions>,
}

impl<'a> Screen<'a> {
    fn new(
        settings: &'a AppSettings,
        guild_id: GuildId,
        lang: Lang,
        permissions: Option<Permissions>,
    ) -> Self {
        Self {
            settings,
            guild_id,
            lang,
            permissions,
        }
    }

    fn message(&self, view: View) -> Value {
        let settings = scoped(self.settings, self.guild_id, view.channel);
        let body = match view.page {
            Page::Home => self.home(view, &settings),
            Page::Language => self.language(view),
            Page::Modules => self.modules(view, &settings),
            Page::Channels => self.channels(view),
            Page::Translation => self.translation(view, &settings.engine),
            Page::Roles => self.roles(view, &settings),
            Page::Messages => self.messages(view, &settings.engine),
            Page::Done => self.done(&settings),
            Page::Reset => self.reset(view),
        };
        let mut components = vec![container(body)];
        components.extend(self.navigation(view));
        json!({
            "flags": FLAGS,
            "allowed_mentions": { "parse": [] },
            "components": components,
        })
    }

    fn button(&self, view: View, tr: &str, en: &str) -> Value {
        action_button(self.lang.pick(tr, en), view.id("open"), false)
    }

    /// Back/next in the setup, "back to settings" on the single pages.
    fn navigation(&self, view: View) -> Option<Value> {
        let back = |view| self.button(view, "Geri", "Back");
        if !view.wizard {
            return (view.page != Page::Home).then(|| row(vec![back(view.at(Page::Home))]));
        }
        let Some(step) = STEPS.iter().position(|page| *page == view.page) else {
            return Some(row(vec![back(view.at(Page::Messages))]));
        };
        let mut next = match STEPS.get(step + 1) {
            Some(page) => self.button(view.at(*page), "İleri", "Next"),
            None => self.button(view.at(Page::Done), "Bitir", "Finish"),
        };
        next["style"] = json!(1);
        let mut buttons = Vec::new();
        if step > 0 {
            buttons.push(back(view.at(STEPS[step - 1])));
        }
        buttons.push(next);
        Some(row(buttons))
    }

    fn heading(&self, view: View, title: (&str, &str), help: (&str, &str)) -> Value {
        let step = STEPS
            .iter()
            .position(|page| view.wizard && *page == view.page)
            .map(|step| {
                let label = self.lang.pick("Kurulum", "Setup");
                format!("-# {label} · {}/{}\n", step + 1, STEPS.len())
            })
            .unwrap_or_default();
        let scope = view
            .channel
            .map(|channel| format!("-# <#{channel}>\n"))
            .unwrap_or_default();
        text(format!(
            "{step}{scope}## {}\n{}",
            self.lang.pick(title.0, title.1),
            self.lang.pick(help.0, help.1)
        ))
    }

    fn home(&self, view: View, settings: &GuildSettings) -> Vec<Value> {
        let lang = self.lang;
        let mut body = vec![self.heading(
            view,
            ("Botgek ayarları", "Botgek settings"),
            if view.channel.is_some() {
                (
                    "Bu kanalda değiştirdiğin bölüm sunucu ayarının yerine geçer.",
                    "A section you change here replaces the server setting in this channel.",
                )
            } else {
                (
                    "Değişiklikler hemen geçerli olur.",
                    "Changes take effect immediately.",
                )
            },
        )];
        let mut sections = vec![
            (
                Page::Modules,
                lang.pick("Modüller", "Modules"),
                self.modules_summary(settings),
            ),
            (
                Page::Translation,
                lang.pick("Çeviri", "Translation"),
                self.translation_summary(&settings.engine),
            ),
            (
                Page::Roles,
                lang.pick("Roller", "Roles"),
                self.roles_summary(settings),
            ),
            (
                Page::Messages,
                lang.pick("Mesajlar", "Messages"),
                self.messages_summary(&settings.engine),
            ),
        ];
        if view.channel.is_none() {
            sections.insert(
                1,
                (
                    Page::Channels,
                    lang.pick("Kanallar", "Channels"),
                    self.channels_summary(),
                ),
            );
            sections.push((
                Page::Language,
                lang.pick("Sunucu dili", "Server language"),
                self.language_summary(),
            ));
        }
        for (page, title, summary) in sections {
            body.push(section(
                vec![text(format!("**{title}**\n{summary}"))],
                self.button(view.at(page), "Düzenle", "Edit"),
            ));
        }
        body.extend(self.permission_warning(&settings.engine));
        body.push(separator(true, 1));
        body.extend(self.scope_controls(view));
        body
    }

    fn scope_controls(&self, view: View) -> Vec<Value> {
        let mut reset = self.button(
            view.at(Page::Reset),
            if view.channel.is_some() {
                "Kanal ayarlarını kaldır"
            } else {
                "Varsayılana dön"
            },
            if view.channel.is_some() {
                "Remove channel settings"
            } else {
                "Restore defaults"
            },
        );
        reset["style"] = json!(4);
        if view.channel.is_some() {
            let server = action_button(
                self.lang
                    .pick("Sunucu ayarlarına dön", "Back to server settings"),
                view.id("server"),
                false,
            );
            return vec![row(vec![server, reset])];
        }
        let channels = row(vec![json!({
            "type": 8,
            "custom_id": view.id("channel"),
            "placeholder": self.lang.pick("Bir kanala özel ayar yap", "Set up a channel separately"),
            "channel_types": CHANNEL_TYPES,
        })]);
        let setup = self.button(View::SETUP, "Kurulum adımları", "Setup steps");
        vec![channels, row(vec![setup, reset])]
    }

    fn language(&self, view: View) -> Vec<Value> {
        let current = self.settings.guild_language(Some(self.guild_id));
        let option = |code: &str, label: &str, selected| (code.into(), label.into(), selected);
        vec![
            self.heading(
                view,
                ("Sunucu dili", "Server language"),
                (
                    "Kartlar paylaşan kişinin Discord dilinde gelir. Discord bu dili yalnızca kişi botun bir komutunu ya da düğmesini kullanınca bildirir. O zamana kadar kartlar buradaki dilde olur.",
                    "Cards use the Discord language of the person who shared the link. Discord reports it only once that person uses a command or button of the bot. Until then cards use the language chosen here.",
                ),
            ),
            select(
                view.id("language"),
                "",
                (1, 1),
                vec![
                    option(
                        TARGET_AUTO,
                        self.lang
                            .pick("Discord sunucu ayarındaki dil", "Language from the Discord server settings"),
                        current.is_none(),
                    ),
                    option("tr", "Türkçe", current == Some(Lang::Tr)),
                    option("en", "English", current == Some(Lang::En)),
                ],
            ),
        ]
    }

    fn language_summary(&self) -> String {
        match self.settings.guild_language(Some(self.guild_id)) {
            Some(lang) => language_name(lang.code()).to_string(),
            None => self
                .lang
                .pick(
                    "Discord sunucu ayarındaki dil",
                    "From the Discord server settings",
                )
                .to_string(),
        }
    }

    fn visible_modules(&self) -> Vec<Module> {
        modules_for(self.settings.ai_allowed(Some(self.guild_id))).collect()
    }

    fn modules(&self, view: View, settings: &GuildSettings) -> Vec<Value> {
        let modules = self.visible_modules();
        let count = modules.len();
        let options = modules
            .into_iter()
            .map(|module| {
                (
                    module.key(),
                    module.label(self.lang).to_string(),
                    settings.enabled(module),
                )
            })
            .collect();
        vec![
            self.heading(
                view,
                ("Modüller", "Modules"),
                (
                    "Hangi sitelerin bağlantıları kendiliğinden karta dönüşsün? `/dönüştür` komutu kapalı modüllerde de çalışır.",
                    "Which sites should turn into cards automatically? The `/convert` command also works for modules that are off.",
                ),
            ),
            select(
                view.id("modules"),
                self.lang.pick("Hiçbiri açık değil", "None are on"),
                (0, count),
                options,
            ),
        ]
    }

    fn modules_summary(&self, settings: &GuildSettings) -> String {
        let modules = self.visible_modules();
        let on = modules
            .iter()
            .filter(|module| settings.enabled(**module))
            .count();
        let total = modules.len();
        match self.lang {
            Lang::Tr => format!("{total} modülden {on} tanesi açık"),
            Lang::En => format!("{on} of {total} are on"),
        }
    }

    fn only_channels(&self) -> &[String] {
        self.settings
            .guilds
            .get(&self.guild_id.to_string())
            .map_or(&[], |guild| &guild.only_channels)
    }

    fn channels(&self, view: View) -> Vec<Value> {
        let chosen: Vec<Value> = self
            .only_channels()
            .iter()
            .take(25)
            .map(|id| json!({ "id": id, "type": "channel" }))
            .collect();
        vec![
            self.heading(
                view,
                ("Kanallar", "Channels"),
                (
                    "Bağlantılar yalnızca seçtiğin kanallarda kendiliğinden karta dönüşür. Hiçbirini seçmezsen her kanalda dönüşür. `/dönüştür` her yerde çalışır.",
                    "Links turn into cards by themselves only in the channels you choose. Choose none to allow every channel. `/convert` works everywhere.",
                ),
            ),
            row(vec![json!({
                "type": 8,
                "custom_id": view.id("only"),
                "placeholder": self.lang.pick("Her kanal", "Every channel"),
                "min_values": 0,
                "max_values": 25,
                "required": false,
                "channel_types": CHANNEL_TYPES,
                "default_values": chosen,
            })]),
        ]
    }

    fn channels_summary(&self) -> String {
        let channels = self.only_channels();
        if channels.is_empty() {
            return self.lang.pick("Her kanal", "Every channel").to_string();
        }
        let mentions: Vec<String> = channels
            .iter()
            .take(10)
            .map(|id| format!("<#{id}>"))
            .collect();
        mentions.join(" ")
    }

    fn translation(&self, view: View, engine: &EngineSettings) -> Vec<Value> {
        let lang = self.lang;
        let toggle = action_button(
            if engine.auto_translate {
                lang.pick("Çeviriyi kapat", "Turn translation off")
            } else {
                lang.pick("Çeviriyi aç", "Turn translation on")
            },
            view.id("translate"),
            false,
        );
        let mut body = vec![
            self.heading(
                view,
                ("Çeviri", "Translation"),
                (
                    "X gönderilerini X'in kendi çevirisiyle hedef dile çevirir.",
                    "Translates X posts into the target language with X's own translation.",
                ),
            ),
            row(vec![toggle]),
        ];
        if !engine.auto_translate {
            return body;
        }
        let languages = |selected: &dyn Fn(&str) -> bool| {
            LANGUAGES
                .iter()
                .map(|(code, name)| ((*code).to_string(), (*name).to_string(), selected(code)))
                .collect::<Vec<_>>()
        };
        let mut targets = vec![(
            TARGET_AUTO.to_string(),
            lang.pick("Sunucu dili", "Server language").to_string(),
            engine.translation_target == TARGET_AUTO,
        )];
        targets.extend(languages(&|code| engine.translation_target == code));
        body.extend([
            text(lang.pick("**Hedef dil**", "**Target language**")),
            select(
                view.id("target"),
                language_name(&engine.translation_target),
                (1, 1),
                targets,
            ),
            text(lang.pick(
                "**Çevrilmeyecek diller**",
                "**Languages to leave as they are**",
            )),
            select(
                view.id("skip"),
                lang.pick("Hepsi çevrilsin", "Translate all of them"),
                (0, LANGUAGES.len()),
                languages(&|code| engine.translation_skip.iter().any(|skip| skip == code)),
            ),
        ]);
        body
    }

    fn translation_summary(&self, engine: &EngineSettings) -> String {
        let lang = self.lang;
        if !engine.auto_translate {
            return lang.pick("Kapalı", "Off").to_string();
        }
        let target = if engine.translation_target == TARGET_AUTO {
            lang.pick("sunucu dili", "server language")
        } else {
            language_name(&engine.translation_target)
        };
        let mut summary = format!("{}: {target}", lang.pick("Hedef", "Target"));
        if !engine.translation_skip.is_empty() {
            let skipped: Vec<&str> = engine
                .translation_skip
                .iter()
                .map(|code| language_name(code))
                .collect();
            let label = lang.pick("Çevrilmeyen", "Not translated");
            summary.push_str(&format!("\n{label}: {}", skipped.join(", ")));
        }
        crate::utils::truncate_chars(&summary, 300)
    }

    fn roles(&self, view: View, settings: &GuildSettings) -> Vec<Value> {
        let lang = self.lang;
        let filter = settings.role_filter(view.module.unwrap_or(Module::Twitter));
        let mut modules = vec![(
            "*".to_string(),
            lang.pick("Tüm modüller", "All modules").to_string(),
            view.module.is_none(),
        )];
        modules.extend(self.visible_modules().into_iter().map(|module| {
            (
                module.key(),
                module.label(lang).to_string(),
                view.module == Some(module),
            )
        }));
        let modes = FILTER_MODES
            .iter()
            .map(|(mode, key)| {
                (
                    (*key).to_string(),
                    self.mode_label(*mode).to_string(),
                    *mode == filter.mode,
                )
            })
            .collect();
        let mut body = vec![
            self.heading(
                view,
                ("Roller", "Roles"),
                (
                    "Botu kimlerin kullanabileceğini rollerle sınırla. Tüm modüller için tek kural koyabilir ya da bir modülü ayrı ayarlayabilirsin.",
                    "Limit who can use the bot by role. Set one rule for all modules or pick a module to give it its own.",
                ),
            ),
            select(view.id("module"), "", (1, 1), modules),
            select(view.id("mode"), "", (1, 1), modes),
        ];
        if view.module.is_none() && !uniform_filters(settings) {
            body.push(text(lang.pick(
                "-# Modüllerin kuralları farklı. Buradaki seçim hepsinin yerine geçer.",
                "-# Modules have different rules. A choice here replaces all of them.",
            )));
        }
        if filter.mode == FilterMode::Disabled {
            return body;
        }
        let chosen: Vec<Value> = filter
            .roles
            .iter()
            .take(25)
            .map(|id| json!({ "id": id, "type": "role" }))
            .collect();
        body.push(row(vec![json!({
            "type": 6,
            "custom_id": view.id("roles"),
            "placeholder": lang.pick("Rol seç", "Choose roles"),
            "min_values": 0,
            "max_values": 25,
            "required": false,
            "default_values": chosen,
        })]));
        if filter.mode == FilterMode::Allowlist && filter.roles.is_empty() {
            body.push(text(lang.pick(
                "⚠️ Rol seçilmedi. Bu haliyle botu kimse kullanamaz.",
                "⚠️ No role is chosen. As it stands nobody can use the bot.",
            )));
        }
        body
    }

    fn mode_label(&self, mode: FilterMode) -> &'static str {
        match mode {
            FilterMode::Disabled => self.lang.pick("Herkes kullanabilir", "Everyone can use it"),
            FilterMode::Allowlist => self.lang.pick(
                "Yalnızca seçilen roller kullanabilir",
                "Only the chosen roles can use it",
            ),
            FilterMode::Blacklist => self.lang.pick(
                "Seçilen roller kullanamaz",
                "The chosen roles cannot use it",
            ),
        }
    }

    fn roles_summary(&self, settings: &GuildSettings) -> String {
        if !uniform_filters(settings) {
            return self
                .lang
                .pick("Modüle göre değişiyor", "Different for each module")
                .to_string();
        }
        let filter = settings.role_filter(Module::Twitter);
        let label = self.mode_label(filter.mode);
        if filter.mode == FilterMode::Disabled {
            return label.to_string();
        }
        let mentions: Vec<String> = filter
            .roles
            .iter()
            .take(10)
            .map(|id| format!("<@&{id}>"))
            .collect();
        format!("{label}: {}", mentions.join(" "))
    }

    fn messages(&self, view: View, engine: &EngineSettings) -> Vec<Value> {
        let mut engine_copy = engine.clone();
        let mut options: Vec<(String, String, bool)> = OPTIONS
            .into_iter()
            .map(|(key, tr, en, field)| {
                (
                    key.to_string(),
                    self.lang.pick(tr, en).to_string(),
                    *field(&mut engine_copy),
                )
            })
            .collect();
        options.push((
            SENSITIVE_OPTION.to_string(),
            self.lang
                .pick(
                    "Yaş sınırlı kanallarda hassas içeriği açık göster",
                    "Show sensitive content openly in age-restricted channels",
                )
                .to_string(),
            engine.sensitive_mode == SensitiveMode::AllowInNsfw,
        ));
        let mut body = vec![
            self.heading(
                view,
                ("Mesajlar", "Messages"),
                (
                    "İşaretli olanlar açık. Orijinal mesaj silinmezse bağlantı önizlemesi gizlenir, böylece aynı içerik iki kez görünmez.",
                    "Checked options are on. If the original message stays, its link preview is hidden so the same content does not show twice.",
                ),
            ),
            select(
                view.id("options"),
                self.lang.pick("Hepsi kapalı", "All off"),
                (0, options.len()),
                options,
            ),
        ];
        let mut preview = vec![text(self.lang.pick(
            "**Deniz** · @deniz\nGünün fotoğrafı",
            "**Deniz** · @deniz\nPhoto of the day",
        ))];
        if engine.show_quote {
            preview.push(text(
                self.lang
                    .pick("> **Ada** · Gün doğumu", "> **Ada** · Sunrise"),
            ));
        }
        if engine.show_metrics {
            preview.push(text("-# 💬 12  ·  ❤️ 84  ·  👁 950"));
        }
        preview.push(text(if engine.show_timestamp {
            self.lang
                .pick("-# 𝕏 · 5 dakika önce · Link", "-# 𝕏 · 5 minutes ago · Link")
        } else {
            "-# 𝕏 · Link"
        }));
        body.push(components::collapsible(
            self.lang.pick("Örnek kart", "Example card"),
            preview,
        ));
        body.extend(self.permission_warning(engine));
        body
    }

    fn messages_summary(&self, engine: &EngineSettings) -> String {
        let original = if engine.delete_original {
            self.lang
                .pick("Orijinal mesaj silinir", "The original message is deleted")
        } else {
            self.lang
                .pick("Orijinal mesaj kalır", "The original message stays")
        };
        let sender = if engine.impersonate_user {
            self.lang.pick(
                "Kart paylaşanın adıyla gönderilir",
                "Cards carry the sharer's name",
            )
        } else {
            self.lang
                .pick("Kart botun adıyla gönderilir", "Cards carry the bot's name")
        };
        format!("{original}\n{sender}")
    }

    fn done(&self, settings: &GuildSettings) -> Vec<Value> {
        let lang = self.lang;
        let mut body = vec![text(format!(
            "## {}\n**{}:** {}\n**{}:** {}\n**{}:** {}\n**{}:** {}",
            lang.pick("Kurulum tamam", "Setup complete"),
            lang.pick("Modüller", "Modules"),
            self.modules_summary(settings),
            lang.pick("Çeviri", "Translation"),
            self.translation_summary(&settings.engine),
            lang.pick("Roller", "Roles"),
            self.roles_summary(settings),
            lang.pick("Mesajlar", "Messages"),
            self.messages_summary(&settings.engine),
        ))];
        body.extend(self.permission_warning(&settings.engine));
        body.push(text(lang.pick(
            "Denemek için bir kanala bağlantı gönder. Ayarları `/ayarlar` ile değiştirebilirsin.",
            "Post a link in a channel to try it. Change the settings with `/settings`.",
        )));
        body
    }

    fn reset(&self, view: View) -> Vec<Value> {
        let mut confirm = action_button(
            self.lang.pick("Evet, sil", "Yes, delete"),
            view.id("reset"),
            false,
        );
        confirm["style"] = json!(4);
        let (title, help) = if view.channel.is_some() {
            (
                (
                    "Kanal ayarları silinsin mi?",
                    "Delete the channel settings?",
                ),
                (
                    "Bu kanal yeniden sunucu ayarlarını kullanır.",
                    "This channel will use the server settings again.",
                ),
            )
        } else {
            (
                ("Tüm ayarlar silinsin mi?", "Delete all settings?"),
                (
                    "Sunucu ve kanal ayarları varsayılana döner. Bu işlem geri alınamaz.",
                    "Server and channel settings return to the defaults. This cannot be undone.",
                ),
            )
        };
        vec![self.heading(view, title, help), row(vec![confirm])]
    }

    /// Names the permissions the chosen settings need but the bot lacks in this channel.
    fn permission_warning(&self, engine: &EngineSettings) -> Option<Value> {
        let missing = missing_permissions(self.permissions?, engine, self.lang);
        (!missing.is_empty()).then(|| {
            let label = self.lang.pick(
                "⚠️ Botun bu kanalda eksik izinleri",
                "⚠️ Permissions the bot lacks in this channel",
            );
            text(format!("{label}: {}", missing.join(", ")))
        })
    }
}

fn uniform_filters(settings: &GuildSettings) -> bool {
    let first = settings.role_filter(Module::ALL[0]);
    Module::ALL
        .iter()
        .all(|module| settings.role_filter(*module) == first)
}

fn missing_permissions(
    granted: Permissions,
    engine: &EngineSettings,
    lang: Lang,
) -> Vec<&'static str> {
    if granted.contains(Permissions::ADMINISTRATOR) {
        return Vec::new();
    }
    let needed = [
        (
            Permissions::VIEW_CHANNEL,
            true,
            ("Kanalı Görüntüle", "View Channel"),
        ),
        (
            Permissions::SEND_MESSAGES,
            true,
            ("Mesaj Gönder", "Send Messages"),
        ),
        (
            Permissions::ATTACH_FILES,
            true,
            ("Dosya Ekle", "Attach Files"),
        ),
        (
            Permissions::EMBED_LINKS,
            true,
            ("Bağlantı Yerleştir", "Embed Links"),
        ),
        (
            Permissions::READ_MESSAGE_HISTORY,
            engine.delete_original,
            ("Mesaj Geçmişini Oku", "Read Message History"),
        ),
        // Deletes the original or hides its preview.
        (
            Permissions::MANAGE_MESSAGES,
            true,
            ("Mesajları Yönet", "Manage Messages"),
        ),
        (
            Permissions::MANAGE_WEBHOOKS,
            engine.impersonate_user,
            ("Webhook'ları Yönet", "Manage Webhooks"),
        ),
    ];
    needed
        .into_iter()
        .filter(|(permission, wanted, _)| *wanted && !granted.contains(*permission))
        .map(|(_, _, (tr, en))| lang.pick(tr, en))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: GuildId = GuildId::new(42);

    fn change(settings: &mut AppSettings, view: View, action: &str, values: &[&str]) {
        let values: Vec<String> = values.iter().map(ToString::to_string).collect();
        let current = settings.clone();
        let record = settings.guilds.entry(GUILD.to_string()).or_default();
        assert!(apply(view, (action, &values), GUILD, &current, record));
        settings.sanitize();
    }

    #[test]
    fn custom_ids_round_trip_and_fit() {
        for (page, _) in PAGES {
            let view = View {
                wizard: true,
                page,
                channel: Some(ChannelId::new(u64::MAX - 1)),
                module: Some(Module::Hepsiburada),
            };
            let id = view.id("translate");
            assert!(id.len() <= 100, "{id}");
            assert_eq!(View::parse(&id), Some((view, "translate")));
        }
        assert_eq!(View::parse("cfg:s:nope:0:*:open"), None);
        assert_eq!(View::parse("fun:duel"), None);
    }

    #[test]
    fn choices_are_saved_for_the_server_and_a_channel_overrides_them() {
        let mut settings = AppSettings::default();
        let channel = ChannelId::new(7);
        let in_channel = View {
            channel: Some(channel),
            ..View::HOME
        };
        change(&mut settings, View::HOME, "modules", &["twitter", "reddit"]);
        change(&mut settings, in_channel, "modules", &["tiktok"]);
        let server = scoped(&settings, GUILD, None);
        assert!(server.enabled(Module::Reddit) && !server.enabled(Module::TikTok));
        // The hidden AI switch keeps its value.
        assert!(server.enabled(Module::AiChat));
        let own = scoped(&settings, GUILD, Some(channel));
        assert!(own.enabled(Module::TikTok) && !own.enabled(Module::Reddit));

        change(&mut settings, View::HOME, "translate", &[]);
        change(&mut settings, View::HOME, "target", &["de"]);
        change(&mut settings, View::HOME, "skip", &["en", "tr"]);
        change(
            &mut settings,
            View::HOME,
            "options",
            &["impersonate", "sensitive"],
        );
        let engine = scoped(&settings, GUILD, None).engine;
        assert!(!engine.auto_translate && !engine.delete_original && engine.impersonate_user);
        assert_eq!(engine.sensitive_mode, SensitiveMode::AllowInNsfw);
        assert_eq!(engine.translation_target, "de");
        assert_eq!(engine.translation_skip, ["en", "tr"]);

        change(&mut settings, View::HOME, "only", &["7", "8"]);
        assert_eq!(settings.guilds["42"].only_channels, ["7", "8"]);
        change(&mut settings, in_channel, "reset", &[]);
        assert!(scoped(&settings, GUILD, Some(channel)).enabled(Module::Reddit));
        change(&mut settings, View::HOME, "reset", &[]);
        assert!(
            settings.guilds.is_empty(),
            "a reset server leaves no record"
        );
    }

    #[test]
    fn role_rules_cover_all_modules_or_one() {
        let mut settings = AppSettings::default();
        change(&mut settings, View::HOME, "mode", &["allowlist"]);
        change(&mut settings, View::HOME, "roles", &["5"]);
        assert!(uniform_filters(&scoped(&settings, GUILD, None)));
        let one = View {
            module: Some(Module::Steam),
            ..View::HOME
        };
        change(&mut settings, one, "mode", &["blacklist"]);
        let resolved = scoped(&settings, GUILD, None);
        assert!(!uniform_filters(&resolved));
        let steam = resolved.role_filter(Module::Steam);
        assert_eq!(
            (steam.mode, steam.roles),
            (FilterMode::Blacklist, vec!["5".into()])
        );
        assert_eq!(
            resolved.role_filter(Module::Reddit).mode,
            FilterMode::Allowlist
        );
    }

    /// Discord rejects the whole message on a duplicate `custom_id`, more than 40 components, more
    /// than 4000 characters of text, an empty text or placeholder, or a menu outside 1–25 options.
    #[test]
    fn every_page_is_a_valid_message() {
        fn walk(value: &Value, ids: &mut Vec<String>, count: &mut usize) {
            match value {
                Value::Array(items) => items.iter().for_each(|item| walk(item, ids, count)),
                Value::Object(map) => {
                    if map.contains_key("components") || map.contains_key("type") {
                        *count += usize::from(map.get("type").is_some_and(Value::is_number));
                    }
                    if let Some(id) = map.get("custom_id").and_then(Value::as_str) {
                        assert!(View::parse(id).is_some(), "{id}");
                        ids.push(id.to_string());
                    }
                    if let Some(options) = map.get("options").and_then(Value::as_array) {
                        assert!((1..=25).contains(&options.len()));
                        let chosen = options.iter().filter(|o| o["default"] == true).count();
                        assert!(chosen <= map["max_values"].as_u64().unwrap() as usize);
                    }
                    for key in ["content", "placeholder", "label"] {
                        assert_ne!(map.get(key), Some(&json!("")));
                    }
                    map.values().for_each(|child| walk(child, ids, count));
                }
                _ => {}
            }
        }
        fn text_length(value: &Value) -> usize {
            match value {
                Value::Array(items) => items.iter().map(text_length).sum(),
                Value::Object(map) => {
                    let own = map.get("content").and_then(Value::as_str);
                    own.map_or(0, |text| text.chars().count())
                        + map.values().map(text_length).sum::<usize>()
                }
                _ => 0,
            }
        }
        let mut settings = AppSettings::default();
        settings.ai_guilds = vec![GUILD.to_string()];
        change(&mut settings, View::HOME, "mode", &["allowlist"]);
        for lang in [Lang::Tr, Lang::En] {
            let screen = Screen::new(&settings, GUILD, lang, Some(Permissions::empty()));
            for (page, _) in PAGES {
                for (wizard, channel) in [
                    (false, None),
                    (true, None),
                    (false, Some(ChannelId::new(7))),
                ] {
                    if wizard && matches!(page, Page::Home | Page::Reset) {
                        continue; // not part of the setup
                    }
                    let view = View {
                        wizard,
                        page,
                        channel,
                        module: None,
                    };
                    let message = screen.message(view);
                    if page == Page::Messages {
                        assert!(
                            message
                                .to_string()
                                .contains(lang.pick("Örnek kart", "Example card"))
                        );
                    }
                    let (mut ids, mut count) = (Vec::new(), 0);
                    walk(&message["components"], &mut ids, &mut count);
                    assert!(count <= 40, "{view:?}: {count} components");
                    assert!(text_length(&message) <= 4000, "{view:?}");
                    let total = ids.len();
                    ids.sort();
                    ids.dedup();
                    assert_eq!(ids.len(), total, "{view:?}: duplicate custom_id");
                }
            }
        }
    }

    #[test]
    fn missing_permissions_follow_the_chosen_settings() {
        let granted = Permissions::VIEW_CHANNEL
            | Permissions::SEND_MESSAGES
            | Permissions::ATTACH_FILES
            | Permissions::EMBED_LINKS
            | Permissions::MANAGE_MESSAGES;
        let mut engine = EngineSettings::default();
        assert_eq!(
            missing_permissions(granted, &engine, Lang::En),
            ["Read Message History", "Manage Webhooks"]
        );
        engine.delete_original = false;
        engine.impersonate_user = false;
        assert!(missing_permissions(granted, &engine, Lang::En).is_empty());
        assert!(missing_permissions(Permissions::ADMINISTRATOR, &engine, Lang::En).is_empty());
    }

    /// A click arrives with the whole message in it: every page and menu type must get through
    /// serenity's parser, which knows no Components V2 containers.
    #[test]
    fn clicks_on_every_page_are_parsed() {
        let settings = AppSettings::default();
        let screen = Screen::new(&settings, GUILD, Lang::Tr, None);
        let user = json!({ "id": "9", "username": "u", "discriminator": "0", "avatar": null });
        for (page, _) in PAGES {
            let view = View::HOME.at(page);
            for (kind, values) in [
                (2, json!([])),
                (3, json!(["x"])),
                (6, json!(["5"])),
                (8, json!(["7"])),
            ] {
                let mut message = screen.message(view);
                for (key, value) in [
                    ("id", json!("1")),
                    ("channel_id", json!("2")),
                    ("author", user.clone()),
                    ("content", json!("")),
                    ("timestamp", json!("2026-12-22T12:00:00.000000+00:00")),
                    ("edited_timestamp", Value::Null),
                    ("tts", json!(false)),
                    ("mention_everyone", json!(false)),
                    ("mentions", json!([])),
                    ("mention_roles", json!([])),
                    ("attachments", json!([])),
                    ("embeds", json!([])),
                    ("pinned", json!(false)),
                    ("type", json!(23)),
                ] {
                    message[key] = value;
                }
                let interaction = json!({
                    "id": "3", "application_id": "4", "type": 3, "token": "t", "version": 1,
                    "guild_id": GUILD.to_string(), "channel_id": "2", "locale": "tr",
                    "app_permissions": "8", "entitlements": [], "attachment_size_limit": 10_485_760,
                    "authorizing_integration_owners": { "0": GUILD.to_string() },
                    "member": {
                        "user": user, "roles": [], "joined_at": "2026-01-01T00:00:00+00:00",
                        "deaf": false, "mute": false, "flags": 0, "permissions": "8",
                    },
                    "data": { "custom_id": view.id("x"), "component_type": kind, "values": values },
                    "message": message,
                });
                let parsed = serde_json::from_value::<serenity::all::Interaction>(interaction)
                    .unwrap_or_else(|err| panic!("{page:?}/{kind}: {err}"));
                let click = parsed.message_component().expect("component interaction");
                assert!(is_admin(click.member.as_ref()));
                assert_eq!(selected(&click.data.kind).len(), usize::from(kind != 2));
            }
        }
    }
}
