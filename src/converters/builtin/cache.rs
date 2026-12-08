//! Kısa ömürlü gönderi önbelleği.
//!
//! Aynı link kısa süre içinde tekrar paylaşıldığında (veya aynı gönderi başka bir kanalda
//! tekrar yazıldığında) ağ isteği hiç yapılmaz: dönüşüm anında tamamlanır. Önbellek
//! `Instant` tabanlı TTL ile temizlenir ve boyutu sınırlıdır.

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use moka::Expiry;
use moka::notification::RemovalCause;
use moka::sync::Cache;

use super::BuiltinPost;

/// Gönderi verisinin önbellekte kalma süresi (metrikler bu süre içinde güncellenmez).
const TTL: Duration = Duration::from_secs(600);
/// Neredeyse hiç değişmeyen ve medyası süreli imza taşımayan platformlar (film/parça sayfası)
/// daha uzun tutulur: tekrar paylaşılan bağlantıda veri fazı 0 ms olur.
const STABLE_TTL: Duration = Duration::from_secs(3600);
/// Önbellekte tutulacak en fazla gönderi sayısı.
const MAX_ENTRIES: u64 = 512;
/// Başarısız çekimin hatırlanma süresi.
const FAILURE_TTL: Duration = Duration::from_secs(30);

struct PostExpiry;

impl PostExpiry {
    fn ttl(value: &BuiltinPost) -> Duration {
        use crate::converters::parser::Platform;
        match value.platform {
            // YouTube: her yeniden çekim videoyu Zipline'a tekrar yükler.
            Platform::Letterboxd | Platform::Spotify | Platform::YouTube => STABLE_TTL,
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

/// Önbellekten gönderiyi döndürür (süresi dolmuşsa siler).
pub async fn get(key: &str) -> Option<Arc<BuiltinPost>> {
    match CACHE.get(key) {
        Some(post) => {
            crate::telemetry::cache(
                crate::telemetry::CacheKind::Post,
                crate::telemetry::Cache::Hit,
            );
            Some(post)
        }
        None => {
            crate::telemetry::cache(
                crate::telemetry::CacheKind::Post,
                crate::telemetry::Cache::Miss,
            );
            None
        }
    }
}

/// Gönderiyi önbelleğe yazar; sınır aşılırsa süresi dolanlar ve en eski girdiler atılır.
pub async fn put(key: String, post: Arc<BuiltinPost>) {
    crate::telemetry::cache(
        crate::telemetry::CacheKind::Post,
        crate::telemetry::Cache::Put,
    );
    CACHE.insert(key, post);
}

/// Yakın zamanda başarısız olmuş anahtarın hata metnini döndürür.
pub async fn recent_failure(key: &str) -> Option<String> {
    let reason = FAILURES.get(key)?;
    crate::telemetry::cache(
        crate::telemetry::CacheKind::Post,
        crate::telemetry::Cache::NegativeHit,
    );
    Some(reason)
}

/// Başarısız çekimi kısa süre için kaydeder (boyut sınırlı).
pub async fn put_failure(key: String, reason: String) {
    FAILURES.insert(key, reason);
}

/// Anahtarın başarılı ve başarısız kaydını siler: Apps → Yenile güncel veriyle yeniden çeksin.
pub async fn forget(key: &str) {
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
            "https://x.com/kullanici/status/1",
            Author::new("Ad", "kullanici"),
        )
    }

    #[tokio::test]
    async fn cached_posts_are_returned_until_they_expire() {
        let key = "test-key-webui".to_string();
        assert!(get(&key).await.is_none());

        put(key.clone(), Arc::new(post())).await;
        assert!(get(&key).await.is_some());

        // Farklı anahtar etkilenmez
        assert!(get("baska-anahtar").await.is_none());

        // Aynı anahtar tazelenebilir
        put(key.clone(), Arc::new(post())).await;
        assert!(get(&key).await.is_some());
    }
}
