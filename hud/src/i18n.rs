//! User-facing text catalog.
//!
//! Every string shown or spoken to the user lives in `hud/locales/<lang>/<module>.json`
//! (flat `"module.key": "text"` maps, `{name}` placeholders). English is the
//! source and fallback; other locales may omit keys. Speech-recognition
//! vocabulary and model prompts are data, not UI text, and stay in code.

use serde_json::{Map, Value};
use std::sync::{OnceLock, RwLock};

/// Locales shipped with the app, in fallback order after the active one.
pub const SUPPORTED: &[&str] = &["en", "zh-CN"];

macro_rules! catalogs {
    ($($module:literal),+ $(,)?) => {
        &[$((
            $module,
            include_str!(concat!("../locales/en/", $module, ".json")),
            include_str!(concat!("../locales/zh-CN/", $module, ".json")),
        )),+]
    };
}

/// One file per owning area so parallel work never edits the same catalog.
const MODULES: &[(&str, &str, &str)] = catalogs![
    "common", "app", "ui", "speech", "planner", "computer", "voice",
];

struct Catalogs {
    en: Map<String, Value>,
    zh: Map<String, Value>,
}

fn catalogs() -> &'static Catalogs {
    static CELL: OnceLock<Catalogs> = OnceLock::new();
    CELL.get_or_init(|| {
        let mut en = Map::new();
        let mut zh = Map::new();
        for (module, en_raw, zh_raw) in MODULES {
            for (raw, target) in [(*en_raw, &mut en), (*zh_raw, &mut zh)] {
                let parsed: Map<String, Value> = serde_json::from_str(raw)
                    .unwrap_or_else(|e| panic!("locale file for {module} is invalid JSON: {e}"));
                target.extend(parsed);
            }
        }
        Catalogs { en, zh }
    })
}

fn active() -> &'static RwLock<&'static str> {
    static CELL: OnceLock<RwLock<&'static str>> = OnceLock::new();
    CELL.get_or_init(|| RwLock::new(detect(None)))
}

/// Normalize any BCP 47 tag or preference value to a supported locale.
pub fn normalize(tag: &str) -> Option<&'static str> {
    let tag = tag.trim().replace('_', "-").to_ascii_lowercase();
    if tag.is_empty() || tag == "auto" {
        return None;
    }
    if tag.starts_with("zh") {
        return Some("zh-CN");
    }
    if tag.starts_with("en") {
        return Some("en");
    }
    None
}

/// Resolve the locale: explicit preference, then `DCC_BUDDY_LANG`, then the OS.
pub fn detect(preference: Option<&str>) -> &'static str {
    preference
        .and_then(normalize)
        .or_else(|| {
            std::env::var("DCC_BUDDY_LANG")
                .ok()
                .as_deref()
                .and_then(normalize)
        })
        .or_else(|| os_language().as_deref().and_then(normalize))
        .unwrap_or("en")
}

#[cfg(windows)]
fn os_language() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
    // Primary language id 0x04 is Chinese; everything else falls back to English.
    let lang = unsafe { GetUserDefaultUILanguage() };
    Some(if lang & 0x3ff == 0x04 { "zh-CN" } else { "en" }.to_owned())
}

#[cfg(not(windows))]
fn os_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

pub fn set_locale(locale: &'static str) {
    if let Ok(mut guard) = active().write() {
        *guard = locale;
    }
}

pub fn locale() -> &'static str {
    active().read().map(|g| *g).unwrap_or("en")
}

fn lookup<'a>(c: &'a Catalogs, locale: &str, key: &str) -> Option<&'a Value> {
    let primary = if locale == "zh-CN" { &c.zh } else { &c.en };
    primary.get(key).or_else(|| c.en.get(key))
}

fn text(value: &Value) -> Option<&str> {
    match value {
        Value::String(s) => Some(s),
        Value::Array(items) => items.first().and_then(Value::as_str),
        _ => None,
    }
}

/// Localized text for `key`; the key itself if no catalog defines it.
pub fn t(key: &str) -> String {
    lookup(catalogs(), locale(), key)
        .and_then(text)
        .map_or_else(|| key.to_owned(), str::to_owned)
}

/// Localized text with `{name}` placeholders substituted.
#[allow(dead_code)] // Reached through `tr!` with arguments.
pub fn tf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    let mut out = t(key);
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), &value.to_string());
    }
    out
}

/// `tr!("module.key")` or `tr!("module.key", name = value, ...)`.
#[macro_export]
macro_rules! tr {
    ($key:literal) => {
        $crate::i18n::t($key)
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::tf($key, &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
    };
}

/// Active-locale catalog merged over English, for the web UI.
pub fn catalog_json() -> String {
    let c = catalogs();
    let mut merged = c.en.clone();
    if locale() == "zh-CN" {
        merged.extend(c.zh.clone());
    }
    serde_json::json!({ "locale": locale(), "messages": merged }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            let tail = &rest[start + 1..];
            let Some(end) = tail.find('}') else { break };
            let name = &tail[..end];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                out.insert(name.to_owned());
            }
            rest = &tail[end + 1..];
        }
        out
    }

    #[test]
    fn every_locale_key_exists_in_english_with_matching_placeholders() {
        let c = catalogs();
        for (key, zh) in &c.zh {
            let en =
                c.en.get(key)
                    .unwrap_or_else(|| panic!("{key} is translated but missing from en"));
            let (Some(en), Some(zh)) = (text(en), text(zh)) else {
                continue;
            };
            assert_eq!(
                placeholders(en),
                placeholders(zh),
                "placeholder mismatch in {key}"
            );
        }
        for key in c.en.keys() {
            let module = key.split('.').next().unwrap_or_default();
            assert!(
                MODULES.iter().any(|(m, ..)| *m == module),
                "{key} does not start with a known module prefix"
            );
            assert!(
                c.zh.contains_key(key),
                "{key} is missing a zh-CN translation"
            );
        }
    }

    #[test]
    fn normalization_and_fallback() {
        assert_eq!(normalize("zh_TW"), Some("zh-CN"));
        assert_eq!(normalize("en-US"), Some("en"));
        assert_eq!(normalize("auto"), None);
        assert_eq!(detect(Some("zh-CN")), "zh-CN");
        assert_eq!(t("no.such.key"), "no.such.key");
        assert_eq!(
            placeholders("a {app} b {n}"),
            ["app", "n"].map(String::from).into()
        );
    }
}
