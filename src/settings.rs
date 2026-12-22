//! Settings schema, scope resolution (global ─► server ─► parent channel ─► channel), validation
//! and atomic writes.

use serde::{Deserialize, Serialize};
use serenity::all::{ChannelId, GuildId, RoleId};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{error, info, warn};

use crate::converters::parser::Platform;

/// Modules that can be switched in the panel and take a role filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Module {
    Twitter,
    TikTok,
    Instagram,
    Reddit,
    Bluesky,
    Spotify,
    Twitch,
    Xbox,
    Pixiv,
    Tumblr,
    Facebook,
    YouTube,
    Letterboxd,
    Miniflux,
    Amazon,
    Trendyol,
    Hepsiburada,
    Steam,
    ArtStation,
    Kick,
    #[serde(rename = "ai_chat")]
    AiChat,
}

impl Module {
    pub const ALL: [Self; 21] = [
        Self::Twitter,
        Self::TikTok,
        Self::Instagram,
        Self::Reddit,
        Self::Bluesky,
        Self::Spotify,
        Self::Twitch,
        Self::Xbox,
        Self::Pixiv,
        Self::Tumblr,
        Self::Facebook,
        Self::YouTube,
        Self::Letterboxd,
        Self::Miniflux,
        Self::Amazon,
        Self::Trendyol,
        Self::Hepsiburada,
        Self::Steam,
        Self::ArtStation,
        Self::Kick,
        Self::AiChat,
    ];
}

impl From<Platform> for Module {
    fn from(platform: Platform) -> Self {
        match platform {
            Platform::Twitter => Self::Twitter,
            Platform::TikTok => Self::TikTok,
            Platform::Instagram => Self::Instagram,
            Platform::Reddit => Self::Reddit,
            Platform::Bluesky => Self::Bluesky,
            Platform::Spotify => Self::Spotify,
            Platform::Twitch => Self::Twitch,
            Platform::Xbox => Self::Xbox,
            Platform::Pixiv => Self::Pixiv,
            Platform::Tumblr => Self::Tumblr,
            Platform::Facebook => Self::Facebook,
            Platform::YouTube => Self::YouTube,
            Platform::Letterboxd => Self::Letterboxd,
            Platform::Miniflux => Self::Miniflux,
            Platform::Amazon => Self::Amazon,
            Platform::Trendyol => Self::Trendyol,
            Platform::Hepsiburada => Self::Hepsiburada,
            Platform::Steam => Self::Steam,
            Platform::ArtStation => Self::ArtStation,
            Platform::Kick => Self::Kick,
        }
    }
}

/// Value used when a module has none.
pub trait ModuleDefault: Clone {
    fn module_default() -> Self;
}

impl ModuleDefault for bool {
    fn module_default() -> Self {
        true
    }
}

impl ModuleDefault for RoleFilterSettings {
    fn module_default() -> Self {
        Self::default()
    }
}

/// One value per module; `{"twitter": ..., "ai_chat": ...}` in JSON. An unknown key (a removed
/// module) is skipped when reading, a missing module gets its default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    from = "BTreeMap<String, V>",
    bound(deserialize = "V: Deserialize<'de> + ModuleDefault")
)]
pub struct PerModule<V: ModuleDefault>(BTreeMap<Module, V>);

impl<V: ModuleDefault> Default for PerModule<V> {
    fn default() -> Self {
        Self(
            Module::ALL
                .map(|module| (module, V::module_default()))
                .into(),
        )
    }
}

impl<V: ModuleDefault> From<BTreeMap<String, V>> for PerModule<V> {
    fn from(raw: BTreeMap<String, V>) -> Self {
        let mut out = Self::default();
        for (key, value) in raw {
            if let Ok(module) = serde_json::from_value(serde_json::Value::String(key)) {
                out.0.insert(module, value);
            }
        }
        out
    }
}

impl<V: ModuleDefault> PerModule<V> {
    pub fn get(&self, module: Module) -> V {
        self.0
            .get(&module)
            .cloned()
            .unwrap_or_else(V::module_default)
    }

