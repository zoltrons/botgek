//! Language policy for the automatic translation of X (Twitter) posts.
//!
//! **X's own translation service** does the translating: FxTwitter's language endpoint
//! (`api.fxtwitter.com/i/status/{id}/{lang}`) returns a `translation` field (from X, e.g.
//! `provider: "grok"`). This module only decides which posts are translated; the request is made in
//! the `twitter` module.
//!
//! Posts in the target language and in the languages a server excluded (`translation_skip`) are left
//! as they are; the convert command follows the same rule.

use crate::locale::Lang;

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
/// Any language other than the target and the languages in `skip` is translated. Posts in an
/// undetermined language are not translated.
pub fn needs_translation(language: Option<&str>, target: &str, skip: &[String]) -> bool {
    let target = normalize_language(Some(target));
    normalize_language(language)
        .is_some_and(|lang| target.as_deref() != Some(lang.as_str()) && !skip.contains(&lang))
}

/// Common language codes → Turkish and English language name (for the "…'dan çevrildi" note in the card
/// footer).
///
/// X's `source_lang` gives the BCP-47 primary code (`ja`, `de`, `zh-Hans` → `zh`). No name is
/// **made up** for a code outside the table: the caller shows the raw code.
const LANGUAGE_NAMES: &[(&str, &str, &str)] = &[
    ("ar", "Arapça", "Arabic"),
    ("az", "Azerice", "Azerbaijani"),
    ("be", "Belarusça", "Belarusian"),
    ("bg", "Bulgarca", "Bulgarian"),
    ("bn", "Bengalce", "Bengali"),
    ("bs", "Boşnakça", "Bosnian"),
    ("ca", "Katalanca", "Catalan"),
    ("cs", "Çekçe", "Czech"),
    ("da", "Danca", "Danish"),
    ("de", "Almanca", "German"),
    ("el", "Yunanca", "Greek"),
    ("en", "İngilizce", "English"),
    ("es", "İspanyolca", "Spanish"),
    ("et", "Estonca", "Estonian"),
    ("eu", "Baskça", "Basque"),
    ("fa", "Farsça", "Persian"),
    ("fi", "Fince", "Finnish"),
    ("fr", "Fransızca", "French"),
    ("ga", "İrlandaca", "Irish"),
    ("gl", "Galiçyaca", "Galician"),
    ("he", "İbranice", "Hebrew"),
    ("hi", "Hintçe", "Hindi"),
    ("hr", "Hırvatça", "Croatian"),
    ("hu", "Macarca", "Hungarian"),
    ("hy", "Ermenice", "Armenian"),
    ("id", "Endonezce", "Indonesian"),
    ("is", "İzlandaca", "Icelandic"),
    ("it", "İtalyanca", "Italian"),
    ("ja", "Japonca", "Japanese"),
    ("ka", "Gürcüce", "Georgian"),
    ("kk", "Kazakça", "Kazakh"),
    ("km", "Kmerce", "Khmer"),
    ("ko", "Korece", "Korean"),
    ("ku", "Kürtçe", "Kurdish"),
    ("ky", "Kırgızca", "Kyrgyz"),
    ("lo", "Laoca", "Lao"),
    ("lt", "Litvanca", "Lithuanian"),
    ("lv", "Letonca", "Latvian"),
    ("mk", "Makedonca", "Macedonian"),
    ("ml", "Malayalamca", "Malayalam"),
    ("mn", "Moğolca", "Mongolian"),
    ("mr", "Marathice", "Marathi"),
    ("ms", "Malayca", "Malay"),
    ("mt", "Maltaca", "Maltese"),
    ("my", "Birmanca", "Burmese"),
    ("ne", "Nepalce", "Nepali"),
    ("nl", "Felemenkçe", "Dutch"),
    ("no", "Norveççe", "Norwegian"),
    ("pa", "Pencapça", "Punjabi"),
    ("pl", "Lehçe", "Polish"),
    ("ps", "Peştuca", "Pashto"),
    ("pt", "Portekizce", "Portuguese"),
    ("ro", "Rumence", "Romanian"),
    ("ru", "Rusça", "Russian"),
    ("si", "Seylanca", "Sinhala"),
    ("sk", "Slovakça", "Slovak"),
    ("sl", "Slovence", "Slovenian"),
    ("so", "Somalice", "Somali"),
    ("sq", "Arnavutça", "Albanian"),
    ("sr", "Sırpça", "Serbian"),
    ("sv", "İsveççe", "Swedish"),
    ("sw", "Svahili", "Swahili"),
    ("ta", "Tamilce", "Tamil"),
    ("te", "Teluguca", "Telugu"),
    ("tg", "Tacikçe", "Tajik"),
    ("th", "Tayca", "Thai"),
    ("tl", "Tagalogca", "Tagalog"),
    ("tk", "Türkmence", "Turkmen"),
    ("tr", "Türkçe", "Turkish"),
    ("uk", "Ukraynaca", "Ukrainian"),
    ("ur", "Urduca", "Urdu"),
    ("uz", "Özbekçe", "Uzbek"),
    ("vi", "Vietnamca", "Vietnamese"),
    ("yi", "Yidiş", "Yiddish"),
    ("zh", "Çince", "Chinese"),
];

