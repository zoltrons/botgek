//! Bot sahibinin müdahalesini gerektiren olaylar için DM bildirimi.
//!
//! Süresi dolmuş Instagram çerezi ya da geçersiz AI anahtarı gibi sorunlar yalnızca loga
//! yazılınca haftalarca fark edilmeyebilir. `notify` bunları `OWNER_ID`'ye DM olarak iletir.
//! Aynı anahtar `COOLDOWN` içinde bir kez gönderilir; `OWNER_ID` yoksa hiçbir şey yapılmaz.
//! Metin sır içermez: ayrıntı loga yazılır, DM yalnızca ne olduğunu ve ne yapılacağını söyler.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serenity::all::{CreateMessage, Http, UserId};
use tracing::warn;

/// Aynı uyarının yeniden gönderilmesi için geçmesi gereken süre.
const COOLDOWN: Duration = Duration::from_secs(6 * 60 * 60);

static SINK: OnceLock<(Arc<Http>, UserId)> = OnceLock::new();
static LAST_SENT: OnceLock<Mutex<HashMap<&'static str, Instant>>> = OnceLock::new();

/// Bildirim hedefini bir kez kurar (bağlantı tekrarlanınca sonraki çağrılar yok sayılır).
pub fn init(http: Arc<Http>, owner: Option<UserId>) {
    if let Some(owner) = owner {
        let _ = SINK.set((http, owner));
    }
}

/// `key` için soğuma süresi dolduysa sahibe `text`'i DM olarak gönderir.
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
            warn!("Sahibe uyarı DM'i gönderilemedi: {err}");
        }
    });
}

/// Soğuma süresi dolduysa zamanı kaydedip `true` döner.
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