    #[cfg(test)]
    pub fn get_mut(&mut self, module: Module) -> &mut V {
        self.0.entry(module).or_insert_with(V::module_default)
    }
}

pub type PlatformModules = PerModule<bool>;
pub type ModuleRoleFilters = PerModule<RoleFilterSettings>;

impl ModuleRoleFilters {
    pub fn sanitize(&mut self) {
        self.0.values_mut().for_each(RoleFilterSettings::sanitize);
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum FilterMode {
    #[default]
    Disabled,
    Blacklist,
    Allowlist,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct RoleFilterSettings {
    pub mode: FilterMode,
    /// Discord role ids (decimal text).
    pub roles: Vec<String>,
}

impl RoleFilterSettings {
    pub fn sanitize(&mut self) {
        let mut ids: Vec<u64> = self
            .roles
            .iter()
            .filter_map(|role| role.trim().parse().ok())
            .filter(|id| *id > 0)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids.truncate(200);
        self.roles = ids.iter().map(u64::to_string).collect();
    }

    pub fn allows_role_ids(&self, roles: &[RoleId]) -> bool {
        let matched = || {
            roles.iter().any(|role| {
                self.roles
                    .iter()
                    .any(|allowed| allowed.parse() == Ok(role.get()))
            })
        };
        match self.mode {
            FilterMode::Disabled => true,
            FilterMode::Blacklist => !matched(),
            FilterMode::Allowlist => matched(),
        }
    }

    #[cfg(test)]
    pub fn allows_roles<'a>(&self, roles: impl IntoIterator<Item = &'a str>) -> bool {
        let ids: Vec<RoleId> = roles
            .into_iter()
            .filter_map(|role| role.parse::<u64>().ok().filter(|id| *id > 0))
            .map(RoleId::new)
            .collect();
        self.allows_role_ids(&ids)
    }
}

// Emoji

/// Rules of an emoji field. Known names written without an id, like `:name:`, map to the bot's own
/// emoji; an empty or invalid field falls back to `unicode`.
struct EmojiSpec {
    custom: &'static str,
    unicode: &'static str,
    names: &'static [&'static str],
    /// Old emojis deleted from Discord; if still in saved settings they are moved to their
    /// replacement.
    retired: &'static [&'static str],
}

const VERIFIED: EmojiSpec = EmojiSpec {
    custom: "<:verified:1553709836859084841>",
    unicode: "☑",
    names: &["verified", "check", "blueverified"],
    retired: &[],
};
const REPLIES: EmojiSpec = EmojiSpec {
    custom: "<:comment:1553712370302451782>",
    unicode: "💬",
    names: &["comment", "comments", "reply", "replies"],
    retired: &[],
};
const REPOSTS: EmojiSpec = EmojiSpec {
    custom: "<:rt:1553712344939495424>",
    unicode: "🔁",
    names: &["rt", "retweet", "retweets", "repost", "reposts"],
    retired: &[],
};
const LIKES: EmojiSpec = EmojiSpec {
    custom: "<:like:1553712395057365102>",
    unicode: "❤️",
    names: &["like", "likes", "heart", "favorite"],
    retired: &[],
};
const VIEWS: EmojiSpec = EmojiSpec {
    custom: "<:metric:1553712416242798712>",
    unicode: "👁️",
    names: &["metric", "metrics", "view", "views", "analytics"],
    retired: &[],
};
const TRANSLATION: EmojiSpec = EmojiSpec {
    custom: "<:translation:1476614397249061056>",
    unicode: "",
    names: &["translation", "translate", "globe"],
    retired: &[],
};
const TWITTER: EmojiSpec = EmojiSpec {
    custom: "<:twitterx:1476614201207292035>",
    unicode: "",
    names: &["twitter", "twitterx", "x", "xlogo", "x_logo"],
    retired: &["<:twitter:1476642012072920355>"],
};
const INSTAGRAM: EmojiSpec = EmojiSpec {
    custom: "<:instagram:1558099674731122758>",
    unicode: "",
    names: &["instagram", "ig", "insta"],
    retired: &[],
};
const REDDIT: EmojiSpec = EmojiSpec {
    custom: "<:reddit:1558112156195495956>",
    unicode: "",
    names: &["reddit", "rdt", "snoo"],
    retired: &[],
};
const QUOTE: EmojiSpec = EmojiSpec {
    custom: "<:quote:1572273095950213192>",
    unicode: "↪",
    names: &["qutoe", "quote", "quotes"],
    retired: &[
        "<:qutoe:1553728214998847569>",
        "<:quote:1572251429920309268>",
    ],
};

