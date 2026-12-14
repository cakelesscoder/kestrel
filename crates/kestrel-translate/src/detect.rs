//! Page-language detection (whatlang, trigram-based, ~70 languages, no model files).

use whatlang::Lang;

/// Detect the language of `sample` (a couple of KB of visible page text).
/// Returns an ISO 639-1 code (`"de"`, `"zh"` …) or `None` when unsure.
pub fn detect_language(sample: &str) -> Option<String> {
    let sample = sample.trim();
    if sample.chars().filter(|c| c.is_alphabetic()).count() < 8 {
        return None;
    }
    let info = whatlang::detect(sample)?;
    // whatlang's `is_reliable` is strict on short input; accept a clear winner too.
    if !info.is_reliable() && info.confidence() < 0.5 {
        return None;
    }
    iso639_1(info.lang()).map(str::to_string)
}

fn iso639_1(l: Lang) -> Option<&'static str> {
    use Lang::*;
    Some(match l {
        Epo => "eo",
        Eng => "en",
        Rus => "ru",
        Cmn => "zh",
        Spa => "es",
        Por => "pt",
        Ita => "it",
        Ben => "bn",
        Fra => "fr",
        Deu => "de",
        Ukr => "uk",
        Kat => "ka",
        Ara => "ar",
        Hin => "hi",
        Jpn => "ja",
        Heb => "he",
        Yid => "yi",
        Pol => "pl",
        Amh => "am",
        Jav => "jv",
        Kor => "ko",
        Nob => "nb",
        Dan => "da",
        Swe => "sv",
        Fin => "fi",
        Tur => "tr",
        Nld => "nl",
        Hun => "hu",
        Ces => "cs",
        Ell => "el",
        Bul => "bg",
        Bel => "be",
        Mar => "mr",
        Kan => "kn",
        Ron => "ro",
        Slv => "sl",
        Hrv => "hr",
        Srp => "sr",
        Mkd => "mk",
        Lit => "lt",
        Lav => "lv",
        Est => "et",
        Tam => "ta",
        Vie => "vi",
        Urd => "ur",
        Tha => "th",
        Guj => "gu",
        Uzb => "uz",
        Pan => "pa",
        Aze => "az",
        Ind => "id",
        Tel => "te",
        Pes => "fa",
        Mal => "ml",
        Ori => "or",
        Mya => "my",
        Nep => "ne",
        Sin => "si",
        Khm => "km",
        Tuk => "tk",
        Aka => "ak",
        Zul => "zu",
        Sna => "sn",
        Afr => "af",
        Lat => "la",
        Slk => "sk",
        Cat => "ca",
        Tgl => "tl",
        Hye => "hy",
        #[allow(unreachable_patterns)]
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_languages() {
        assert_eq!(
            detect_language("Guten Morgen, wie geht es dir? Ich hoffe, es geht dir gut und du hattest ein schönes Wochenende.").as_deref(),
            Some("de")
        );
        assert_eq!(
            detect_language("Bonjour tout le monde, nous sommes très heureux de vous présenter notre nouveau produit aujourd'hui.").as_deref(),
            Some("fr")
        );
        assert_eq!(detect_language("ok"), None);
    }
}
