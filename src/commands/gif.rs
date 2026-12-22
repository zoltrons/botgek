//! `/make-gif` and right-click on a message → **Apps → Make GIF**: the bot itself converts the videos
//! (or GIFs) of an X post to animated WebP and uploads them to Discord as files (`animated_webp`).
//! No external GIF service (FxEmbed, vxTwitter) is used.
//!
//! The target post is found in this order:
//! - `/make-gif link:<link>`: the given link.
//! - `/make-gif` without a link: the newest X link or bot card in the channel. Discord does not pass
//!   the replied-to message to a slash command, so this stands in for "reply to the card and type
//!   the command"; if the history is unreadable (the bot is not in the channel) the usage is shown.
//! - Message command: the target message's text. On a bot card the link is in the Components V2
//!   text, which Serenity's model loses, so the message is read through REST as raw JSON.

use serenity::all::{
    CommandInteraction, CommandOptionType, CommandType, Context, CreateAttachment, CreateCommand,
    CreateCommandOption, CreateInteractionResponseFollowup, EditInteractionResponse, MessageId,
};
use tracing::{error, warn};

use super::{everywhere, string_option};
use crate::config::Config;
use crate::converters::builtin::{animated_webp, media, raw, twitter};
use crate::locale::Lang;

/// Name of the chat input command.
pub const GIF_COMMAND: &str = "make-gif";
/// Name of the command shown when right-clicking a message.
pub const GIF_MESSAGE_COMMAND: &str = "Make GIF";
const LINK_OPTION: &str = "link";
/// Messages searched backwards by the command without a link.
const HISTORY_LIMIT: u8 = 25;

/// Error text: (Turkish, English).
type Notice = (&'static str, &'static str);

const USAGE: Notice = (
    "Videolu bir X gönderisi bulamadım. Bağlantı ver: \
`/gif-yap link:https://x.com/kullanici/status/123`\n\
Ya da karta/mesaja sağ tık → **Apps → GIF yap**.",
    "I couldn't find an X post with a video. Give me a link: \
`/make-gif link:https://x.com/username/status/123`\n\
Or right-click the card/message → **Apps → Make GIF**.",
);
const NO_VIDEO: Notice = (
    "Bu gönderide video ya da GIF yok.",
    "This post has no video or GIF.",
);
const TOO_LONG: Notice = (
    "Video 10 saniyeden uzun; yalnızca kısa videolar GIF'e çevrilir.",
    "The video is longer than 10 seconds; only short videos are turned into GIFs.",
);
const CONVERT_FAILED: Notice = (
    "Video GIF'e çevrilemedi; biraz sonra yeniden dene.",
    "The video could not be turned into a GIF; try again in a bit.",
);
const UNREADABLE: Notice = (
    "Gönderi okunamadı; silinmiş ya da gizli olabilir.",
    "The post could not be read; it may be deleted or private.",
);

pub fn definitions() -> Vec<CreateCommand> {
    vec![
        everywhere(CreateCommand::new(GIF_COMMAND))
            .name_localized("tr", "gif-yap")
            .description(
                "Turns the video of an X post into a GIF (latest post in the channel if no link).",
            )
            .description_localized(
                "tr",
                "X gönderisindeki videoyu GIF'e çevirir (link yoksa kanaldaki son gönderi).",
            )
            .add_option(
                CreateCommandOption::new(
                    CommandOptionType::String,
                    LINK_OPTION,
                    "X post link (if empty, the latest X post/card in the channel is used)",
                )
                .description_localized(
                    "tr",
                    "X gönderi bağlantısı (boşsa kanaldaki son X gönderisi/kartı kullanılır)",
                )
                .required(false)
                .max_length(2048),
            ),
        // Discord expects an empty description for MESSAGE commands.
        everywhere(CreateCommand::new(GIF_MESSAGE_COMMAND))
            .kind(CommandType::Message)
            .name_localized("tr", "GIF yap")
            .description(""),
    ]
}

/// Is this interaction one of the GIF commands?
pub fn is_gif_command(command: &CommandInteraction) -> bool {
    match command.data.kind {
        CommandType::ChatInput => command.data.name == GIF_COMMAND,
        CommandType::Message => command.data.name == GIF_MESSAGE_COMMAND,
        _ => false,
    }
}

pub async fn handle(
    ctx: &Context,
    command: &CommandInteraction,
    http_client: &reqwest::Client,
    config: &Config,
) {
    // Channel history and the FxTwitter request can exceed the three-second window. The GIF is
    // posted publicly; on error this response is deleted and a hidden message sent.
    if let Err(err) = command.defer(&ctx.http).await {
        warn!(interaction = %command.id, "Interaction could not be deferred: {err:?}");
        return;
    }

    // Taken before the download and held until the upload ends, so waiting commands do not pile up
    // videos and exceed the container's memory limit.
    let _slot = animated_webp::CONVERT_SLOT.acquire().await;
    let result = match find_tweet(command, http_client, config).await {
        Some(url) => match twitter::gif_sources_for(http_client, &url).await {
            Ok(sources) if sources.is_empty() => Err(NO_VIDEO),
            Ok(sources) => convert_all(&url, sources).await,
            Err(twitter::GifError::TooLong) => Err(TOO_LONG),
            Err(twitter::GifError::Unreadable(err)) => {
                warn!(%url, "Post for the GIF unreadable: {err}");
                Err(UNREADABLE)
            }
        },
        None => Err(USAGE),
    };

    match result {
        Ok(files) => {
            let mut response = EditInteractionResponse::new();
            for file in files {
                response = response.new_attachment(file);
            }
            if let Err(err) = command.edit_response(&ctx.http, response).await {
                error!(interaction = %command.id, "GIF response could not be sent: {err:?}");
            }
        }
        Err((tr, en)) => {
            let _ = command.delete_response(&ctx.http).await;
            let followup = CreateInteractionResponseFollowup::new()
                .content(Lang::from_locale(&command.locale).pick(tr, en))
                .ephemeral(true);
            if let Err(err) = command.create_followup(&ctx.http, followup).await {
                error!(interaction = %command.id, "GIF error response could not be sent: {err:?}");
            }
        }
    }
}

