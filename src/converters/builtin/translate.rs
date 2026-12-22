//! Language policy for the automatic translation of X (Twitter) posts.
//!
//! **X's own translation service** does the translating: FxTwitter's language endpoint
//! (`api.fxtwitter.com/i/status/{id}/{lang}`) returns a `translation` field (from X, e.g.
//! `provider: "grok"`). This module only decides which posts are translated; the request is made in
//! the `twitter` module.
//!
//! By default Turkish (`tr`) and English (`en`) posts are left as they are; `/dönüştür` follows the
//! same rule.
//!
//! The language names and notes are Turkish on purpose: they appear on the card.

/// Codes without a definite or translatable language (including X's pseudo languages).
const UNKNOWN_LANGUAGE_CODES: [&str; 7] = ["und", "zxx", "mul", "qme", "qam", "qht", "art"];

/// Simplifies a language code: `tr-TR` / `en_US` → `tr` / `en`; undetermined codes → `None`.
pub fn normalize_language(language: Option<&str>) -> Option<String> {
    let raw = language?.trim();
    if raw.is_empty() {
        return None;
    }
    let primary = raw
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if primary.is_empty()
        || !primary.chars().all(|c| c.is_ascii_alphabetic())
        || UNKNOWN_LANGUAGE_CODES.contains(&primary.as_str())
    {
        return None;
    }
    // Old ISO 639 codes (X still returns `in` for Indonesian).
    let primary = match primary.as_str() {
        "in" => "id".to_string(),
        "iw" => "he".to_string(),
        "ji" => "yi".to_string(),
        _ => primary,
    };
    Some(primary)
}

/// Should the post be translated into the target language?
///
/// Any language other than the target is translated. With the default target `tr`, English posts
/// are **skipped on purpose** (latency policy). Posts in an undetermined language are not
/// translated.
pub fn needs_translation(language: Option<&str>, target: &str) -> bool {
    let target = normalize_language(Some(target));
    match normalize_language(language) {
        Some(lang) => {
            target.as_deref() != Some(lang.as_str())
                && !(target.as_deref() == Some("tr") && lang == "en")
        }
        None => false,
    }
}

/// Common language codes → Turkish language name (for the "…'dan çevrildi" note in the card
/// footer).
///
/// X's `source_lang` gives the BCP-47 primary code (`ja`, `de`, `zh-Hans` → `zh`). No name is
/// **made up** for a code outside the table: the caller shows the raw code.
const TURKISH_LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("ar", "Arapça"),
    ("az", "Azerice"),
    ("be", "Belarusça"),
    ("bg", "Bulgarca"),
    ("bn", "Bengalce"),
    ("bs", "Boşnakça"),
    ("ca", "Katalanca"),
    ("cs", "Çekçe"),
    ("da", "Danca"),
    ("de", "Almanca"),
    ("el", "Yunanca"),
    ("en", "İngilizce"),
    ("es", "İspanyolca"),
    ("et", "Estonca"),
    ("eu", "Baskça"),
    ("fa", "Farsça"),
    ("fi", "Fince"),
    ("fr", "Fransızca"),
    ("ga", "İrlandaca"),
    ("gl", "Galiçyaca"),
    ("he", "İbranice"),
    ("hi", "Hintçe"),
    ("hr", "Hırvatça"),
    ("hu", "Macarca"),
    ("hy", "Ermenice"),
    ("id", "Endonezce"),
    ("is", "İzlandaca"),
    ("it", "İtalyanca"),
    ("ja", "Japonca"),
    ("ka", "Gürcüce"),
    ("kk", "Kazakça"),
    ("km", "Kmerce"),
    ("ko", "Korece"),
    ("ku", "Kürtçe"),
    ("ky", "Kırgızca"),
    ("lo", "Laoca"),
    ("lt", "Litvanca"),
    ("lv", "Letonca"),
    ("mk", "Makedonca"),
    ("ml", "Malayalamca"),
    ("mn", "Moğolca"),
    ("mr", "Marathice"),
    ("ms", "Malayca"),
    ("mt", "Maltaca"),
    ("my", "Birmanca"),
    ("ne", "Nepalce"),
    ("nl", "Felemenkçe"),
    ("no", "Norveççe"),
    ("pa", "Pencapça"),
    ("pl", "Lehçe"),
    ("ps", "Peştuca"),
    ("pt", "Portekizce"),
    ("ro", "Rumence"),
    ("ru", "Rusça"),
    ("si", "Seylanca"),
    ("sk", "Slovakça"),
    ("sl", "Slovence"),
    ("so", "Somalice"),
    ("sq", "Arnavutça"),
    ("sr", "Sırpça"),
    ("sv", "İsveççe"),
    ("sw", "Svahili"),
    ("ta", "Tamilce"),
    ("te", "Teluguca"),
    ("tg", "Tacikçe"),
    ("th", "Tayca"),
    ("tl", "Tagalogca"),
    ("tk", "Türkmence"),
    ("tr", "Türkçe"),
    ("uk", "Ukraynaca"),
    ("ur", "Urduca"),
    ("uz", "Özbekçe"),
    ("vi", "Vietnamca"),
    ("yi", "Yidiş"),
    ("zh", "Çince"),
];

/// Turns a language code into its Turkish name (`ja` → `Japonca`); `None` for an unknown code.
pub fn turkish_language_name(language: &str) -> Option<&'static str> {
    let code = normalize_language(Some(language))?;
    TURKISH_LANGUAGE_NAMES
        .iter()
        .find(|(candidate, _)| *candidate == code)
        .map(|(_, name)| *name)
}

