use serenity::all::{CreateAllowedMentions, Message, UserId};

/// Notifies only the people mentioned in the original message. The sharer gets no needless ping,
/// even if their name (@user) is in the message.
pub fn build_selective_allowed_mentions(original_msg: &Message) -> CreateAllowedMentions {
    // Discord accepts at most 100 ids in `allowed_mentions.users`; more would reject the whole
    // message with 400.
    let mentioned_user_ids: Vec<UserId> = original_msg
        .mentions
        .iter()
        .map(|u| u.id)
        .take(100)
        .collect();

    CreateAllowedMentions::new()
        .empty_users()
        .users(mentioned_user_ids)
        .empty_roles()
        .everyone(false)
        .replied_user(true)
}
