//! Short-lived post cache.
//!
//! When a link is shared again within a short time (or in another channel) no network request is
//! made. Entries expire by an `Instant`-based TTL and the size is bounded.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use moka::Expiry;
use moka::notification::RemovalCause;
use moka::sync::Cache;

use super::BuiltinPost;

/// How long post data stays cached (metrics are not updated within this time).
const TTL: Duration = Duration::from_secs(600);
/// Platforms that hardly ever change and whose media have no expiring signature (film/track pages)
/// are kept longer:
/// the data phase of a repeated link takes 0 ms.
const STABLE_TTL: Duration = Duration::from_secs(3600);
/// Maximum cached posts.
const MAX_ENTRIES: u64 = 512;
/// How long a failed fetch is remembered.
const FAILURE_TTL: Duration = Duration::from_secs(30);

struct PostExpiry;

impl PostExpiry {
    fn ttl(value: &BuiltinPost) -> Duration {
        use crate::converters::parser::Platform;
        match value.platform {
            Platform::Letterboxd | Platform::Spotify => STABLE_TTL,
            _ => TTL,
        }
    }
}

impl Expiry<String, Arc<BuiltinPost>> for PostExpiry {
    fn expire_after_create(
        &self,
        _key: &String,
        value: &Arc<BuiltinPost>,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(Self::ttl(value))
    }

    fn expire_after_update(
        &self,
        _key: &String,
        value: &Arc<BuiltinPost>,
        _updated_at: Instant,
        _duration_until_expiry: Option<Duration>,
    ) -> Option<Duration> {
        Some(Self::ttl(value))
    }
}

static CACHE: LazyLock<Cache<String, Arc<BuiltinPost>>> = LazyLock::new(|| {
    Cache::builder()
        .max_capacity(MAX_ENTRIES)
        .expire_after(PostExpiry)
        .eviction_listener(|_, _, cause| match cause {
            RemovalCause::Expired => {
                crate::telemetry::cache(
                    crate::telemetry::CacheKind::Post,
                    crate::telemetry::Cache::Expired,
                );
            }
            RemovalCause::Size => {
                crate::telemetry::cache(
                    crate::telemetry::CacheKind::Post,
                    crate::telemetry::Cache::Evict,
                );
            }
            _ => {}
        })
        .build()
});

static FAILURES: LazyLock<Cache<String, String>> = LazyLock::new(|| {
    Cache::builder()
        .max_capacity(MAX_ENTRIES)
        .time_to_live(FAILURE_TTL)
        .build()
});

/// Returns a cached post (deleting it if expired).
pub fn get(key: &str) -> Option<Arc<BuiltinPost>> {
    if let Some(post) = CACHE.get(key) {
        crate::telemetry::cache(
            crate::telemetry::CacheKind::Post,
            crate::telemetry::Cache::Hit,
        );
        Some(post)
    } else {
        crate::telemetry::cache(
            crate::telemetry::CacheKind::Post,
            crate::telemetry::Cache::Miss,
        );
        None
    }
}

/// Caches a post; beyond the limit, expired and the oldest entries are dropped.
pub fn put(key: String, post: Arc<BuiltinPost>) {
    crate::telemetry::cache(
        crate::telemetry::CacheKind::Post,
        crate::telemetry::Cache::Put,
    );
    CACHE.insert(key, post);
}

/// Error text of a key that failed recently.
pub fn recent_failure(key: &str) -> Option<String> {
    let reason = FAILURES.get(key)?;
    crate::telemetry::cache(
        crate::telemetry::CacheKind::Post,
        crate::telemetry::Cache::NegativeHit,
    );
    Some(reason)
}

/// Remembers a failed fetch for a short time (bounded).
pub fn put_failure(key: String, reason: String) {
    FAILURES.insert(key, reason);
}

/// Deletes the success and failure entries of a key, so Apps → Yenile fetches fresh data.
pub fn forget(key: &str) {
    CACHE.invalidate(key);
    FAILURES.invalidate(key);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::converters::builtin::Author;
    use crate::converters::parser::Platform;

    fn post() -> BuiltinPost {
        BuiltinPost::new(
            Platform::Twitter,
            "https://x.com/user/status/1",
            Author::new("Ad", "user"),
        )
    }

    #[test]
    fn cached_posts_are_returned_until_they_expire() {
        let key = "test-key-webui".to_string();
        assert!(get(&key).is_none());

        put(key.clone(), Arc::new(post()));
        assert!(get(&key).is_some());

        // Another key is unaffected
        assert!(get("baska-anahtar").is_none());

        // The same key can be refreshed
        put(key.clone(), Arc::new(post()));
        assert!(get(&key).is_some());
    }
}