/// Turkish translation note of the card footer: `Japonca'dan çevrildi`.
///
/// Without a source language it is just `Çevrildi`; an unknown code is shown raw, with a suffix
/// that still follows vowel harmony.
pub fn translated_from_note(language: Option<&str>) -> String {
    let Some(raw) = language.map(str::trim).filter(|value| !value.is_empty()) else {
        return "Çevrildi".to_string();
    };
    // No name is made up for an undetermined/invalid code (`und`, `zxx`, `12`): just "Çevrildi".
    let Some(normalized) = normalize_language(Some(raw)) else {
        return "Çevrildi".to_string();
    };
    let label = turkish_language_name(&normalized).unwrap_or(normalized.as_str());
    format!("{label}{} çevrildi", ablative_suffix(label))
}

/// Ablative suffix by Turkish vowel harmony (`-dan/-den`, with an apostrophe): `'dan` if the last
/// vowel is a back vowel (`a ı o u`), `'den` if it is a front vowel (`e i ö ü`).
///
/// Language names end in `…ca`/`…ce`, so these two forms suffice; checking the last vowel also
/// gives unknown raw codes the right suffix.
fn ablative_suffix(word: &str) -> &'static str {
    match word.chars().rev().find_map(turkish_vowel) {
        Some('a' | 'ı' | 'o' | 'u') => "'dan",
        _ => "'den",
    }
}

/// Lowercases a Turkish vowel (including `İ`/`I`); `None` for a consonant.
fn turkish_vowel(ch: char) -> Option<char> {
    match ch.to_lowercase().next()? {
        'a' => Some('a'),
        'e' => Some('e'),
        'ı' => Some('ı'),
        'i' => Some('i'),
        'o' => Some('o'),
        'ö' => Some('ö'),
        'u' => Some('u'),
        'ü' => Some('ü'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes_are_normalized() {
        assert_eq!(normalize_language(Some("TR")).as_deref(), Some("tr"));
        assert_eq!(normalize_language(Some("de-DE")).as_deref(), Some("de"));
        assert_eq!(normalize_language(Some("en_US")).as_deref(), Some("en"));
        assert_eq!(normalize_language(Some("in")).as_deref(), Some("id"));
        assert_eq!(translated_from_note(Some("in")), "Endonezce'den çevrildi");
        assert_eq!(normalize_language(Some("  fr  ")).as_deref(), Some("fr"));
        assert_eq!(normalize_language(Some("ja")).as_deref(), Some("ja"));
    }

    #[test]
    fn undetermined_languages_are_treated_as_unknown() {
        assert_eq!(normalize_language(Some("und")), None);
        assert_eq!(normalize_language(Some("qme")), None);
        assert_eq!(normalize_language(Some("")), None);
        assert_eq!(normalize_language(None), None);
        assert_eq!(normalize_language(Some("12")), None);
    }

    #[test]
    fn only_foreign_languages_need_translation() {
        // Turkish and English posts are left as they are
        assert!(!needs_translation(Some("tr"), "tr"));
        assert!(!needs_translation(Some("en-US"), "en"));
        assert!(!needs_translation(Some("TR"), "tr"));
        assert!(!needs_translation(Some("und"), "tr"));
        assert!(!needs_translation(None, "tr"));
        // Other languages are translated
        assert!(needs_translation(Some("de"), "tr"));
        assert!(needs_translation(Some("ja"), "tr"));
        assert!(needs_translation(Some("ru"), "tr"));
        assert!(needs_translation(Some("ar-SA"), "tr"));
        // With Turkish as the target, English is skipped on purpose.
        assert!(!needs_translation(Some("en"), "tr"));
    }

    #[test]
    fn common_language_codes_have_turkish_names() {
        assert_eq!(turkish_language_name("ja"), Some("Japonca"));
        assert_eq!(turkish_language_name("de-DE"), Some("Almanca"));
        assert_eq!(turkish_language_name("PT"), Some("Portekizce"));
        assert_eq!(turkish_language_name("zh-Hans"), Some("Çince"));
        // No name is made up for an unknown/undetermined code.
        assert_eq!(turkish_language_name("xx"), None);
        assert_eq!(turkish_language_name("und"), None);
    }

    #[test]
    fn translation_note_is_turkish_with_vowel_harmony() {
        assert_eq!(translated_from_note(Some("ja")), "Japonca'dan çevrildi");
        assert_eq!(translated_from_note(Some("de")), "Almanca'dan çevrildi");
        assert_eq!(translated_from_note(Some("pt")), "Portekizce'den çevrildi");
        assert_eq!(translated_from_note(Some("en")), "İngilizce'den çevrildi");
        assert_eq!(translated_from_note(Some("ru")), "Rusça'dan çevrildi");
        assert_eq!(translated_from_note(Some("zh")), "Çince'den çevrildi");
        assert_eq!(translated_from_note(Some("sw")), "Svahili'den çevrildi");
        // Unknown but valid code: shown raw, with a suffix that follows vowel harmony.
        assert_eq!(translated_from_note(Some("xyz")), "xyz'den çevrildi");
        assert_eq!(ablative_suffix("Urdu"), "'dan");
        assert_eq!(ablative_suffix("Kongo"), "'dan");
        assert_eq!(ablative_suffix("Türkü"), "'den");
        assert_eq!(ablative_suffix("Börö"), "'den");
        // Undetermined/empty source: just "Çevrildi".
        assert_eq!(translated_from_note(Some("und")), "Çevrildi");
        assert_eq!(translated_from_note(Some("   ")), "Çevrildi");
        assert_eq!(translated_from_note(None), "Çevrildi");
    }
}
