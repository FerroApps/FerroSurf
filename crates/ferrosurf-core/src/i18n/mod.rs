//! UI language.
//!
//! FerroSurf's user-facing copy is written in **Spanish**, which is the *source*
//! language: `tr("…")` returns its argument unchanged when the UI language is Spanish.
//! Any other language is looked up in the catalog (`en.rs`), keyed by the Spanish
//! source string. A missing entry falls back to the Spanish text, so an untranslated
//! string never breaks the UI.
//!
//! - Wrap every user-facing literal in `tr("…")`; use `trf(tr("{n} archivos"), &[("n", &n)])`
//!   for values. Translate whole sentences, never glue fragments.
//! - Plurals: pick the singular or plural source string in code, each with its own entry.
//! - Add the English text to `en.rs` (same key, byte for byte). The tests in this module
//!   fail for duplicate keys, empty values, placeholder mismatches, and for any
//!   `tr("…")` literal in `crates/*/src` that has no entry.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

mod en;

/// A concrete UI language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Es,
}

/// The language the user picked in Ajustes (stored as `Settings::language`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LangPref {
    #[default]
    System,
    En,
    Es,
}

impl LangPref {
    /// Parses the stored value. Anything unknown (including an empty string) is `System`.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "en" => Self::En,
            "es" => Self::Es,
            _ => Self::System,
        }
    }

    /// The value stored in `Settings::language`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::En => "en",
            Self::Es => "es",
        }
    }

    /// The language this preference selects right now.
    pub fn resolve(self) -> Lang {
        match self {
            Self::System => system_lang(),
            Self::En => Lang::En,
            Self::Es => Lang::Es,
        }
    }
}

const LANG_ES: u8 = 0;
const LANG_EN: u8 = 1;

/// Current language. Starts as Spanish (the source) until the app applies its settings.
static CURRENT: AtomicU8 = AtomicU8::new(LANG_ES);

/// Sets the language used by `tr` and `trf` from now on.
pub fn set_lang(lang: Lang) {
    let value = match lang {
        Lang::Es => LANG_ES,
        Lang::En => LANG_EN,
    };
    CURRENT.store(value, Ordering::Relaxed);
}

/// The language used by `tr` and `trf`.
pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        LANG_EN => Lang::En,
        _ => Lang::Es,
    }
}

/// The operating-system language: `FERRO_LANG` (`es`/`en`, for screenshots and tests),
/// then the first non-empty of `LC_ALL`, `LC_MESSAGES`, `LANG`.
///
/// Windows sets none of these, so there the result is English unless `FERRO_LANG` is set
/// (no Windows locale API is used: adding one needs a crate the workspace does not have).
pub fn system_lang() -> Lang {
    let from_env = std::env::var("FERRO_LANG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|key| std::env::var(key).ok().filter(|v| !v.trim().is_empty()))
        });
    lang_from_locale(from_env.as_deref())
}

/// Maps a locale string (`es_ES.UTF-8`, `en_US`, `es`) to a language. Spanish locales
/// map to Spanish; everything else, including no locale at all, maps to English.
pub fn lang_from_locale(locale: Option<&str>) -> Lang {
    match locale.map(|l| l.trim().to_ascii_lowercase()) {
        Some(l) if l.starts_with("es") => Lang::Es,
        _ => Lang::En,
    }
}

fn catalog() -> &'static HashMap<&'static str, &'static str> {
    static CATALOG: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    CATALOG.get_or_init(|| en::EN.iter().copied().collect())
}

