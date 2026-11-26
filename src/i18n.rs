//! Translations: NL, EN, ES, FR, DE.
//!
//! Text is looked up by id (`t!("review.book")`) in `locales/<lang>.json`,
//! with named placeholders (`t!("toast.logged", what = …)`). A missing
//! translation falls back to English.
//!
//! The language is set for the whole program (background threads, such as the
//! setup check or the Simplicate worker, write messages in it too), with a
//! per-thread override: a thread that set it uses its own. Tests each run on
//! their own thread, so they stay English unless they choose otherwise.
//!
//! Default: the system's language (LANGUAGE, LC_ALL, LC_MESSAGES, LANG, else
//! the OS's preferred languages), the first one supported, else English. A
//! choice made in the app is remembered in `~/.config/timesheet-rs/settings.json`.

use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    En,
    Nl,
    Es,
    Fr,
    De,
}

impl Lang {
    pub const ALL: [Lang; 5] = [Lang::En, Lang::Nl, Lang::De, Lang::Fr, Lang::Es];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Nl => "nl",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::De => "de",
        }
    }

    /// The language's name in itself.
    pub fn native(self) -> &'static str {
        match self {
            Lang::En => "English",
            Lang::Nl => "Nederlands",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
        }
    }

    /// `nl`, `nl_NL.UTF-8`, `nl-BE`, `de_CH@euro` -> the language, if supported.
    pub fn from_tag(tag: &str) -> Option<Lang> {
        let primary = tag.trim().split(['_', '-', '.', '@']).next()?.to_ascii_lowercase();
        Lang::ALL.into_iter().find(|l| l.code() == primary)
    }

    fn locale(self) -> chrono::Locale {
        match self {
            Lang::En => chrono::Locale::en_US,
            Lang::Nl => chrono::Locale::nl_NL,
            Lang::Es => chrono::Locale::es_ES,
            Lang::Fr => chrono::Locale::fr_FR,
            Lang::De => chrono::Locale::de_DE,
        }
    }

    fn table(self) -> &'static HashMap<String, String> {
        static TABLES: OnceLock<HashMap<Lang, HashMap<String, String>>> = OnceLock::new();
        let tables = TABLES.get_or_init(|| {
            let parse = |text: &str| serde_json::from_str::<HashMap<String, String>>(text).unwrap_or_default();
            HashMap::from([
                (Lang::En, parse(include_str!("../locales/en.json"))),
                (Lang::Nl, parse(include_str!("../locales/nl.json"))),
                (Lang::Es, parse(include_str!("../locales/es.json"))),
                (Lang::Fr, parse(include_str!("../locales/fr.json"))),
                (Lang::De, parse(include_str!("../locales/de.json"))),
            ])
        });
        &tables[&self]
    }
}

thread_local! {
    /// set on the threads that chose a language (the UI's, a test's)
    static CURRENT: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// The program's language: what threads without their own choice use.
static PROGRAM: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The language text is shown in: this thread's, else the program's.
pub fn current() -> Lang {
    CURRENT.with(Cell::get).unwrap_or_else(|| {
        // tests run in parallel: their helper threads stay English rather than
        // pick up another test's language
        if cfg!(test) {
            return Lang::En;
        }
        Lang::ALL.into_iter().find(|l| *l as u8 == PROGRAM.load(std::sync::atomic::Ordering::Relaxed)).unwrap_or(Lang::En)
    })
}

/// Show text in `lang`: on this thread, and on threads without their own choice.
pub fn set(lang: Lang) {
    CURRENT.with(|c| c.set(Some(lang)));
    PROGRAM.store(lang as u8, std::sync::atomic::Ordering::Relaxed);
}

/// The text for `id` in the current language (English if it has none; the id if
/// English hasn't either, which the tests catch).
pub fn text(id: &str) -> String {
    let lang = current();
    lang.table()
        .get(id)
        .filter(|s| !s.is_empty())
        .or_else(|| Lang::En.table().get(id))
        .cloned()
        .unwrap_or_else(|| id.to_string())
}

/// `{name}` placeholders filled in.
pub fn fill(mut text: String, args: &[(&str, String)]) -> String {
    for (k, v) in args {
        text = text.replace(&format!("{{{k}}}"), v);
    }
    text
}

/// `t!("id")`, `t!("id", name = value, …)`: translated text.
#[macro_export]
macro_rules! t {
    ($id:literal) => {
        $crate::i18n::text($id)
    };
    ($id:literal, $($k:ident = $v:expr),+ $(,)?) => {
        $crate::i18n::fill($crate::i18n::text($id), &[$((stringify!($k), ($v).to_string())),+])
    };
}

/// A date in the current language, with a capital first letter
/// (`%A %-d %B` -> `Donderdag 26 november`).
pub fn date(d: chrono::NaiveDate, fmt: &str) -> String {
    let s = d.format_localized(fmt, current().locale()).to_string();
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => s,
    }
}

