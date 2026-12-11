//! Translations: the Fluent files in `locales/<language>/` (alert text and
//! webapp text) and the choice of the language.
//!
//! The Unicode isolation marks are off. Alert text is plain text, and the
//! webapp escapes each value in HTML.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use fluent_templates::fluent_bundle::FluentValue;
use fluent_templates::{LanguageIdentifier, Loader, langid, static_loader};

static_loader! {
    pub(crate) static LOCALES = {
        locales: "./locales",
        fallback_language: "en-US",
        customise: |bundle| bundle.set_use_isolating(false),
    };
}

/// The languages of the engine. The first is the default.
pub const LANGUAGES: &[&str] = &["en-US", "pt-BR"];

/// The default language.
pub const DEFAULT_LANGUAGE: LanguageIdentifier = langid!("en-US");

/// Fluent arguments.
pub type Args<'a> = HashMap<Cow<'static, str>, FluentValue<'a>>;

/// A supported language from a tag such as `pt-BR`, or en-US.
pub fn language(tag: &str) -> LanguageIdentifier {
    tag.parse::<LanguageIdentifier>()
        .ok()
        .filter(|language| LANGUAGES.contains(&language.to_string().as_str()))
        .unwrap_or(DEFAULT_LANGUAGE)
}

/// The language for an `Accept-Language` header: the supported language with
/// the highest weight. Any Portuguese (`pt`, `pt-PT`) gives pt-BR. With no
/// match, en-US.
pub fn negotiate(accept_language: Option<&str>) -> LanguageIdentifier {
    let Some(header) = accept_language else {
        return DEFAULT_LANGUAGE;
    };
    let mut best: Option<(f32, LanguageIdentifier)> = None;
    // A real header has a few items. Read at most 20, so that a long header
    // costs little work.
    for item in header.split(',').take(20) {
        let mut parts = item.split(';');
        let tag = parts.next().unwrap_or("").trim();
        // The weight is the `q` parameter (the name in any case). With no
        // `q`, the weight is 1. A weight is a number from 0 to 1 (RFC 9110):
        // skip the language when the weight is 0, or is not such a number.
        let q = parts.find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim().eq_ignore_ascii_case("q").then(|| value.trim())
        });
        let weight = match q {
            None => 1.0,
            Some(value) if is_qvalue(value) => value.parse::<f32>().unwrap_or(0.0),
            Some(_) => 0.0,
        };
        if !weight.is_finite() || weight <= 0.0 || weight > 1.0 {
            continue;
        }
        let primary = tag.split('-').next().unwrap_or("").to_ascii_lowercase();
        let found = match primary.as_str() {
            "pt" => language("pt-BR"),
            "en" => language("en-US"),
            _ => continue,
        };
        if best
            .as_ref()
            .is_none_or(|(best_weight, _)| weight > *best_weight)
        {
            best = Some((weight, found));
        }
    }
    best.map_or(DEFAULT_LANGUAGE, |(_, language)| language)
}

/// The qvalue form of RFC 9110: `0`, `0.` and up to 3 digits, `1`, or `1.`
/// and up to 3 zeros. No sign and no exponent.
fn is_qvalue(value: &str) -> bool {
    let (whole, decimals) = value.split_once('.').unwrap_or((value, ""));
    decimals.len() <= 3
        && match whole {
            "0" => decimals.bytes().all(|b| b.is_ascii_digit()),
            "1" => decimals.bytes().all(|b| b == b'0'),
            _ => false,
        }
}

/// The pages of the operator of an install that each webapp page links:
/// the terms of use and the privacy policy (`terms_url`, `privacy_url`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LegalLinks {
    pub terms_url: Option<String>,
    pub privacy_url: Option<String>,
}

/// Looks up the text of one language. For a webapp page, it also gives the
/// legal links of the install (`with_legal`).
#[derive(Clone, Debug)]
pub struct Translator {
    language: LanguageIdentifier,
    legal: Option<Arc<LegalLinks>>,
}

impl Translator {
    pub fn new(language: LanguageIdentifier) -> Translator {
        Translator {
            language,
            legal: None,
        }
    }

    /// A translator of another language, with the same legal links: for a
    /// page that a handler shows in the language of a form.
    pub fn with_language(&self, language: LanguageIdentifier) -> Translator {
        Translator {
            language,
            legal: self.legal.clone(),
        }
    }

    /// The same translator with the legal links of the install, for a page.
    pub fn with_legal(mut self, legal: Arc<LegalLinks>) -> Translator {
        self.legal = Some(legal);
        self
    }

