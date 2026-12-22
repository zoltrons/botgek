//! Letterboxd follow feed: polls the RSS feeds of followed accounts and posts new diary entries
//! (watches/reviews) to the following channels as classic embed cards.
//!
//! Rate: feeds are fetched one by one, at least [`REQUEST_GAP`] apart, so the request rate stays
//! constant whatever the number of follows. Each account is polled at most once per [`MIN_ROUND`];
//! with more accounts the round gets longer by itself. Letterboxd does not cache RSS (`no-store`)
//! and sends no rate limit headers; no 429 was seen at ~2.3 requests/s. On 429/403/503 the gap
//! doubles (up to [`MAX_GAP`]) and halves on success. A skipped round loses nothing: the last entry
//! sent is stored per channel.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serenity::all::{Cache, ChannelId};
use tracing::{debug, info, warn};

use crate::converters::builtin::letterboxd::{self, DiaryEntry, DiaryError};
use crate::converters::builtin::raw::{self, DiscordError};
use crate::locale::{self, Lang};
use crate::settings::SharedSettings;
use crate::store::{self, LetterboxdFollow};

/// Minimum time between two RSS requests (less than half of the measured safe rate).
const REQUEST_GAP: Duration = Duration::from_secs(1);
/// Maximum request gap when backing off.
const MAX_GAP: Duration = Duration::from_secs(60);
/// Minimum time between two polls of an account.
const MIN_ROUND: Duration = Duration::from_secs(30);
/// Maximum entries sent to a channel in one round after a long pause (outage, backoff).
const MAX_POSTS_PER_ROUND: usize = 5;

/// Last entries that were sent but could not be written to the database (e.g. disk full). Without
/// them the same entry would be sent every round.
type Unsaved = HashMap<(ChannelId, String), u64>;

/// Starts the polling loop in the background (once per process).
pub fn spawn(client: reqwest::Client, token: String, settings: SharedSettings, cache: Arc<Cache>) {
    tokio::spawn(async move {
        info!("Letterboxd follow feed started");
        let mut gap = REQUEST_GAP;
        let mut unsaved = Unsaved::new();
        // The gateway fills the cache first: without the server's locale a card would be English.
        tokio::time::sleep(MIN_ROUND).await;
        loop {
            let started = tokio::time::Instant::now();
            let follows = store::blocking(|| store::letterboxd_follows(None)).await;
            // The query is sorted by username: channels of the same account are consecutive.
            for subs in follows.chunk_by(|a, b| a.username == b.username) {
                let user = &subs[0].username;
                match letterboxd::diary(&client, user).await {
                    Ok(entries) => {
                        gap = (gap / 2).max(REQUEST_GAP);
                        for sub in subs {
                            let lang = locale::of_server(&settings, &cache, sub.guild_id).await;
                            deliver(&client, &token, sub, &entries, &mut unsaved, lang).await;
                        }
                    }
                    Err(DiaryError::Throttled) => {
                        gap = (gap * 2).min(MAX_GAP);
                        warn!(
                            gap_secs = gap.as_secs(),
                            "Letterboxd feed slowed down (rate limit)"
                        );
                    }
                    Err(DiaryError::NotFound) => debug!("No such Letterboxd account: {user}"),
                    Err(DiaryError::Failed(reason)) => {
                        debug!("Letterboxd feed could not be read ({user}): {reason}");
                    }
                }
                tokio::time::sleep(gap).await;
            }
            tokio::time::sleep_until(started + MIN_ROUND).await;
        }
    });
}

/// Entries after `last`, oldest first; at most the latest [`MAX_POSTS_PER_ROUND`].
fn unseen(entries: &[DiaryEntry], last: u64) -> Vec<&DiaryEntry> {
    let mut new: Vec<&DiaryEntry> = entries.iter().filter(|entry| entry.id > last).collect();
    new.sort_by_key(|entry| entry.id);
    new.split_off(new.len().saturating_sub(MAX_POSTS_PER_ROUND))
}

/// Last entry sent to the channel: from the database, or from memory if the write failed.
fn last_sent(sub: &LetterboxdFollow, unsaved: &Unsaved) -> u64 {
    let key = (sub.channel_id, sub.username.clone());
    unsaved
        .get(&key)
        .map_or(sub.last_entry, |sent| sub.last_entry.max(*sent))
}