/// Name of a language code (`ja` → `Japonca` / `Japanese`); `None` for an unknown code.
fn language_name(language: &str, lang: Lang) -> Option<&'static str> {
    let code = normalize_language(Some(language))?;
    LANGUAGE_NAMES
        .iter()
        .find(|(candidate, ..)| *candidate == code)
        .map(|(_, tr, en)| lang.pick(*tr, *en))
}

/// Translation note of the card footer: `Japonca'dan çevrildi` / `Translated from Japanese`.
///
/// Without a determined source language (`und`, `zxx`, `12`) it is just `Çevrildi`; an unknown code
/// is shown raw, in Turkish with a suffix that still follows vowel harmony.
pub fn translated_from_note(language: Option<&str>, lang: Lang) -> String {
    let Some(normalized) = normalize_language(language) else {
        return lang.pick("Çevrildi", "Translated").to_string();
    };
    let label = language_name(&normalized, lang).unwrap_or(normalized.as_str());
    match lang {
        Lang::Tr => format!("{label}{} çevrildi", ablative_suffix(label)),
        Lang::En => format!("Translated from {label}"),
    }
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
        assert_eq!(
            translated_from_note(Some("in"), Lang::Tr),
            "Endonezce'den çevrildi"
        );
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
    fn target_and_excluded_languages_are_not_translated() {
        let skip = ["en".to_string(), "de".to_string()];
        let needs = |language, target| needs_translation(language, target, &skip);
        assert!(!needs(Some("TR"), "tr"));
        assert!(!needs(Some("en-US"), "tr"));
        assert!(!needs(Some("de"), "tr"));
        assert!(!needs(Some("und"), "tr"));
        assert!(!needs(None, "tr"));
        assert!(needs(Some("ja"), "tr"));
        assert!(needs(Some("ar-SA"), "tr"));
        assert!(needs_translation(Some("en"), "tr", &[]));
        assert!(!needs_translation(Some("pt"), "pt-BR", &[]));
    }

    #[test]
    fn common_language_codes_have_names() {
        assert_eq!(language_name("ja", Lang::Tr), Some("Japonca"));
        assert_eq!(language_name("de-DE", Lang::Tr), Some("Almanca"));
        assert_eq!(language_name("PT", Lang::Tr), Some("Portekizce"));
        assert_eq!(language_name("zh-Hans", Lang::Tr), Some("Çince"));
        // No name is made up for an unknown/undetermined code.
        assert_eq!(language_name("xx", Lang::Tr), None);
        assert_eq!(language_name("und", Lang::Tr), None);
    }

    #[test]
    fn translation_note_is_turkish_with_vowel_harmony() {
        assert_eq!(
            translated_from_note(Some("ja"), Lang::Tr),
            "Japonca'dan çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("de"), Lang::Tr),
            "Almanca'dan çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("pt"), Lang::Tr),
            "Portekizce'den çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("en"), Lang::Tr),
            "İngilizce'den çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("ru"), Lang::Tr),
            "Rusça'dan çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("zh"), Lang::Tr),
            "Çince'den çevrildi"
        );
        assert_eq!(
            translated_from_note(Some("sw"), Lang::Tr),
            "Svahili'den çevrildi"
        );
        // Unknown but valid code: shown raw, with a suffix that follows vowel harmony.
        assert_eq!(
            translated_from_note(Some("xyz"), Lang::Tr),
            "xyz'den çevrildi"
        );
        assert_eq!(ablative_suffix("Urdu"), "'dan");
        assert_eq!(ablative_suffix("Kongo"), "'dan");
        assert_eq!(ablative_suffix("Türkü"), "'den");
        assert_eq!(ablative_suffix("Börö"), "'den");
        assert_eq!(
            translated_from_note(Some("ja"), Lang::En),
            "Translated from Japanese"
        );
        // Undetermined/empty source: just "Çevrildi".
        assert_eq!(translated_from_note(Some("und"), Lang::Tr), "Çevrildi");
        assert_eq!(translated_from_note(Some("   "), Lang::Tr), "Çevrildi");
        assert_eq!(translated_from_note(None, Lang::Tr), "Çevrildi");
    }
}
