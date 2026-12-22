//! The bot's status in Discord: `/help · 4 servers · 1.2K links`. Everyone sees the same text, so it
//! is English.

use std::sync::Arc;
use std::time::Duration;

use serenity::all::{ActivityData, Cache, ShardManager};

use crate::converters::builtin::render::format_count;

/// Presence updates are rate limited by Discord; the numbers need no faster refresh.
const REFRESH: Duration = Duration::from_secs(5 * 60);
/// The gateway connects first; a shard that is not up yet gets the status one round later.
const FIRST_WAIT: Duration = Duration::from_secs(15);

/// Keeps the status of all shards current. It is sent again every round, because a restarted shard
/// starts without one.
pub fn spawn(shards: Arc<ShardManager>, cache: Arc<Cache>) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_WAIT).await;
        loop {
            // Servers that are still loading or in an outage count too.
            let servers = cache.guild_count() + cache.unavailable_guilds().len();
            let links = crate::store::blocking(crate::store::converted_links).await;
            let activity = ActivityData::custom(status(servers as u64, links));
            for runner in shards.runners.lock().await.values() {
                runner.runner_tx.set_activity(Some(activity.clone()));
            }
            tokio::time::sleep(REFRESH).await;
        }
    });
}

fn status(servers: u64, links: u64) -> String {
    let part = |count: u64, noun: &str| {
        let plural = if count == 1 { "" } else { "s" };
        format!("{} {noun}{plural}", format_count(count))
    };
    format!(
        "/help · {} · {}",
        part(servers, "server"),
        part(links, "link")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_naturally() {
        assert_eq!(status(1, 1), "/help · 1 server · 1 link");
        assert_eq!(status(4, 1_234), "/help · 4 servers · 1.2K links");
    }
}