/// Custom emoji set of the Components V2 card. An empty field falls back to Unicode, so cards do
/// not break in servers without the emoji.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct EmojiSettings {
    pub verified: String,
    pub replies: String,
    pub reposts: String,
    pub likes: String,
    pub views: String,
    pub translation: String,
    pub twitter: String,
    pub instagram: String,
    pub reddit: String,
    pub quote: String,
}

impl Default for EmojiSettings {
    fn default() -> Self {
        let custom = |spec: EmojiSpec| spec.custom.to_string();
        Self {
            verified: custom(VERIFIED),
            replies: custom(REPLIES),
            reposts: custom(REPOSTS),
            likes: custom(LIKES),
            views: custom(VIEWS),
            translation: custom(TRANSLATION),
            twitter: custom(TWITTER),
            instagram: custom(INSTAGRAM),
            reddit: custom(REDDIT),
            quote: custom(QUOTE),
        }
    }
}

impl EmojiSettings {
    /// Form to be saved: an empty field stays (Unicode requested), a known name becomes the bot's
    /// emoji, unknown input is cleared.
    pub fn sanitize(&mut self) {
        for (value, spec) in [
            (&mut self.verified, &VERIFIED),
            (&mut self.replies, &REPLIES),
            (&mut self.reposts, &REPOSTS),
            (&mut self.likes, &LIKES),
            (&mut self.views, &VIEWS),
            (&mut self.translation, &TRANSLATION),
            (&mut self.twitter, &TWITTER),
            (&mut self.instagram, &INSTAGRAM),
            (&mut self.reddit, &REDDIT),
            (&mut self.quote, &QUOTE),
        ] {
            *value = resolve_emoji(value, spec, "").to_string();
        }
    }

    pub fn verified(&self) -> &str {
        resolve_emoji(&self.verified, &VERIFIED, VERIFIED.unicode)
    }

    pub fn replies(&self) -> &str {
        resolve_emoji(&self.replies, &REPLIES, REPLIES.unicode)
    }

    pub fn reposts(&self) -> &str {
        resolve_emoji(&self.reposts, &REPOSTS, REPOSTS.unicode)
    }

    pub fn likes(&self) -> &str {
        resolve_emoji(&self.likes, &LIKES, LIKES.unicode)
    }

    pub fn views(&self) -> &str {
        resolve_emoji(&self.views, &VIEWS, VIEWS.unicode)
    }

    pub fn quote(&self) -> &str {
        resolve_emoji(&self.quote, &QUOTE, QUOTE.unicode)
    }

    /// Platform marks: `None` without an emoji (the platform name is shown instead).
    pub fn twitter(&self) -> Option<&str> {
        Some(resolve_emoji(&self.twitter, &TWITTER, "")).filter(|emoji| !emoji.is_empty())
    }

    pub fn instagram(&self) -> Option<&str> {
        Some(resolve_emoji(&self.instagram, &INSTAGRAM, "")).filter(|emoji| !emoji.is_empty())
    }

    pub fn reddit(&self) -> Option<&str> {
        Some(resolve_emoji(&self.reddit, &REDDIT, "")).filter(|emoji| !emoji.is_empty())
    }
}

