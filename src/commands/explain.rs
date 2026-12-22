//! Right-click a message → Apps → "Why no card": tells which rule kept the bot from converting it.
//! The checks follow the order of the automatic flow (`converters::enqueue_message`).

use serenity::all::{
    CommandInteraction, CommandType, Context, CreateCommand, InstallationContext,
    InteractionContext, Message,
};

use super::{bot_can_post_here, reply_ephemeral};
use crate::converters::parser;
use crate::locale::Lang;
use crate::settings::{Module, SharedSettings};

const EXPLAIN_COMMAND: &str = "Why no card";

pub fn definitions() -> Vec<CreateCommand> {
    vec![
        CreateCommand::new(EXPLAIN_COMMAND)
            .kind(CommandType::Message)
            .name_localized("tr", "Neden kart yok")
            .description("")
            .add_integration_type(InstallationContext::Guild)
            .add_context(InteractionContext::Guild),
    ]
}

pub fn is_explain_command(command: &CommandInteraction) -> bool {
    command.data.kind == CommandType::Message && command.data.name == EXPLAIN_COMMAND
}

pub async fn handle(ctx: &Context, command: &CommandInteraction, settings: &SharedSettings) {
    let Some(message) = command.data.resolved.messages.values().next() else {
        return;
    };
    let lang = Lang::from_locale(&command.locale);
    let id = message.id;
    let cards = crate::store::blocking(move || crate::store::cards_for_source(id)).await;
    let reason = match text_reason(message, lang) {
        _ if !cards.is_empty() => lang
            .pick(
                "Bu mesajın kartı zaten var.",
                "This message already has a card.",
            )
            .to_string(),
        Some(reason) => reason.to_string(),
        None => rule_reason(ctx, command, message, settings, lang).await,
    };
    reply_ephemeral(ctx, command, &reason).await;
}

/// Reasons that are in the message itself.
fn text_reason(message: &Message, lang: Lang) -> Option<&'static str> {
    if !parser::shared_links(&message.content, &[]).is_empty() {
        return None;
    }
    Some(if parser::parse_message(&message.content).is_some() {
        lang.pick(
            "Bağlantı kod içinde, `<` `>` arasında ya da başında `$` var. Bot böyle bağlantılara dokunmaz.",
            "The link is in code, between `<` and `>`, or has a `$` before it. The bot leaves such links alone.",
        )
    } else {
        lang.pick(
            "Bu mesajda desteklenen bir bağlantı yok.",
            "This message has no supported link.",
        )
    })
}

async fn rule_reason(
    ctx: &Context,
    command: &CommandInteraction,
    message: &Message,
    app_settings: &SharedSettings,
    lang: Lang,
) -> String {
    let (guild, channel) = (command.guild_id, command.channel_id);
    let author = message.author.id;
    if !bot_can_post_here(ctx, command) {
        return lang
            .pick(
                "Bot bu kanalı göremiyor ya da buraya yazamıyor.",
                "The bot cannot see this channel or cannot write in it.",
            )
            .into();
    }
    let parent = crate::handler::discord_thread_parent(ctx, guild, channel).await;
    if !app_settings
        .read()
        .await
        .channel_listed(guild, channel, parent)
    {
        return lang
            .pick(
                "Bu kanal, `/ayarlar` içindeki kanal listesinde yok.",
                "This channel is not in the channel list of `/settings`.",
            )
            .into();
    }
    if crate::store::blocking(move || crate::store::is_ignored(author)).await {
        return lang
            .pick(
                "Mesajın sahibi `/beni-yoksay` kullanmış.",
                "The author of this message has used `/ignore-me`.",
            )
            .into();
    }
    let settings = crate::locale::resolve(ctx, app_settings, guild, channel, Some(author)).await;
    if message.author.bot && !settings.engine.respond_to_bots {
        return lang
            .pick(
                "Mesajı bir bot göndermiş. Bot bağlantıları bu sunucuda kapalı.",
                "A bot sent this message. Links from bots are off in this server.",
            )
            .into();
    }
    for post in parser::shared_links(&message.content, &[]) {
        let module = Module::from(post.platform);
        let name = module.label(lang);
        if !settings.enabled(module) {
            return lang.pick(
                format!("{name} modülü burada kapalı."),
                format!("The {name} module is off here."),
            );
        }
        let filter = settings.role_filter(module);
        if !crate::policy::allows(ctx, guild, author, None, &filter).await {
            return lang.pick(
                format!("Rol kuralı, mesajın sahibine {name} için izin vermiyor."),
                format!("The role rule does not allow {name} for the author of this message."),
            );
        }
    }
    lang.pick(
        "Bir engel yok. Bot o sırada kapalı olabilir ya da site yanıt vermemiştir. Mesaja sağ tık → **Uygulamalar → Dönüştür** ile yeniden dene.",
        "Nothing blocks it. The bot may have been offline or the site did not answer. Try again with right-click → **Apps → Convert**.",
    )
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_itself_explains_marked_and_missing_links() {
        let reason = |content: &str| {
            let mut message = Message::default();
            message.content = content.into();
            text_reason(&message, Lang::En)
        };
        assert!(reason("hello").unwrap().contains("no supported link"));
        let marked = reason("<https://x.com/a/status/1>").unwrap();
        assert!(marked.contains("leaves such links alone"));
        assert_eq!(reason("https://x.com/a/status/1"), None);
    }
}
