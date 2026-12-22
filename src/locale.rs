//! Interface language of a card or reply.
//!
//! Discord never sends the author's language with an ordinary message; only interactions (commands,
//! buttons, menus) carry `locale`. The bot therefore remembers the locale of every user who uses
//! one (`user_locales` table) and applies it to the cards made from their later messages. Order:
//! the sender's remembered locale ─► the language chosen for the server ─► Discord's language
//! setting of the server ─► English.
//!
//! Adding a language: add a variant, extend [`Lang::pick`] with a parameter and let the compiler
//! point at every text.

use serde::{Deserialize, Serialize};
use serenity::all::{ChannelId, Context, GuildId, UserId};

use crate::converters::builtin::translate::normalize_language;
use crate::settings::{GuildSettings, Module, SharedSettings, TARGET_AUTO};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    /// The default only fills unresolved settings (tests, MCP preview); live cards are always
    /// resolved by [`resolve`].
    #[default]
    Tr,
    En,
}

impl Lang {
    /// Discord locale (`tr`, `en-US`, `pt-BR`) → supported language; others see English.
    pub fn from_locale(locale: &str) -> Self {
        match normalize_language(Some(locale)).as_deref() {
            Some("tr") => Self::Tr,
            _ => Self::En,
        }
    }

    pub fn code(self) -> &'static str {
        self.pick("tr", "en")
    }

    pub fn pick<T>(self, tr: T, en: T) -> T {
        match self {
            Self::Tr => tr,
            Self::En => en,
        }
    }

    /// "%70" in Turkish, "70%" in English.
    pub fn percent(self, value: impl std::fmt::Display) -> String {
        self.pick(format!("%{value}"), format!("{value}%"))
    }
}

/// Remembers the client language that came with an interaction.
pub async fn remember(user: UserId, locale: &str) {
    let locale = locale.to_string();
    crate::store::blocking(move || crate::store::remember_user_locale(user, &locale)).await;
}

/// Settings for a message or command, ready to use: scope resolution, channel list, AI permission, card language
/// and translation target. `sender` is the user whose language the card follows.
pub async fn resolve(
    ctx: &Context,
    settings: &SharedSettings,
    guild_id: Option<GuildId>,
    channel_id: ChannelId,
    sender: Option<UserId>,
) -> GuildSettings {
    let parent_id = crate::handler::discord_thread_parent(ctx, guild_id, channel_id).await;
    let (mut resolved, server, ai_allowed, listed) = {
        let settings = settings.read().await;
        (
            settings.get_message_settings(guild_id, channel_id, parent_id),
            settings.guild_language(guild_id),
            settings.ai_allowed(guild_id),
            settings.channel_listed(guild_id, channel_id, parent_id),
        )
    };
    if !ai_allowed {
        *resolved.modules.get_mut(Module::AiChat) = false;
    }
    if !listed {
        for module in Module::ALL {
            if module != Module::AiChat {
                *resolved.modules.get_mut(module) = false;
            }
        }
    }
    let preferred = guild_id
        .and_then(|id| ctx.cache.guild(id))
        .map(|guild| guild.preferred_locale.clone());
    let sender = match sender {
        Some(user) => crate::store::blocking(move || crate::store::user_locale(user)).await,
        None => None,
    };
    localize(
        &mut resolved,
        sender.as_deref(),
        server.map(Lang::code).or(preferred.as_deref()),
    );
    resolved
}

/// Language for messages without a sender (follow feeds): the server's own.
pub async fn of_server(
    settings: &SharedSettings,
    cache: &serenity::all::Cache,
    guild_id: GuildId,
) -> Lang {
    let chosen = settings.read().await.guild_language(Some(guild_id));
    chosen.unwrap_or_else(|| {
        cache
            .guild(guild_id)
            .map_or(Lang::En, |guild| Lang::from_locale(&guild.preferred_locale))
    })
}

/// Pure core of [`resolve`]. An automatic translation target follows the **server**, not the
/// sender: everyone in the channel reads the translated text.
pub(crate) fn localize(settings: &mut GuildSettings, sender: Option<&str>, server: Option<&str>) {
    settings.engine.lang = Lang::from_locale(sender.or(server).unwrap_or("en"));
    if settings.engine.translation_target == TARGET_AUTO {
        settings.engine.translation_target =
            normalize_language(server.or(sender)).unwrap_or_else(|| "en".to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sender_wins_for_the_card_and_server_wins_for_the_translation() {
        let resolved = |sender, server| {
            let mut settings = GuildSettings::default();
            localize(&mut settings, sender, server);
            (settings.engine.lang, settings.engine.translation_target)
        };
        assert_eq!(resolved(Some("en-US"), Some("tr")), (Lang::En, "tr".into()));
        assert_eq!(resolved(None, Some("tr")), (Lang::Tr, "tr".into()));
        // An unsupported interface language falls back to English but is still a valid target.
        assert_eq!(resolved(None, Some("de")), (Lang::En, "de".into()));
        assert_eq!(resolved(Some("tr"), None), (Lang::Tr, "tr".into()));
        assert_eq!(resolved(None, None), (Lang::En, "en".into()));
    }

    #[test]
    fn an_explicit_translation_target_is_kept() {
        let mut settings = GuildSettings::default();
        settings.engine.translation_target = "ja".into();
        localize(&mut settings, Some("tr"), Some("en-US"));
        assert_eq!(settings.engine.translation_target, "ja");
    }
}