/// Makes a saved value usable in a message: a valid emoji as is, a known name without an id or a
/// retired emoji as the bot's emoji, anything else as `fallback`.
fn resolve_emoji<'a>(value: &'a str, spec: &EmojiSpec, fallback: &'a str) -> &'a str {
    let trimmed = value.trim();
    let known_name = emoji_name(trimmed).is_some_and(|name| {
        spec.names
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
    });
    if known_name || spec.retired.contains(&trimmed) {
        return spec.custom;
    }
    let colonized = trimmed.starts_with(':') && trimmed.ends_with(':');
    if !colonized && valid_emoji(trimmed) {
        trimmed
    } else {
        fallback
    }
}

/// Emoji name from `:name:` (or plain `name` input).
fn emoji_name(value: &str) -> Option<&str> {
    let name = value
        .strip_prefix(':')
        .and_then(|rest| rest.strip_suffix(':'))
        .unwrap_or(value);
    (!name.is_empty()
        && name.len() <= 32
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name)
}

/// `<:name:id>` / `<a:name:id>` or a short Unicode emoji; characters that break Markdown are
/// rejected.
fn valid_emoji(value: &str) -> bool {
    if let Some(body) = value
        .strip_prefix("<:")
        .or_else(|| value.strip_prefix("<a:"))
    {
        let Some((name, id)) = body.strip_suffix('>').and_then(|body| body.split_once(':')) else {
            return false;
        };
        return (2..=32).contains(&name.len())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && (17..=20).contains(&id.len())
            && id.chars().all(|c| c.is_ascii_digit());
    }
    !value.is_empty()
        && value.chars().count() <= 8
        && !value
            .chars()
            .any(|c| "[\\]()`<>|*_~".contains(c) || c.is_control())
}

// Engine

/// The maximum is Discord's highest boost limit; the actual limit depends on the server.
pub const MAX_VIDEO_MB_RANGE: std::ops::RangeInclusive<u8> = 1..=100;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SensitiveMode {
    #[default]
    HideAlways,
    AllowInNsfw,
}

/// Behavior settings of the native card engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent panel toggles, serialized as-is"
)]
pub struct EngineSettings {
    /// Convert links shared by other bots too? Even then bot messages are never impersonated and do
    /// not trigger the AI chat.
    pub respond_to_bots: bool,
    /// Is sensitive content always a spoiler or open in NSFW channels? (See
    /// `render::VisibilityDecision`.)
    pub sensitive_mode: SensitiveMode,
    pub max_video_mb: u8,
    pub show_metrics: bool,
    pub show_timestamp: bool,
    pub show_community_note: bool,
    pub show_quote: bool,
    /// Translate X posts into the target language with X's own translation.
    pub auto_translate: bool,
    /// BCP-47 primary language code or regional code.
    pub translation_target: String,
    /// Only for `/dönüştür kaynak:vx`: makes vxTwitter the main X source. Not written to the
    /// settings.
    #[serde(skip)]
    pub x_alternative_source: bool,
    /// Send the card through a webhook with the sharer's name and avatar ("impersonation").
    pub impersonate_user: bool,
    /// A webhook message cannot be a reply: a link posted as a reply is sent as the bot.
    pub impersonate_skip_replies: bool,
    /// Delete the original message once the card is sent. `DELETE_ORIGINAL=false` is the bot-wide
    /// master switch.
    pub delete_original: bool,
    pub emojis: EmojiSettings,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            respond_to_bots: false,
            sensitive_mode: SensitiveMode::HideAlways,
            max_video_mb: 100,
            show_metrics: true,
            show_timestamp: true,
            show_community_note: true,
            show_quote: true,
            auto_translate: true,
            translation_target: "tr".to_string(),
            x_alternative_source: false,
            impersonate_user: true,
            impersonate_skip_replies: true,
            delete_original: true,
            emojis: EmojiSettings::default(),
        }
    }
}

