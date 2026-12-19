pub mod mentions;

use std::time::{SystemTime, UNIX_EPOCH};

/// Discord rejects any message whose content exceeds this many characters.
pub const DISCORD_CONTENT_LIMIT: usize = 2000;

/// Discord snowflake epoch (2015-01-01T00:00:00Z), milisaniye cinsinden.
pub const DISCORD_EPOCH_MS: u64 = 1_420_070_400_000;

/// Gizli değerlerin (`ADMIN_TOKEN`, `MCP_TOKEN`) en büyük uzunluğu.
pub const MAX_SECRET_LEN: usize = 512;

/// Yönetici/MCP tokenı kuralı: 32–512 karakter, baş/son boşluk yok.
pub fn valid_secret(token: &str) -> bool {
    (32..=MAX_SECRET_LEN).contains(&token.len()) && token.trim() == token
}

/// `bytes` rastgele bayttan küçük harfli onaltılık dize (işletim sistemi rastgeleliği).
pub fn random_hex(bytes: usize) -> Result<String, getrandom::Error> {
    use std::fmt::Write as _;
    let mut random = vec![0u8; bytes];
    getrandom::fill(&mut random)?;
    Ok(random
        .iter()
        .fold(String::with_capacity(bytes * 2), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        }))
}

/// `secret` ile `candidate`'i hem içerikten hem uzunluktan bağımsız sabit sürede karşılaştırır.
///
/// 512 bayta kadar olan değerler sabit boyutlu tamponda karşılaştırılarak uzunluk sızıntısı önlenir;
/// daha uzun değerlerde tam dilim sabit zamanlı karşılaştırılır (kesme kaynaklı yanlış pozitif olmaz).
pub fn secret_matches(secret: &str, candidate: &str) -> bool {
    use subtle::ConstantTimeEq;
    let (secret, candidate) = (secret.as_bytes(), candidate.as_bytes());
    if secret.len() > MAX_SECRET_LEN || candidate.len() > MAX_SECRET_LEN {
        return bool::from(secret.ct_eq(candidate));
    }
    fn padded(value: &[u8]) -> [u8; MAX_SECRET_LEN] {
        let mut buffer = [0u8; MAX_SECRET_LEN];
        buffer[..value.len()].copy_from_slice(value);
        buffer
    }
    let same_length = (secret.len() as u64).ct_eq(&(candidate.len() as u64));
    let same_bytes = padded(secret).ct_eq(&padded(candidate));
    bool::from(same_length & same_bytes)
}

/// Şu anki Unix zamanı (milisaniye). Sistem saati 1970'ten gerideyse 0 döner.
pub fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// Şu anki Unix zamanı (saniye). Sistem saati 1970'ten gerideyse 0 döner.
pub fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

/// Standart (dolgulu) base64 kodlayıcı (`base64` crate).
pub fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Akışlı HTTP yanıt gövdesini `max_bytes` sınırında bayt olarak okur; `Content-Length` veya
/// okunan bayt sınırı aşarsa `Err` döner.
pub async fn read_limited_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = response.content_length()
        && len > max_bytes as u64
    {
        return Err(format!("yanıt boyutu sınırı aşıyor ({len} > {max_bytes})"));
    }
    let cap = response
        .content_length()
        .and_then(|n| usize::try_from(n).ok())
        .map_or(0, |n| n.min(max_bytes));
    let mut body = Vec::with_capacity(cap);
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("yanıt boyutu sınırı aşıyor (>{max_bytes})"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Metni `max` **karaktere** (bayta değil, `char` sınırında) kısaltır; kısaltıldıysa sonuna
/// `…` ekler.
///
/// Hızlı yol: bayt uzunluğu sınırı aşmıyorsa hiç tarama yapılmaz (karakter sayısı bayt
/// sayısından büyük olamaz) — kart bileşenleri her gönderimde bu fonksiyondan geçtiği için
/// asıl kazanç buradadır. Kısaltma yolunda metin **tek geçişte** (`char_indices`) kesilir.
pub fn truncate_chars(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.len() <= max || text.chars().count() <= max {
        return text.to_string();
    }
    let cut = text
        .char_indices()
        .nth(max - 1)
        .map_or(text.len(), |(index, _)| index);
    let mut out = text[..cut].to_string();
    // Sondaki boşlukları at, kesildiğini `…` ile belli et (toplam uzunluk `max`'ı aşmaz).
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(truncate_chars("merhaba", 2000), "merhaba");
        assert_eq!(truncate_chars("", 10), "");
    }

    #[test]
    fn long_text_is_truncated_to_limit() {
        let result = truncate_chars(&"a".repeat(2500), 2000);
        assert_eq!(result.chars().count(), 2000);
        assert!(result.ends_with('…'));
    }

    #[test]
    fn truncation_never_splits_a_multibyte_char() {
        // "é" is two bytes; cutting by bytes here would panic or emit invalid UTF-8
        let result = truncate_chars(&"é".repeat(3000), 2000);
        assert_eq!(result.chars().count(), 2000);
        assert!(result.starts_with("ééé"));
    }

    #[test]
    fn truncation_does_not_end_on_trailing_whitespace() {
        assert_eq!(truncate_chars("abc  def", 5), "abc…");
    }
}