// ---------------------------------------------------------------- choosing

/// Follow the system, or a language chosen in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Choice {
    #[default]
    System,
    #[serde(untagged)]
    Fixed(Lang),
}

impl Choice {
    pub fn lang(self) -> Lang {
        match self {
            Choice::System => system(),
            Choice::Fixed(l) => l,
        }
    }
}

/// The system's language: the first supported one in its preferences, else English.
pub fn system() -> Lang {
    system_from(&|k| std::env::var(k).ok(), &|| sys_locale::get_locales().collect())
}

fn system_from(env: &dyn Fn(&str) -> Option<String>, os: &dyn Fn() -> Vec<String>) -> Lang {
    // POSIX: LANGUAGE (a list) wins, then the first of LC_ALL, LC_MESSAGES, LANG that is set
    let set = |k: &str| env(k).filter(|v| !v.trim().is_empty());
    let mut tags: Vec<String> = Vec::new();
    let posix = set("LC_ALL").or_else(|| set("LC_MESSAGES")).or_else(|| set("LANG"));
    // LANGUAGE is ignored when the locale is C/POSIX (as gettext does)
    let c_locale = posix.as_deref().is_some_and(|p| p == "C" || p.starts_with("C.") || p == "POSIX");
    if let Some(list) = set("LANGUAGE").filter(|_| !c_locale) {
        tags.extend(list.split(':').map(String::from));
    }
    match posix {
        Some(_) if c_locale => return tags.iter().find_map(|t| Lang::from_tag(t)).unwrap_or(Lang::En),
        Some(p) => tags.push(p),
        // no locale in the environment (a Mac app started from Finder): ask the OS
        None => tags.extend(os()),
    }
    tags.iter().find_map(|t| Lang::from_tag(t)).unwrap_or(Lang::En)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Settings {
    #[serde(default)]
    language: Choice,
}

fn settings_path() -> PathBuf {
    crate::oauth::Session::path_named("settings.json")
}

/// The remembered choice (System when none).
pub fn load_choice() -> Choice {
    std::fs::read_to_string(settings_path()).ok().and_then(|t| serde_json::from_str::<Settings>(&t).ok()).unwrap_or_default().language
}

/// Remember the choice.
pub fn save_choice(choice: Choice) -> anyhow::Result<()> {
    let path = settings_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&Settings { language: choice })?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn follows_the_system_with_english_as_fallback() {
        let none = || Vec::<String>::new();
        assert_eq!(system_from(&env(&[("LANG", "nl_NL.UTF-8")]), &none), Lang::Nl);
        assert_eq!(system_from(&env(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "de_DE.UTF-8")]), &none), Lang::De);
        assert_eq!(system_from(&env(&[("LANG", "nl_NL.UTF-8"), ("LC_ALL", "fr_FR")]), &none), Lang::Fr);
        // LANGUAGE is a preference list: the first supported one
        assert_eq!(system_from(&env(&[("LANGUAGE", "pt_BR:es:en"), ("LANG", "pt_BR.UTF-8")]), &none), Lang::Es);
        // unsupported, or C: English
        assert_eq!(system_from(&env(&[("LANG", "pt_BR.UTF-8")]), &none), Lang::En);
        assert_eq!(system_from(&env(&[("LANG", "C.UTF-8"), ("LANGUAGE", "nl")]), &none), Lang::En);
        // nothing in the environment (Finder): the OS's list, first supported
        assert_eq!(system_from(&env(&[]), &|| vec!["ja-JP".into(), "de-CH".into(), "nl-NL".into()]), Lang::De);
        assert_eq!(system_from(&env(&[]), &|| vec![]), Lang::En);
    }

    #[test]
    fn other_threads_follow_the_program_language() {
        // (in tests, threads without their own choice stay English: see `current`)
        set(Lang::De);
        assert_eq!(current(), Lang::De);
        assert_eq!(PROGRAM.load(std::sync::atomic::Ordering::Relaxed), Lang::De as u8);
        let other = std::thread::spawn(current).join().unwrap();
        assert_eq!(other, Lang::En);
        set(Lang::En);
    }

    #[test]
    fn choice_roundtrip() {
        for (c, json) in [(Choice::System, "\"system\""), (Choice::Fixed(Lang::Nl), "\"nl\"")] {
            assert_eq!(serde_json::to_string(&c).unwrap(), json);
            assert_eq!(serde_json::from_str::<Choice>(json).unwrap(), c);
        }
    }

    #[test]
    fn dates_in_every_language() {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let mut got = vec![];
        for l in Lang::ALL {
            set(l);
            got.push(date(d, "%A %-d %B"));
        }
        set(Lang::En);
        assert_eq!(got, ["Thursday 26 November", "Donderdag 26 november", "Donnerstag 26 November", "Jeudi 26 novembre", "Jueves 26 noviembre"]);
    }

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(i) = rest.find('{') {
            let Some(j) = rest[i..].find('}') else { break };
            out.insert(rest[i + 1..i + j].to_string());
            rest = &rest[i + j + 1..];
        }
        out
    }

    /// Ids used in the code: `t!("…"` in src/.
    fn used_ids() -> BTreeSet<String> {
        let mut ids = BTreeSet::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let path = entry.unwrap().path();
            // this file only mentions `t!` in its docs
            if path.ends_with("i18n.rs") {
                continue;
            }
            let text = std::fs::read_to_string(path).unwrap();
            let mut rest = text.as_str();
            while let Some(i) = rest.find("t!(") {
                // `t!(` itself, not the end of `format!(` or `print!(`
                let word = i > 0 && rest[..i].chars().last().is_some_and(|c| c.is_alphanumeric() || c == '_');
                rest = rest[i + 3..].trim_start();
                if word || !rest.starts_with('"') {
                    continue;
                }
                rest = &rest[1..];
                let end = rest.find('"').unwrap();
                ids.insert(rest[..end].to_string());
            }
        }
        ids
    }

    #[test]
    fn every_language_has_every_text() {
        let en = Lang::En.table();
        let used = used_ids();
        let known: BTreeSet<String> = en.keys().cloned().collect();
        let missing: Vec<_> = used.difference(&known).collect();
        assert!(missing.is_empty(), "ids without English text: {missing:?}");
        let unused: Vec<_> = known.difference(&used).collect();
        assert!(unused.is_empty(), "texts no code uses: {unused:?}");
        for l in Lang::ALL {
            let table = l.table();
            assert!(!table.is_empty(), "{} has no translations (invalid json?)", l.code());
            for (id, en_text) in en {
                let tr = table.get(id).unwrap_or_else(|| panic!("{}: no text for {id}", l.code()));
                assert!(!tr.trim().is_empty(), "{}: empty text for {id}", l.code());
                assert_eq!(placeholders(tr), placeholders(en_text), "{}: placeholders of {id}", l.code());
            }
            let extra: Vec<_> = table.keys().filter(|k| !en.contains_key(*k)).collect();
            assert!(extra.is_empty(), "{}: texts English doesn't have: {extra:?}", l.code());
        }
    }
}