impl EngineSettings {
    /// Clamps panel input to safe limits.
    pub fn sanitize(&mut self) {
        self.max_video_mb = self
            .max_video_mb
            .clamp(*MAX_VIDEO_MB_RANGE.start(), *MAX_VIDEO_MB_RANGE.end());
        let target = self.translation_target.trim().to_ascii_lowercase();
        let valid = (2..=16).contains(&target.len())
            && target.starts_with(|c: char| c.is_ascii_alphabetic())
            && target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
        self.translation_target = if valid { target } else { "tr".to_string() };
        self.emojis.sanitize();
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AiSettings {
    pub model: String,
    pub system_prompt: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            model: crate::ai::DEFAULT_MODEL.to_string(),
            system_prompt: "Sen Botgek adında zeki, hazırcevap ve hafif alaycı bir Discord botusun. Sadece Botgek olduğunu bil. Cevapların kısa (maksimum 1-2 cümle), zeki ve lafı gediğine koyan türden olsun. Asla robotik konuşma, gevezelik yapma. Sadece Türkçe konuş.".to_string(),
        }
    }
}

impl AiSettings {
    /// Model 128, system prompt 4000 characters (same unit as the panel's counter).
    fn bound(&mut self) {
        for (text, max) in [(&mut self.model, 128), (&mut self.system_prompt, 4000)] {
            if let Some((end, _)) = text.char_indices().nth(max) {
                text.truncate(end);
            }
        }
    }

    /// AI block of a sub-scope: an empty model/persona is filled from the parent scope.
    fn narrowed(&self, over: Option<&Self>) -> Self {
        let Some(over) = over else {
            return self.clone();
        };
        let fill = |own: &String, parent: &String| {
            if own.trim().is_empty() {
                parent.clone()
            } else {
                own.clone()
            }
        };
        Self {
            model: fill(&over.model, &self.model),
            system_prompt: fill(&over.system_prompt, &self.system_prompt),
        }
    }
}

// Scopes

/// Effective settings of a scope (server or channel).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GuildSettings {
    pub modules: PlatformModules,
    pub role_filters: ModuleRoleFilters,
    pub ai: AiSettings,
    pub engine: EngineSettings,
}

impl GuildSettings {
    pub fn enabled(&self, module: Module) -> bool {
        self.modules.get(module)
    }

    pub fn role_filter(&self, module: Module) -> RoleFilterSettings {
        self.role_filters.get(module)
    }
}

/// Schema version of the settings file. `2`: sparse server records. `3`: channel overrides.
/// Migration of files with schema `<2` was removed; see [`AppSettings::load_from`].
pub const SETTINGS_SCHEMA_VERSION: u32 = 3;

/// **Sparse** override of a scope: `None` = inherit, `Some(block)` = the section replaces the
/// parent scope **as a whole** (no partial inheritance per field, except the AI's empty fields).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Overrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modules: Option<PlatformModules>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_filters: Option<ModuleRoleFilters>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ai: Option<AiSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<EngineSettings>,
}

