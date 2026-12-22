//! Edits and deletions of the source message: keeps a card in step with its source.
//!
//! A card is made from the message with the user's link and mapped to its id in `store`. The
//! mapping exists only when the original is **kept** (`DELETE_ORIGINAL=false`); if the original is
//! deleted on purpose, no mapping is written so the delete event does not take the card with it. If
//! that deletion fails (e.g. no Manage Messages permission) the mapping is written afterwards.
//!
//! - If the source is deleted, the card is deleted too.
//! - If the source is edited: nothing happens when the link is unchanged; when it changed, the old
//!   card is deleted and a new link, if any, is converted through the normal flow.
//! - An edit during the message's conversion waits until the card is recorded.

use std::time::Duration;

use serenity::all::{ChannelId, Context, MessageId, MessageType, MessageUpdateEvent};
use tracing::{info, warn};

use super::parser;
use crate::config::Config;
use crate::settings::SharedSettings;

/// Edits of messages older than this are ignored: a new card in the middle of the channel after
/// editing an old message would be unexpected.
const EDIT_WINDOW: Duration = Duration::from_secs(3600);
/// An update that arrives this long after the last edit is not that edit: Discord resends the old
/// `edited_timestamp` when embeds load or when the bot hides a link preview. Taking it for an edit
/// would make a second card.
const EDIT_EVENT_DELAY: i64 = 60;

/// Deletes the cards made from a deleted message, if any.
pub async fn source_deleted(ctx: &Context, source_id: MessageId) {
    if let Some(mut done) = super::mark(source_id, super::Change::Deleted) {
        let _ = done.changed().await;
    }
    for card in crate::store::blocking(move || crate::store::cards_for_source(source_id)).await {
        delete_card(ctx, card.channel_id, card.card_id).await;
    }
}

/// For bulk deletion (`message_delete_bulk`) [`source_deleted`] runs for each source.
pub async fn sources_deleted(ctx: &Context, source_ids: &[MessageId]) {
    for id in source_ids {
        super::mark(*id, super::Change::Deleted);
    }
    for id in source_ids {
        source_deleted(ctx, *id).await;
    }
}

pub(crate) async fn delete_card(ctx: &Context, channel_id: ChannelId, card_id: MessageId) -> bool {
    match channel_id.delete_message(&ctx.http, card_id).await {
        Ok(()) => info!(card = %card_id, "Card deleted"),
        // The card is already gone (perhaps through Apps → Sil): the record is cleaned up anyway.
        Err(err) if is_not_found(&err) => {}
        Err(err) => {
            warn!(card = %card_id, "Card could not be deleted: {err:?}");
            return false;
        }
    }
    crate::converters::builtin::forget_author(card_id).await;
    true
}

/// Did the Discord request return 404 (target already gone)?
pub(crate) fn is_not_found(err: &serenity::Error) -> bool {
    matches!(
        err,
        serenity::Error::Http(serenity::all::HttpError::UnsuccessfulRequest(response))
            if response.status_code.as_u16() == 404
    )
}

/// What to do about an edited message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditAction {
    /// The links are unchanged (or absent): a typo fix does not regenerate the cards.
    Keep,
    /// The links were removed: the cards are deleted.
    RemoveCards,
    /// The links changed: the old cards, if any, are deleted and the message is converted again.
    Convert,
}

/// Pure core of the decision: the links with a card and the links now in the message.
fn edit_action(cards: &[&str], links: &[&str]) -> EditAction {
    let same = cards.len() == links.len() && cards.iter().all(|card| links.contains(card));
    if same {
        EditAction::Keep
    } else if links.is_empty() {
        EditAction::RemoveCards
    } else {
        EditAction::Convert
    }
}