async fn deliver(
    client: &reqwest::Client,
    token: &str,
    sub: &LetterboxdFollow,
    entries: &[DiaryEntry],
    unsaved: &mut Unsaved,
    lang: Lang,
) {
    let mut seen = last_sent(sub, unsaved);
    let new = unseen(entries, seen);
    let Some(newest) = new.last().map(|entry| entry.id) else {
        return;
    };
    let mut gone = false;
    for entry in new {
        let result = raw::send_channel_message(
            client,
            token,
            sub.channel_id,
            &entry.message(client, lang).await,
            &[],
        )
        .await;
        if let Err(err) = &result {
            warn!(
                channel = %sub.channel_id,
                user = %sub.username,
                "Letterboxd entry could not be sent to the channel: {err}"
            );
        }
        gone = channel_gone(result.as_ref().err());
        let (next, stop) = after_send(result.err().as_ref(), seen, entry.id, newest);
        // Persist the progress before the next network call.
        if !gone && next > seen {
            let (channel, user) = (sub.channel_id, sub.username.clone());
            let saved =
                store::blocking(move || store::set_letterboxd_last_entry(channel, &user, next))
                    .await;
            let key = (channel, sub.username.clone());
            if saved {
                unsaved.remove(&key);
            } else {
                unsaved.insert(key, next);
            }
            seen = next;
        }
        if stop {
            break;
        }
    }
    // The channel was deleted (404): a leftover follow would be polled every round, fill the server
    // limit and could no longer be removed with `/letterboxd unfollow` in that channel.
    if gone {
        let (channel, user) = (sub.channel_id, sub.username.clone());
        store::blocking(move || store::unfollow_letterboxd(channel, &user)).await;
        info!(channel = %sub.channel_id, user = %sub.username, "Channel gone; Letterboxd follow removed");
    }
}

/// Was the channel deleted? 403 does not count: the permission may be missing only temporarily.
fn channel_gone(err: Option<&DiscordError>) -> bool {
    matches!(err, Some(DiscordError::Rejected(404)))
}

/// New last entry of the channel after a send, and whether the round should stop.
fn after_send(err: Option<&DiscordError>, seen: u64, id: u64, newest: u64) -> (u64, bool) {
    match err {
        // An unknown outcome is not sent again: the card could appear twice. A 400 rejects only
        // this entry's body: it is skipped and newer ones are still sent.
        None
        | Some(
            DiscordError::Ambiguous | DiscordError::InvalidPayload | DiscordError::Rejected(400),
        ) => (id, false),
        // The channel is gone or access is missing: pending entries are skipped, not retried every
        // round.
        Some(DiscordError::Rejected(_)) => (newest, true),
        // Temporary (rate limit, Discord unreachable): the rest is tried in the next round.
        Some(_) => (seen, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64) -> DiaryEntry {
        DiaryEntry::stub(id)
    }

    #[test]
    fn unseen_keeps_newest_entries_oldest_first() {
        let entries: Vec<DiaryEntry> = (1..=9).rev().map(entry).collect();
        let ids: Vec<u64> = unseen(&entries, 2).iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![5, 6, 7, 8, 9]);
        assert!(unseen(&entries, 9).is_empty());
    }

    #[test]
    fn unsaved_progress_is_not_sent_again() {
        let sub = LetterboxdFollow {
            guild_id: serenity::all::GuildId::new(1),
            channel_id: ChannelId::new(1),
            username: "ana".to_string(),
            last_entry: 5,
        };
        let entries: Vec<DiaryEntry> = (1..=7).map(entry).collect();
        let mut unsaved = Unsaved::new();
        assert_eq!(unseen(&entries, last_sent(&sub, &unsaved)).len(), 2);
        unsaved.insert((ChannelId::new(1), "ana".to_string()), 7);
        assert!(unseen(&entries, last_sent(&sub, &unsaved)).is_empty());
    }

    #[test]
    fn send_outcome_advances_skips_or_retries() {
        assert_eq!(after_send(None, 1, 2, 5), (2, false));
        assert_eq!(
            after_send(Some(&DiscordError::Ambiguous), 1, 2, 5),
            (2, false)
        );
        assert_eq!(
            after_send(Some(&DiscordError::Rejected(403)), 1, 2, 5),
            (5, true)
        );
        assert_eq!(
            after_send(Some(&DiscordError::Rejected(400)), 1, 2, 5),
            (2, false)
        );
        assert_eq!(
            after_send(Some(&DiscordError::Unavailable), 1, 2, 5),
            (1, true)
        );
        let limited = DiscordError::RateLimited(Duration::from_secs(1));
        assert_eq!(after_send(Some(&limited), 1, 2, 5), (1, true));

        assert!(channel_gone(Some(&DiscordError::Rejected(404))));
        assert!(!channel_gone(Some(&DiscordError::Rejected(403))));
        assert!(!channel_gone(None));
    }
}
