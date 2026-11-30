//! Translations for the text the Rust side produces (engine log lines, command errors, report text).
//!
//! Messages live in `locales/<code>.json` (flat `{"key": "text"}`), embedded at build time. English is the
//! source and the fallback: a key missing from the current language falls back to English, then to the key
//! itself. Placeholders are named, `{name}`, and filled by [`tf`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;

/// Supported language codes. Index 0 is the source language.
pub const LANGS: [&str; 7] = ["en", "tr", "ru", "de", "es", "fr", "pt-BR"];

const SOURCES: [&str; 7] = [
    include_str!("../locales/en.json"),
    include_str!("../locales/tr.json"),
    include_str!("../locales/ru.json"),
    include_str!("../locales/de.json"),
    include_str!("../locales/es.json"),
    include_str!("../locales/fr.json"),
    include_str!("../locales/pt-BR.json"),
];

type Messages = HashMap<String, String>;

static MESSAGES: LazyLock<Vec<Messages>> = LazyLock::new(|| {
    SOURCES
        .iter()
        .enumerate()
        .map(|(i, src)| serde_json::from_str(src).unwrap_or_else(|e| panic!("locales/{}.json: {e}", LANGS[i])))
        .collect()
});

static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// The supported code for one locale tag such as `tr-TR`, `pt_BR` or `en`.
fn from_tag(tag: &str) -> Option<&'static str> {
    let tag = tag.trim().replace('_', "-");
    let primary = tag.split('-').next().unwrap_or("").to_ascii_lowercase();
    match primary.as_str() {
        "en" => Some("en"),
        "tr" => Some("tr"),
        "ru" => Some("ru"),
        "de" => Some("de"),
        "es" => Some("es"),
        "fr" => Some("fr"),
        "pt" => Some("pt-BR"),
        _ => None,
    }
}

/// The language to use for a setting value: an explicit supported code wins; `"system"` (or anything
/// unknown) becomes the `DAWNRUN_LANG` environment override if it names a supported language (screenshots,
/// tests), else the first supported language of the operating system, else English.
pub fn resolve(setting: &str) -> &'static str {
    if let Some(code) = LANGS.iter().find(|c| **c == setting) {
        return code;
    }
    if let Some(code) = std::env::var("DAWNRUN_LANG").ok().and_then(|v| LANGS.iter().find(|c| **c == v.trim()).copied()) {
        return code;
    }
    sys_locale::get_locales().find_map(|l| from_tag(&l)).unwrap_or("en")
}

/// Sets the process-wide language (a code from [`LANGS`]; anything else means English).
pub fn set(lang: &str) {
    let i = LANGS.iter().position(|c| *c == lang).unwrap_or(0);
    CURRENT.store(i, Ordering::Relaxed);
}

/// The process-wide language code.
pub fn current() -> &'static str {
    LANGS[CURRENT.load(Ordering::Relaxed).min(LANGS.len() - 1)]
}

/// English name of the current language, for instructions to agents ("reply in Turkish").
pub fn language_name() -> &'static str {
    match current() {
        "tr" => "Turkish",
        "ru" => "Russian",
        "de" => "German",
        "es" => "Spanish",
        "fr" => "French",
        "pt-BR" => "Brazilian Portuguese",
        _ => "English",
    }
}

/// Resolves a settings value and makes it the process-wide language.
pub fn set_from_setting(setting: &str) {
    set(resolve(setting));
}

fn lookup(idx: usize, key: &str) -> String {
    MESSAGES[idx]
        .get(key)
        .or_else(|| MESSAGES[0].get(key))
        .cloned()
        .unwrap_or_else(|| key.to_string())
}

/// The text of `key` in the current language.
pub fn t(key: &str) -> String {
    lookup(CURRENT.load(Ordering::Relaxed).min(LANGS.len() - 1), key)
}

/// The text of `key` in a given language (for tests and for text that must not follow the current language).
pub fn t_in(lang: &str, key: &str) -> String {
    lookup(LANGS.iter().position(|c| *c == lang).unwrap_or(0), key)
}

/// [`t`] with `{name}` placeholders filled from `args`.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    fill(t(key), args)
}

/// [`t_in`] with placeholders filled.
pub fn tf_in(lang: &str, key: &str, args: &[(&str, &str)]) -> String {
    fill(t_in(lang, key), args)
}

fn fill(mut text: String, args: &[(&str, &str)]) -> String {
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let re = regex::Regex::new(r"\{(\w+)\}").unwrap();
        re.captures_iter(s).map(|c| c[1].to_string()).collect()
    }

    #[test]
    fn tr_and_en_have_the_same_keys() {
        let (en, tr) = (&MESSAGES[0], &MESSAGES[1]);
        assert!(!en.is_empty());
        for k in en.keys() {
            assert!(tr.contains_key(k), "tr.json lacks {k}");
        }
        for k in tr.keys() {
            assert!(en.contains_key(k), "en.json lacks {k}");
        }
    }

    #[test]
    fn other_locales_only_use_known_keys_and_placeholders() {
        let en = &MESSAGES[0];
        for (i, msgs) in MESSAGES.iter().enumerate().skip(1) {
            for (k, v) in msgs {
                let src = en.get(k).unwrap_or_else(|| panic!("{}.json has unknown key {k}", LANGS[i]));
                assert_eq!(placeholders(v), placeholders(src), "{}.json: placeholders of {k}", LANGS[i]);
            }
        }
    }

    #[test]
    fn resolve_maps_codes_and_tags() {
        for c in LANGS {
            assert_eq!(resolve(c), c);
        }
        assert_eq!(from_tag("tr-TR"), Some("tr"));
        assert_eq!(from_tag("ru_RU"), Some("ru"));
        assert_eq!(from_tag("de-AT"), Some("de"));
        assert_eq!(from_tag("pt-PT"), Some("pt-BR"));
        assert_eq!(from_tag("pt"), Some("pt-BR"));
        assert_eq!(from_tag("en-GB"), Some("en"));
        assert_eq!(from_tag("ja-JP"), None);
        assert!(LANGS.contains(&resolve("system")));
        assert!(LANGS.contains(&resolve("klingon")));
    }

    #[test]
    fn lookup_falls_back_to_english_then_key() {
        assert_eq!(t_in("xx", "queue.closed"), t_in("en", "queue.closed"));
        assert_eq!(t_in("tr", "no.such.key"), "no.such.key");
        assert_ne!(t_in("tr", "queue.closed"), t_in("en", "queue.closed"));
        assert_eq!(tf_in("en", "queue.job_failed", &[("title", "A"), ("n", "3"), ("detail", "x")]), "❌ \"A\" failed after 3 attempts: x");
    }
}