    /// The terms of use of the install, if it has them.
    pub fn terms_url(&self) -> Option<&str> {
        self.legal.as_ref()?.terms_url.as_deref()
    }

    /// The privacy policy of the install, if it has one.
    pub fn privacy_url(&self) -> Option<&str> {
        self.legal.as_ref()?.privacy_url.as_deref()
    }

    /// True when the install has terms of use or a privacy policy.
    pub fn has_legal(&self) -> bool {
        self.terms_url().is_some() || self.privacy_url().is_some()
    }

    /// The language tag, such as `pt-BR` (for the `lang` attribute).
    pub fn tag(&self) -> String {
        self.language.to_string()
    }

    pub fn language(&self) -> &LanguageIdentifier {
        &self.language
    }

    /// The text of a message with no values.
    pub fn get(&self, key: &str) -> String {
        self.lookup(key, &Args::new())
    }

    /// The text of a message with one text value.
    pub fn with(&self, key: &str, name: &'static str, value: &str) -> String {
        self.lookup(
            key,
            &Args::from([(Cow::Borrowed(name), FluentValue::from(value.to_string()))]),
        )
    }

    /// The text of a message with number values, such as a count for a
    /// plural form.
    pub fn number(&self, key: &str, values: &[(&'static str, i64)]) -> String {
        let args: Args<'_> = values
            .iter()
            .map(|(name, value)| (Cow::Borrowed(*name), FluentValue::from(*value)))
            .collect();
        self.lookup(key, &args)
    }

    /// The text of a message with values. A message that only en-US has
    /// gives the en-US text (the loader falls back; the key test finds such
    /// a message). A message that no language has gives the key (the render
    /// tests find it) and a warning in the log.
    pub fn lookup(&self, key: &str, args: &Args<'_>) -> String {
        LOCALES
            .try_lookup_with_args(&self.language, key, args)
            .unwrap_or_else(|| {
                tracing::warn!(key, language = %self.language, "a Fluent message is missing");
                key.to_string()
            })
    }
}

/// The message keys of a Fluent file (`locales/<language>/<file>`), from the
/// source folder. A test helper: it panics when it cannot read the file, so
/// that a missing file cannot pass a test.
#[doc(hidden)]
pub fn file_keys(language: &str, file: &str) -> Vec<String> {
    let path = format!("{}/locales/{language}/{file}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {path}: {error}"));
    text.lines()
        .filter_map(|line| {
            let (key, _) = line.split_once('=')?;
            let key = key.trim_end();
            let valid = !key.is_empty()
                && key.starts_with(|c: char| c.is_ascii_alphabetic())
                && key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                && !line.starts_with(char::is_whitespace);
            valid.then(|| key.to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_language() {
        let tag = |header| negotiate(header).to_string();
        assert_eq!(tag(None), "en-US");
        assert_eq!(tag(Some("pt-BR,pt;q=0.9,en;q=0.8")), "pt-BR");
        assert_eq!(tag(Some("en-GB,en;q=0.9,pt;q=0.8")), "en-US");
        assert_eq!(tag(Some("fr-FR,pt-PT;q=0.5")), "pt-BR");
        assert_eq!(tag(Some("de, fr")), "en-US");
        assert_eq!(tag(Some("pt;q=0, en;q=0.1")), "en-US");
        assert_eq!(tag(Some("en;q=0.2, pt-BR;q=0.8")), "pt-BR");
        assert_eq!(tag(Some("")), "en-US");
        assert_eq!(tag(Some("en;q=1, pt;q=5")), "en-US");
        assert_eq!(tag(Some("en;q=0.9, pt;q=inf")), "en-US");
        assert_eq!(tag(Some("en;q=0.9, pt;q=abc")), "en-US");
        assert_eq!(tag(Some("pt;Q=0.1, en;q=0.9")), "en-US");
        assert_eq!(tag(Some("en;Q=0.1, pt;q=0.9")), "pt-BR");
        assert_eq!(tag(Some("en;q=0.5, pt;q=9e-1")), "en-US");
        assert_eq!(tag(Some("en;q=0.5, pt;q=+0.9")), "en-US");
        assert_eq!(tag(Some("en;q=0.5, pt;q=1.000")), "pt-BR");
        assert_eq!(tag(Some("en;q=0.5, pt;q=0.0001")), "en-US");
    }

    #[test]
    fn a_missing_key_gives_the_key() {
        let t = Translator::new(language("pt-BR"));
        assert_eq!(t.get("no-such-key"), "no-such-key");
    }
}