/// Updates the card when its source message is edited (see the module docs).
pub async fn source_edited(
    ctx: &Context,
    event: &MessageUpdateEvent,
    client: &reqwest::Client,
    config: &Config,
    settings: &SharedSettings,
) {
    // Updates that do not change the content, such as resolving embeds, have no `edited_timestamp`;
    // only real edits are handled (otherwise the first send would convert twice).
    let (Some(content), Some(edited_at)) = (event.content.as_deref(), event.edited_timestamp)
    else {
        return;
    };
    if event.author.as_ref().is_some_and(|author| author.bot)
        || matches!(event.webhook_id, Some(Some(_)))
        || event
            .kind
            .is_some_and(|kind| !matches!(kind, MessageType::Regular | MessageType::InlineReply))
    {
        return;
    }
    // Before the wait below: a slow conversion must not make a real edit look old.
    if !just_edited(edited_at.unix_timestamp()) {
        return;
    }
    // The card is not recorded yet: a lookup would find nothing and the edit would produce a second
    // card.
    if let Some(mut done) = super::mark(event.id, super::Change::Edited) {
        let _ = done.changed().await;
    }
    if too_old(event.id) {
        return;
    }

    let id = event.id;
    let existing = crate::store::blocking(move || crate::store::cards_for_source(id)).await;
    let cards: Vec<&str> = existing
        .iter()
        .map(|card| card.source_url.as_str())
        .collect();
    let action_for = |posts: &[parser::ParsedPost]| {
        let links: Vec<&str> = posts
            .iter()
            .map(|post| post.original_url.as_str())
            .collect();
        edit_action(&cards, &links)
    };
    if action_for(&parser::shared_links(content, &[])) == EditAction::Keep {
        return;
    }

    // The event carries only changed fields; the conversion pipeline needs the full message.
    let mut message = match event.channel_id.message(&ctx.http, event.id).await {
        Ok(message) => message,
        Err(err) => {
            warn!(message = %event.id, "Edited message could not be fetched: {err:?}");
            return;
        }
    };
    if message.author.bot || message.author.id == ctx.cache.current_user().id {
        return;
    }
    // A delayed event must not remove the card of a newer version.
    if message.content != content || message.edited_timestamp != Some(edited_at) {
        return;
    }
    info!(message = %event.id, edited_at = %edited_at, "Source message edited");

    message.guild_id = message.guild_id.or(event.guild_id);
    if message.member.is_none() {
        message.member = event.member.clone().flatten();
    }

    let message_settings = crate::locale::resolve(
        ctx,
        settings,
        message.guild_id,
        message.channel_id,
        Some(message.author.id),
    )
    .await;
    // Again with the server's rules: a link of a switched-off module never had a card.
    let action = action_for(&super::allowed_links(ctx, &message, &message_settings).await);
    if action == EditAction::Keep {
        return;
    }
    for card in &existing {
        if !delete_card(ctx, card.channel_id, card.card_id).await {
            return;
        }
    }
    if action == EditAction::Convert {
        super::enqueue_message(ctx, &message, client, config, &message_settings).await;
    }
}

fn just_edited(edited_at: i64) -> bool {
    crate::utils::unix_secs() as i64 - edited_at <= EDIT_EVENT_DELAY
}

/// `true` if the message is older than [`EDIT_WINDOW`].
fn too_old(message_id: MessageId) -> bool {
    let created_ms = message_id.created_at().unix_timestamp().max(0) as u64 * 1_000;
    crate::utils::unix_millis().saturating_sub(created_ms) > EDIT_WINDOW.as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_only_touch_the_cards_when_the_links_change() {
        let (a, b) = ("https://x.com/a", "https://x.com/b");
        for (cards, links, action) in [
            (vec![], vec![], EditAction::Keep),
            (vec![a], vec![a], EditAction::Keep),
            (vec![a, b], vec![b, a], EditAction::Keep),
            (vec![a], vec![], EditAction::RemoveCards),
            (vec![a], vec![b], EditAction::Convert),
            (vec![a], vec![a, b], EditAction::Convert),
            (vec![], vec![b], EditAction::Convert),
        ] {
            assert_eq!(edit_action(&cards, &links), action, "{cards:?} {links:?}");
        }
    }

    #[test]
    fn a_later_update_of_an_edited_message_is_not_an_edit() {
        let now = crate::utils::unix_secs() as i64;
        assert!(just_edited(now) && just_edited(now - 30));
        assert!(just_edited(now + 5), "clock skew");
        assert!(!just_edited(now - 600));
    }

    #[test]
    fn fresh_snowflake_is_inside_the_edit_window() {
        use crate::utils::DISCORD_EPOCH_MS;
        let now = crate::utils::unix_millis();
        let fresh = MessageId::new((now - DISCORD_EPOCH_MS) << 22);
        assert!(!too_old(fresh));

        let old = MessageId::new((now - DISCORD_EPOCH_MS - 2 * 3_600_000) << 22);
        assert!(too_old(old));
    }
}