impl Overrides {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn sanitize(&mut self) {
        if let Some(filters) = &mut self.role_filters {
            filters.sanitize();
        }
        if let Some(ai) = &mut self.ai {
            ai.bound();
        }
        if let Some(engine) = &mut self.engine {
            engine.sanitize();
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GuildOverride {
    #[serde(flatten)]
    pub sections: Overrides,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub channels: BTreeMap<String, Overrides>,
}

impl GuildOverride {
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty() && self.channels.values().all(Overrides::is_empty)
    }
}

/// Normalizes keys to the canonical decimal form of a Discord id; invalid/zero ids are dropped. A
/// hand-written key like `"042"` would match no message and the override would silently do nothing.
fn canonicalize_ids<T>(map: &mut BTreeMap<String, T>) {
    for (key, value) in std::mem::take(map) {
        let Some(id) = key.parse::<u64>().ok().filter(|id| *id > 0) else {
            continue;
        };
        let canonical = id.to_string();
        if key == canonical {
            map.insert(canonical, value);
        } else {
            map.entry(canonical).or_insert(value);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    /// Reads as `0` when missing.
    #[serde(default)]
    pub schema_version: u32,
    #[serde(default)]
    pub modules: PlatformModules,
    #[serde(default)]
    pub role_filters: ModuleRoleFilters,
    /// The removed single role filter: if it is in the file, loading stops, so an access policy
    /// does not silently disappear.
    #[serde(default, skip_serializing)]
    role_filter: Option<serde_json::Value>,
    #[serde(default)]
    pub ai: AiSettings,
    #[serde(default)]
    pub engine: EngineSettings,
    /// Server id → sparse override. A server without a record inherits the global settings.
    #[serde(default)]
    pub guilds: BTreeMap<String, GuildOverride>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            modules: PlatformModules::default(),
            role_filters: ModuleRoleFilters::default(),
            role_filter: None,
            ai: AiSettings::default(),
            engine: EngineSettings::default(),
            guilds: BTreeMap::new(),
        }
    }
}

impl AppSettings {
    /// Layers from wide to narrow: each section comes from the narrowest layer; the AI fills its
    /// empty fields.
    fn layered(&self, layers: &[&Overrides]) -> GuildSettings {
        fn narrowest<'a, T: Clone>(
            layers: &[&'a Overrides],
            global: &'a T,
            field: impl Fn(&'a Overrides) -> Option<&'a T>,
        ) -> T {
            layers
                .iter()
                .rev()
                .find_map(|layer| field(layer))
                .unwrap_or(global)
                .clone()
        }
        GuildSettings {
            modules: narrowest(layers, &self.modules, |l| l.modules.as_ref()),
            role_filters: narrowest(layers, &self.role_filters, |l| l.role_filters.as_ref()),
            engine: narrowest(layers, &self.engine, |l| l.engine.as_ref()),
            ai: layers
                .iter()
                .fold(self.ai.clone(), |ai, layer| ai.narrowed(layer.ai.as_ref())),
        }
    }

    fn guild(&self, guild_id: Option<GuildId>) -> Option<&GuildOverride> {
        self.guilds.get(&guild_id?.to_string())
    }

    pub fn get_guild_settings(&self, guild_id: Option<GuildId>) -> GuildSettings {
        match self.guild(guild_id) {
            Some(guild) => self.layered(&[&guild.sections]),
            None => self.layered(&[]),
        }
    }

    /// Global → server → parent channel (threads only) → channel. A DM inherits no channel
    /// settings.
    pub fn get_message_settings(
        &self,
        guild_id: Option<GuildId>,
        channel_id: ChannelId,
        parent_id: Option<ChannelId>,
    ) -> GuildSettings {
        let Some(guild) = self.guild(guild_id) else {
            return self.layered(&[]);
        };
        let channel = |id: ChannelId| guild.channels.get(&id.to_string());
        let layers: Vec<&Overrides> = [
            Some(&guild.sections),
            parent_id.and_then(channel),
            channel(channel_id),
        ]
        .into_iter()
        .flatten()
        .collect();
        self.layered(&layers)
    }

    /// The single normalization for loading, saving from the panel and MCP `settings_patch`:
    /// filters, engine ranges, AI text limits, ids; empty records are dropped.
    pub fn sanitize(&mut self) {
        self.role_filters.sanitize();
        self.engine.sanitize();
        self.ai.bound();
        canonicalize_ids(&mut self.guilds);
        for guild in self.guilds.values_mut() {
            guild.sections.sanitize();
            canonicalize_ids(&mut guild.channels);
            guild.channels.values_mut().for_each(Overrides::sanitize);
            guild.channels.retain(|_, channel| !channel.is_empty());
        }
        self.guilds.retain(|_, guild| !guild.is_empty());
    }
}

// File

pub(crate) fn resolve_settings_path() -> PathBuf {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    resolve_settings_path_from(
        var("BOTGEK_SETTINGS_PATH").as_deref(),
        var("BOTGEK_DB_PATH").as_deref(),
    )
}

/// Without an explicit path the directory of the persistent database is shared: in Docker setups
/// with only `BOTGEK_DB_PATH` set, `./settings.json` stayed in the container layer and was lost.
fn resolve_settings_path_from(configured: Option<&Path>, database: Option<&Path>) -> PathBuf {
    if let Some(path) = configured {
        return path.to_path_buf();
    }
    if let Some(parent) = database
        .filter(|db| db.as_os_str() != ":memory:")
        .and_then(Path::parent)
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        return parent.join("settings.json");
    }
    let path = Path::new("settings.json");
    // A Docker bind mount may have created a directory when the file did not exist on the host.
    if path.is_dir() {
        path.join("settings.json")
    } else {
        path.to_path_buf()
    }
}

impl AppSettings {
    pub fn load() -> Result<Self, String> {
        let seed = std::env::var_os("BOTGEK_SETTINGS_SEED").map(PathBuf::from);
        Self::load_from(&resolve_settings_path(), seed.as_deref())
    }

