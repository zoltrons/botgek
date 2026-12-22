//! Shared entry/exit point of command interactions: hook logs, panic protection and the fixed error
//! text for the user.
//!
//! Every interaction runs in its own task. If the task panics, the `JoinError` is read here, the
//! panic is logged and counted, and the user gets a short hidden (ephemeral) notice instead of
//! "interaction failed".

use std::any::Any;
use std::time::Duration;

use serenity::all::{Context, Interaction, UserId};
use tracing::{debug, error, info, warn};

use crate::locale::Lang;

/// Fixed text shown to the user after a panic; the panic details go only to the log.
fn failure_message(locale: &str) -> &'static str {
    Lang::from_locale(locale).pick(
        "Bir şeyler ters gitti; biraz sonra tekrar dene.",
        "Something went wrong. Try again in a moment.",
    )
}

/// User and Discord client language of an interaction.
pub fn user_locale(interaction: &Interaction) -> Option<(UserId, &str)> {
    match interaction {
        Interaction::Command(command) => Some((command.user.id, &command.locale)),
        Interaction::Component(component) => Some((component.user.id, &component.locale)),
        Interaction::Modal(modal) => Some((modal.user.id, &modal.locale)),
        _ => None,
    }
}

/// Short name and type of an interaction for the logs. Component/modal ids can contain game state,
/// so only the first part (`fun`, `spotify`...) is used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    pub kind: &'static str,
    pub name: String,
}

/// Label of the interaction; `None` for anything but commands, components and modals (ping,
/// autocomplete).
pub fn label(interaction: &Interaction) -> Option<Label> {
    Some(match interaction {
        Interaction::Command(command) => Label {
            kind: "command",
            name: command.data.name.clone(),
        },
        Interaction::Component(component) => Label {
            kind: "component",
            name: custom_id_head(&component.data.custom_id),
        },
        Interaction::Modal(modal) => Label {
            kind: "modal",
            name: custom_id_head(&modal.data.custom_id),
        },
        _ => return None,
    })
}

fn custom_id_head(custom_id: &str) -> String {
    custom_id.split(':').next().unwrap_or_default().to_string()
}

/// Result of a handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Panicked(String),
    Cancelled,
}

/// Runs before the command.
pub fn pre_command(label: &Label) {
    debug!(kind = label.kind, command = %label.name, "Handling interaction");
}

/// Runs after the command, whether it succeeded or failed.
pub fn post_command(label: &Label, outcome: &Outcome, elapsed: Duration) {
    let elapsed_ms = elapsed.as_millis() as u64;
    match outcome {
        Outcome::Completed => {
            info!(kind = label.kind, command = %label.name, elapsed_ms, "Interaction finished");
        }
        Outcome::Panicked(reason) => {
            crate::telemetry::COMMAND_PANICS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            error!(
                kind = label.kind, command = %label.name, elapsed_ms,
                "Interaction handler panicked: {reason}"
            );
        }
        Outcome::Cancelled => {
            warn!(kind = label.kind, command = %label.name, elapsed_ms, "Interaction task was cancelled");
        }
    }
}

/// Turns a panic payload into readable text.
pub fn panic_reason(payload: Box<dyn Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(text) => *text,
        Err(payload) => match payload.downcast::<&'static str>() {
            Ok(text) => (*text).to_string(),
            Err(_) => "unknown panic payload".to_string(),
        },
    }
}

/// Tells the user about the error: as the first response if the interaction is unanswered,
/// otherwise (including deferred) as a hidden follow-up; if both fail it is only logged.
pub async fn notify_failure(ctx: &Context, interaction: &Interaction) {
    let (id, token) = match interaction {
        Interaction::Command(command) => (command.id, command.token.as_str()),
        Interaction::Component(component) => (component.id, component.token.as_str()),
        Interaction::Modal(modal) => (modal.id, modal.token.as_str()),
        _ => return,
    };
    let message = user_locale(interaction).map_or("", |(_, locale)| failure_message(locale));
    let initial = serde_json::json!({
        "type": 4,
        "data": { "content": message, "flags": 64 },
    });
    if ctx
        .http
        .create_interaction_response(id, token, &initial, Vec::new())
        .await
        .is_ok()
    {
        return;
    }
    let followup = serde_json::json!({ "content": message, "flags": 64 });
    if let Err(err) = ctx
        .http
        .create_followup_message(token, &followup, Vec::new())
        .await
    {
        warn!(interaction = %id, "Error notice could not be sent: {err:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_ids_keep_only_the_prefix() {
        assert_eq!(custom_id_head("fun:duel:123:456"), "fun");
        assert_eq!(custom_id_head("spotify"), "spotify");
        assert_eq!(custom_id_head(""), "");
    }

    #[test]
    fn panic_payloads_are_readable() {
        assert_eq!(panic_reason(Box::new("bad")), "bad");
        assert_eq!(panic_reason(Box::new(String::from("bad2"))), "bad2");
        assert_eq!(panic_reason(Box::new(42_u8)), "unknown panic payload");
    }
}