/// Converts the videos to WebP one by one, skipping any that fail or exceed Discord's limit. If
/// none works, returns an error to show the user.
async fn convert_all(url: &str, sources: Vec<String>) -> Result<Vec<CreateAttachment>, Notice> {
    let mut files = Vec::new();
    let mut too_long = false;
    for source in sources {
        match animated_webp::from_url(&source).await {
            Ok(webp) if webp.len() as u64 <= media::DISCORD_FILE_LIMIT => {
                let name = format!("gif-{}.webp", files.len() + 1);
                files.push(CreateAttachment::bytes(webp, name));
            }
            Ok(webp) => warn!(%url, bytes = webp.len(), "the WebP exceeds Discord's limit"),
            Err(animated_webp::ConvertError::TooLong) => too_long = true,
            Err(animated_webp::ConvertError::Failed(err)) => {
                warn!(%url, %source, "Video could not be converted to WebP: {err}");
            }
        }
    }
    if files.is_empty() {
        Err(if too_long { TOO_LONG } else { CONVERT_FAILED })
    } else {
        Ok(files)
    }
}

/// The tweet link the command targets (see the module docs).
async fn find_tweet(
    command: &CommandInteraction,
    http_client: &reqwest::Client,
    config: &Config,
) -> Option<String> {
    let data = &command.data;
    match data.kind {
        CommandType::ChatInput => {
            if let Some(link) =
                string_option(data, LINK_OPTION).filter(|link| !link.trim().is_empty())
            {
                return twitter::find_tweet_url(link);
            }
            let history = raw::get_channel_messages(
                http_client,
                &config.discord_token,
                command.channel_id,
                None,
                HISTORY_LIMIT,
            )
            .await
            .inspect_err(|err| warn!("Channel history unreadable: {err:?}"))
            .ok()?;
            // Discord returns the newest message first.
            history.as_array()?.iter().find_map(message_tweet_url)
        }
        CommandType::Message => {
            let target_id = MessageId::new(data.target_id?.get());
            let target = data.resolved.messages.get(&target_id)?;
            if let Some(url) = serde_json::to_value(target)
                .ok()
                .as_ref()
                .and_then(message_tweet_url)
            {
                return Some(url);
            }
            let message = raw::get_channel_messages(
                http_client,
                &config.discord_token,
                command.channel_id,
                Some(target_id),
                1,
            )
            .await
            .inspect_err(|err| warn!("Target message unreadable: {err:?}"))
            .ok()?;
            message_tweet_url(&message)
        }
        _ => None,
    }
}

/// Tweet link in raw message JSON (text, embed, Components V2 text).
fn message_tweet_url(message: &serde_json::Value) -> Option<String> {
    twitter::find_tweet_url(&message.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_json_resolves_to_the_posts_own_link_not_the_quote() {
        let card = serde_json::json!({
            "content": "",
            "components": [{"type": 17, "components": [
                {"type": 10, "content": "> **Q** [@q](https://x.com/q/status/1)"},
                {"type": 10, "content": "[Link](https://x.com/main/status/2) · Gönderen: <@3>"}
            ]}]
        });
        assert_eq!(
            message_tweet_url(&card).as_deref(),
            Some("https://x.com/main/status/2")
        );
    }

    #[test]
    fn plain_messages_and_mirror_domains_are_recognised() {
        let message = serde_json::json!({"content": "see https://fxtwitter.com/u/status/9?s=20"});
        assert_eq!(
            message_tweet_url(&message).as_deref(),
            Some("https://x.com/u/status/9")
        );
        let gif_reply =
            serde_json::json!({"content": "https://gif.fxtwitter.com/tweet_video/a.gif"});
        assert!(message_tweet_url(&gif_reply).is_none());
    }

    #[test]
    fn definitions_are_available_everywhere() {
        let definitions = definitions();
        let chat =
            serde_json::to_value(&definitions[0]).expect("the command must serialize to JSON");
        assert_eq!(chat["name"], "make-gif");
        assert_eq!(chat["name_localizations"]["tr"], "gif-yap");
        for json in [&chat, &chat["options"][0]] {
            for text in [
                &json["description"],
                &json["description_localizations"]["tr"],
            ] {
                assert!((1..=100).contains(&text.as_str().unwrap().chars().count()));
            }
        }
        assert_eq!(chat["options"][0]["name"], LINK_OPTION);
        assert_eq!(chat["contexts"], serde_json::json!([0, 1, 2]));
        assert_eq!(chat["integration_types"], serde_json::json!([0, 1]));

        let message =
            serde_json::to_value(&definitions[1]).expect("the command must serialize to JSON");
        assert_eq!(message["name"], "Make GIF");
        assert_eq!(message["name_localizations"]["tr"], "GIF yap");
        assert_eq!(message["type"], 3);
    }
}
