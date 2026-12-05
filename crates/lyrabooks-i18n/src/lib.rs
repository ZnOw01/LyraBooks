//! Embedded English and Spanish localization catalogs and error translators.

use lyrabooks_core::{ErrorCode, UiLanguage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

const EN_JSON: &str = include_str!("../locales/en.json");
const ES_JSON: &str = include_str!("../locales/es.json");

/// Supported UI localization languages (defaults to Spanish `"es"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    #[default]
    Es,
    En,
}

impl Language {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Es => "es",
            Self::En => "en",
        }
    }

    #[must_use]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Es => Self::En,
            Self::En => Self::Es,
        }
    }
}

impl From<UiLanguage> for Language {
    fn from(lang: UiLanguage) -> Self {
        match lang {
            UiLanguage::Es => Self::Es,
            UiLanguage::En => Self::En,
        }
    }
}

impl From<Language> for UiLanguage {
    fn from(lang: Language) -> Self {
        match lang {
            Language::Es => Self::Es,
            Language::En => Self::En,
        }
    }
}

struct Catalog {
    strings: HashMap<String, String>,
    lists: HashMap<String, Vec<String>>,
}

static EN_CATALOG: LazyLock<Catalog> = LazyLock::new(|| parse_catalog(EN_JSON));
static ES_CATALOG: LazyLock<Catalog> = LazyLock::new(|| parse_catalog(ES_JSON));

fn parse_catalog(raw: &str) -> Catalog {
    let root: Value = serde_json::from_str(raw).expect("embedded locale JSON must be valid");
    let mut strings = HashMap::new();
    let mut lists = HashMap::new();
    flatten_value("", &root, &mut strings, &mut lists);
    Catalog { strings, lists }
}

fn flatten_value(
    prefix: &str,
    val: &Value,
    strings: &mut HashMap<String, String>,
    lists: &mut HashMap<String, Vec<String>>,
) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten_value(&next, v, strings, lists);
            }
        }
        Value::String(s) => {
            strings.insert(prefix.to_owned(), s.clone());
        }
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            lists.insert(prefix.to_owned(), items);
        }
        _ => {}
    }
}

/// Localization translator backed by compile-time embedded JSON catalogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Translator {
    language: Language,
}

impl Translator {
    #[must_use]
    pub const fn new(language: Language) -> Self {
        Self { language }
    }

    #[must_use]
    pub const fn language(self) -> Language {
        self.language
    }

    #[must_use]
    pub fn with_language(self, language: Language) -> Self {
        Self { language }
    }

    fn catalog(self) -> &'static Catalog {
        match self.language {
            Language::Es => &ES_CATALOG,
            Language::En => &EN_CATALOG,
        }
    }

    /// Translate a dot-separated key, falling back to `en` and then to the key itself.
    #[must_use]
    pub fn t<'a>(&self, key: &'a str) -> &'a str {
        self.catalog()
            .strings
            .get(key)
            .or_else(|| EN_CATALOG.strings.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }

    /// Translate a list key (e.g. `auth.cookies.empty_steps`).
    #[must_use]
    pub fn t_list(&self, key: &str) -> &[String] {
        self.catalog()
            .lists
            .get(key)
            .or_else(|| EN_CATALOG.lists.get(key))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Translate a key and interpolate `{{var}}` placeholders.
    #[must_use]
    pub fn t_vars(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let mut text = self.t(key).to_owned();
        for (name, value) in vars {
            let placeholder = format!("{{{{{name}}}}}");
            text = text.replace(&placeholder, value);
        }
        text
    }

    /// Translate a pluralized key (`<base>_one` when `count == 1`, `<base>_other` otherwise),
    /// automatically interpolating `{{count}}`.
    #[must_use]
    pub fn t_count(&self, base_key: &str, count: usize) -> String {
        let suffix = if count == 1 { "one" } else { "other" };
        let full_key = format!("{base_key}_{suffix}");
        let count_str = count.to_string();
        self.t_vars(&full_key, &[("count", &count_str)])
    }

    /// Translate a machine `ErrorCode` to a localized message, falling back to `fallback`.
    #[must_use]
    pub fn translate_error(&self, code: Option<&ErrorCode>, fallback: &str) -> String {
        if let Some(c) = code {
            let key = format!("errors.codes.{}", c.as_str());
            if let Some(msg) = self.catalog().strings.get(&key) {
                return msg.clone();
            }
            if let Some(msg) = EN_CATALOG.strings.get(&key) {
                return msg.clone();
            }
        }
        if fallback.trim().is_empty() {
            self.t("errors.unknown").to_owned()
        } else {
            fallback.to_owned()
        }
    }
}

/// Collect all recursive key paths (`string` or `array`) from a locale JSON string.
#[must_use]
pub fn collect_keys(raw_json: &str) -> BTreeSet<String> {
    let val: Value = serde_json::from_str(raw_json).expect("valid JSON");
    let mut keys = BTreeSet::new();
    collect_keys_inner("", &val, &mut keys);
    keys
}

fn collect_keys_inner(prefix: &str, val: &Value, keys: &mut BTreeSet<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let next = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                collect_keys_inner(&next, v, keys);
            }
        }
        Value::Array(arr) => {
            keys.insert(format!("{prefix}[]#{}", arr.len()));
        }
        Value::String(_) => {
            keys.insert(prefix.to_owned());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn en_and_es_have_100_percent_recursive_key_parity_and_plurals() {
        let en_keys = collect_keys(EN_JSON);
        let es_keys = collect_keys(ES_JSON);

        let missing_in_es: Vec<_> = en_keys.difference(&es_keys).collect();
        let missing_in_en: Vec<_> = es_keys.difference(&en_keys).collect();
        assert!(
            missing_in_es.is_empty(),
            "Keys in en.json missing in es.json: {missing_in_es:?}"
        );
        assert!(
            missing_in_en.is_empty(),
            "Keys in es.json missing in en.json: {missing_in_en:?}"
        );

        // Verify every `_one` has a matching `_other` and vice versa
        for keys in [&en_keys, &es_keys] {
            for k in keys {
                if let Some(stem) = k.strip_suffix("_one") {
                    assert!(
                        keys.contains(&format!("{stem}_other")),
                        "Missing _other pair for {k}"
                    );
                }
                if let Some(stem) = k.strip_suffix("_other") {
                    assert!(
                        keys.contains(&format!("{stem}_one")),
                        "Missing _one pair for {k}"
                    );
                }
            }
        }
    }

    #[test]
    fn translate_error_covers_every_error_code_in_both_languages() {
        for lang in [Language::Es, Language::En] {
            let tr = Translator::new(lang);
            for code in ErrorCode::ALL {
                let msg = tr.translate_error(Some(code), "fallback");
                assert_ne!(
                    msg, "fallback",
                    "Missing translation for ErrorCode::{code:?} in {lang:?}"
                );
                assert!(!msg.trim().is_empty());
            }
        }
    }

    #[test]
    fn interpolation_and_pluralization_work() {
        let es = Translator::new(Language::Es);
        let en = Translator::new(Language::En);

        assert_eq!(es.t_count("auth.cookies.count", 1), "1 cookie");
        assert_eq!(es.t_count("auth.cookies.count", 3), "3 cookies");
        assert_eq!(en.t_count("search.results_count", 1), "1 result");
        assert_eq!(es.t_count("search.results_count", 4), "4 resultados");
        assert_eq!(
            en.t_vars("search.no_results", &[("query", "Rust")]),
            "No results for \"Rust\"."
        );
        assert_eq!(es.t_list("auth.cookies.empty_steps").len(), 3);
    }
}
