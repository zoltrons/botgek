//! DM notices about events that need the bot owner's attention.
//!
//! Problems like an expired Instagram cookie or an invalid AI key can go unnoticed for weeks in the
//! log. `notify` sends them to `OWNER_ID` as a DM, once per key within `COOLDOWN`; without
//! `OWNER_ID` nothing happens. The text has no secrets: details go to the log, the DM says only
//! what happened and what to do.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serenity::all::{CreateMessage, Http, UserId};
use tracing::warn;

/// Time before the same notice is sent again.
const COOLDOWN: Duration = Duration::from_secs(6 * 60 * 60);

static SINK: OnceLock<(Arc<Http>, UserId)> = OnceLock::new();
static LAST_SENT: OnceLock<Mutex<HashMap<&'static str, Instant>>> = OnceLock::new();

/// Sets the notification target once (later calls after a reconnect are ignored).
pub fn init(http: Arc<Http>, owner: Option<UserId>) {
    if let Some(owner) = owner {
        let _ = SINK.set((http, owner));
    }
}

/// Sends `text` to the owner as a DM if the cooldown for `key` has passed.
pub fn notify(key: &'static str, text: String) {
    let Some((http, owner)) = SINK.get() else {
        return;
    };
    let mut last = LAST_SENT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !due(&mut last, key, Instant::now()) {
        return;
    }
    drop(last);
    let (http, owner) = (http.clone(), *owner);
    tokio::spawn(async move {
        let sent = match owner.create_dm_channel(&http).await {
            Ok(channel) => channel
                .send_message(&http, CreateMessage::new().content(text))
                .await
                .map(|_| ()),
            Err(err) => Err(err),
        };
        if let Err(err) = sent {
            warn!("Notice DM to the owner could not be sent: {err}");
        }
    });
}

/// If the cooldown has passed, records the time and returns `true`.
fn due(last: &mut HashMap<&'static str, Instant>, key: &'static str, now: Instant) -> bool {
    if last
        .get(key)
        .is_some_and(|sent| now.duration_since(*sent) < COOLDOWN)
    {
        return false;
    }
    last.insert(key, now);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_key_is_sent_once_per_cooldown() {
        let mut last = HashMap::new();
        let start = Instant::now();
        assert!(due(&mut last, "a", start));
        assert!(!due(&mut last, "a", start + Duration::from_secs(60)));
        assert!(due(&mut last, "b", start + Duration::from_secs(60)));
        assert!(due(&mut last, "a", start + COOLDOWN));
    }
}