    /// Parses the content of a settings file and rejects an unsupported schema (shared by file and
    /// seed).
    fn parse(content: &str) -> Result<Self, String> {
        let settings = serde_json::from_str::<Self>(content)
            .map_err(|e| format!("could not be parsed: {e}"))?;
        if settings.schema_version < 2 || settings.role_filter.is_some() {
            return Err(format!(
                "schema {} is not supported (at least 2, without the single `role_filter` field); open and save the file with an older version",
                settings.schema_version
            ));
        }
        Ok(settings)
    }

    /// A broken or unsupported file is kept and startup stops: access policies never silently fall
    /// back to defaults. An invalid seed is not written to disk.
    fn load_from(path: &Path, seed: Option<&Path>) -> Result<Self, String> {
        if !path.exists()
            && let Some(seed) = seed
        {
            // Docker creates an empty directory at the mount point if the host has no file: the
            // seed is ignored.
            if seed.is_file() {
                let content =
                    fs::read_to_string(seed).map_err(|e| format!("settings seed: {e}"))?;
                let imported = Self::parse(&content).map_err(|e| format!("settings seed: {e}"))?;
                imported
                    .save_to(path)
                    .map_err(|e| format!("settings import: {e}"))?;
            } else {
                warn!(
                    "BOTGEK_SETTINGS_SEED ('{}') is not a file; ignoring it.",
                    seed.display()
                );
            }
        }
        if !path.is_file() {
            let defaults = Self::default();
            defaults
                .save_to(path)
                .map_err(|e| format!("settings initialization failed: {e}"))?;
            return Ok(defaults);
        }
        let mut settings = fs::read_to_string(path)
            .map_err(|e| format!("could not be read: {e:?}"))
            .and_then(|content| Self::parse(&content))
            .map_err(|reason| {
                error!(
                    "Settings file ('{}') {reason} — the file is kept and startup was stopped.",
                    path.display()
                );
                format!("settings could not be loaded: {reason}; refusing to reset access policies")
            })?;
        settings.sanitize();
        if settings.schema_version < SETTINGS_SCHEMA_VERSION {
            settings.schema_version = SETTINGS_SCHEMA_VERSION;
            if let Err(err) = settings.save_to(path) {
                warn!("Schema {SETTINGS_SCHEMA_VERSION} settings could not be written: {err}");
            }
        }
        info!("Settings loaded from '{}'.", path.display());
        Ok(settings)
    }

    /// Atomic write: randomly named temporary file (0600), `fsync`, `rename`, directory `fsync`.
    pub(crate) fn save_to(&self, path: &Path) -> Result<(), std::io::Error> {
        let result = write_atomically(
            path,
            &serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        );
        match &result {
            Ok(()) => info!("Settings saved to '{}'.", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => error!(
                "No write permission for the settings file ('{}'): make sure the directory belongs to the bot user; mount the directory instead of the file.",
                path.display()
            ),
            Err(e) => error!("Settings could not be saved to '{}': {e:?}", path.display()),
        }
        result
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = crate::utils::random_hex(16).map_err(std::io::Error::other)?;
    let temp = parent.join(format!(".botgek-settings-{name}.tmp"));
    let written = (|| {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return written;
    }
    // The change is already made; even if the directory is not durable, publish the same state as
    // memory.
    #[cfg(unix)]
    if let Err(error) = fs::File::open(parent).and_then(|dir| dir.sync_all()) {
        warn!("Settings directory fsync failed (the change was made): {error}");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