/// Translates a Spanish source string into the current language.
pub fn tr(source: &'static str) -> &'static str {
    translate(lang(), source)
}

/// `tr` for an explicit language.
fn translate(lang: Lang, source: &'static str) -> &'static str {
    match lang {
        Lang::Es => source,
        Lang::En => catalog().get(source).copied().unwrap_or(source),
    }
}

/// Fills `{name}` placeholders in `template` from `args`. Single pass: values are never
/// scanned again. Unknown placeholders are kept as written.
pub fn trf(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match args.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(&value.to_string()),
            None => out.push_str(&rest[start..start + end + 2]),
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    fn placeholders(s: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut rest = s;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else { break };
            names.push(after[..end].to_string());
            rest = &after[end + 1..];
        }
        names.sort();
        names
    }

    #[test]
    fn catalog_keys_are_unique() {
        let mut seen = HashSet::new();
        for (key, _) in en::EN {
            assert!(seen.insert(*key), "duplicate catalog key: {key}");
        }
    }

    #[test]
    fn catalog_values_are_not_empty() {
        for (key, value) in en::EN {
            assert!(!key.trim().is_empty(), "empty key");
            assert!(!value.trim().is_empty(), "empty English value for {key:?}");
        }
    }

    #[test]
    fn catalog_placeholders_match_source() {
        for (key, value) in en::EN {
            assert_eq!(
                placeholders(key),
                placeholders(value),
                "placeholders differ for {key:?} -> {value:?}"
            );
        }
    }

    #[test]
    fn lang_pref_parse_round_trips() {
        for pref in [LangPref::System, LangPref::En, LangPref::Es] {
            assert_eq!(LangPref::parse(pref.as_str()), pref);
        }
        assert_eq!(LangPref::parse(""), LangPref::System);
        assert_eq!(LangPref::parse("fr"), LangPref::System);
        assert_eq!(LangPref::parse(" EN "), LangPref::En);
    }

    #[test]
    fn locale_mapping() {
        assert_eq!(lang_from_locale(Some("es_ES.UTF-8")), Lang::Es);
        assert_eq!(lang_from_locale(Some("es")), Lang::Es);
        assert_eq!(lang_from_locale(Some("en_US.UTF-8")), Lang::En);
        assert_eq!(lang_from_locale(Some("de_DE")), Lang::En);
        assert_eq!(lang_from_locale(None), Lang::En);
    }

    #[test]
    fn trf_fills_named_placeholders_once() {
        let n = 3;
        let name = "{n}";
        assert_eq!(trf("{n} descargas", &[("n", &n)]), "3 descargas");
        // Values are not re-scanned, so a value containing a placeholder stays literal.
        assert_eq!(trf("{a} y {b}", &[("a", &name), ("b", &n)]), "{n} y 3");
        assert_eq!(trf("sin {x}", &[]), "sin {x}");
        assert_eq!(trf("abierto {", &[("a", &n)]), "abierto {");
    }

    #[test]
    fn translate_picks_the_catalog_only_for_english() {
        let source = "Nueva pestaña";
        assert_eq!(translate(Lang::Es, source), "Nueva pestaña");
        assert_eq!(translate(Lang::En, source), "New tab");
        assert_eq!(
            translate(Lang::En, "texto sin traducir"),
            "texto sin traducir"
        );
    }

    #[test]
    fn set_lang_round_trips() {
        // Only this test touches the global; the others call `translate` directly.
        set_lang(Lang::En);
        assert_eq!(lang(), Lang::En);
        assert_eq!(tr("Nueva pestaña"), "New tab");
        set_lang(Lang::Es);
        assert_eq!(lang(), Lang::Es);
        assert_eq!(tr("Nueva pestaña"), "Nueva pestaña");
    }

    /// Unescapes the body of a Rust string literal (the part between the quotes).
    fn unescape(raw: &str) -> String {
        let mut out = String::new();
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('\n') => {
                    // Line continuation: skip the newline and the indentation after it.
                    while chars.peek().is_some_and(|c| c.is_whitespace()) {
                        chars.next();
                    }
                }
                other => panic!("unsupported escape in tr() literal: \\{other:?}"),
            }
        }
        out
    }

    /// Every `tr("…")` literal in the given source text (the `trf(tr(…))` form included).
    fn tr_literals(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut rest = source;
        while let Some(pos) = rest.find("tr(\"") {
            let boundary_ok = rest[..pos]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let body_start = pos + 4;
            let mut end = None;
            let bytes = rest.as_bytes();
            let mut i = body_start;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' => i += 2,
                    b'"' => {
                        end = Some(i);
                        break;
                    }
                    _ => i += 1,
                }
            }
            let Some(end) = end else { break };
            if boundary_ok {
                found.push(unescape(&rest[body_start..end]));
            }
            rest = &rest[end + 1..];
        }
        found
    }

    fn collect_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_files(&path, ext, out);
            } else if path.extension().is_some_and(|e| e == ext) {
                out.push(path);
            }
        }
    }

    #[test]
    fn every_tr_literal_is_in_the_catalog() {
        // crates/ferrosurf-core -> crates/
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&crates).expect("crates dir").flatten() {
            let src = entry.path().join("src");
            if src.is_dir() {
                collect_files(&src, "rs", &mut files);
            }
        }
        let own_module = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/i18n");
        let keys: HashSet<&str> = en::EN.iter().map(|(k, _)| *k).collect();
        let mut missing = Vec::new();
        let mut scanned = 0;
        for file in files {
            // This module's own examples are not catalog entries.
            if file.to_string_lossy().contains("/src/i18n/") || file.starts_with(&own_module) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for literal in tr_literals(&text) {
                scanned += 1;
                if !keys.contains(literal.as_str()) {
                    missing.push(format!("{}: {literal:?}", file.display()));
                }
            }
        }
        // Markers in the internal page templates: {{T:…}}, {{H:…}} and {{J:…}}.
        let mut html_files = Vec::new();
        for entry in std::fs::read_dir(&crates).expect("crates dir").flatten() {
            collect_files(&entry.path().join("resources"), "html", &mut html_files);
        }
        for file in html_files {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for marker in ["{{T:", "{{H:", "{{J:"] {
                for part in text.split(marker).skip(1) {
                    let Some(end) = part.find("}}") else { continue };
                    scanned += 1;
                    let literal = &part[..end];
                    if !keys.contains(literal) {
                        missing.push(format!("{}: {literal:?}", file.display()));
                    }
                }
            }
        }
        assert!(scanned > 0, "source scan found no tr() literals");
        assert!(
            missing.is_empty(),
            "tr() strings without an English entry in i18n/en.rs:\n{}",
            missing.join("\n")
        );
    }

    #[test]
    fn literal_scanner_handles_escapes_and_wrappers() {
        let src = r#"a(tr("uno \"dos\""), trf(tr("{n} x"), &[]), str("no"), ptr("no"))"#;
        assert_eq!(
            tr_literals(src),
            vec!["uno \"dos\"".to_string(), "{n} x".to_string()]
        );
    }
}
