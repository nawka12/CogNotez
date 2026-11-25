//! v5's translation files, unchanged (app/i18n/*.json). `t("meta.words", &[("n", "3")])`.
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

pub const LANGS: [(&str, &str); 5] = [
    ("en", "English"),
    ("es", "Español"),
    ("id", "Bahasa Indonesia"),
    ("ja", "日本語"),
    ("jv", "Basa Jawa"),
];

type Dict = HashMap<String, String>;

static DICTS: LazyLock<HashMap<&'static str, Dict>> = LazyLock::new(|| {
    let parse = |s: &str| serde_json::from_str::<Dict>(s).expect("valid i18n json");
    HashMap::from([
        ("en", parse(include_str!("../i18n/en.json"))),
        ("es", parse(include_str!("../i18n/es.json"))),
        ("id", parse(include_str!("../i18n/id.json"))),
        ("ja", parse(include_str!("../i18n/ja.json"))),
        ("jv", parse(include_str!("../i18n/jv.json"))),
    ])
});

static LANG: RwLock<&'static str> = RwLock::new("en");

pub fn lang() -> &'static str {
    *LANG.read().unwrap()
}

/// `pref` is "system" or a language code (setting `ui.language`).
pub fn set_lang(pref: &str) {
    let code = if pref == "system" { system_lang() } else { pref };
    let code = LANGS.iter().find(|(c, _)| *c == code).map_or("en", |(c, _)| *c);
    *LANG.write().unwrap() = code;
}

/// The first supported language among LANGUAGE / LC_ALL / LC_MESSAGES / LANG (legacy `in`, `jw` included), else English.
fn system_lang() -> &'static str {
    for var in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(v) = std::env::var(var) else { continue };
        for l in v.split(':') {
            let base = l.split(['_', '-', '.']).next().unwrap_or("").to_lowercase();
            let code = match base.as_str() {
                "in" => "id",
                "jw" => "jv",
                b => b,
            };
            if let Some((c, _)) = LANGS.iter().find(|(c, _)| *c == code) {
                return c;
            }
        }
    }
    "en"
}

/// Picks `key_one` when `n` is "1" and the language has it; a key the language lacks falls back to English.
pub fn t(key: &str, vars: &[(&str, &str)]) -> String {
    t_in(lang(), key, vars)
}

fn t_in(lang: &str, key: &str, vars: &[(&str, &str)]) -> String {
    let dicts = &*DICTS;
    let d = &dicts[lang];
    let en = &dicts["en"];
    let src = if d.contains_key(key) { d } else { en };
    let mut s = src.get(key).cloned().unwrap_or_else(|| key.to_string());
    if vars.iter().any(|(k, v)| *k == "n" && *v == "1")
        && let Some(one) = src.get(&format!("{key}_one"))
    {
        s = one.clone();
    }
    for (k, v) in vars {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

/// "just now", "5 min ago", "3 hr ago", "Yesterday", "Mon", "Oct 2", "Oct 2, 2024".
pub fn relative_time(ts: i64, now: i64) -> String {
    use chrono::{Datelike, Local, TimeZone};
    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;
    let d = (now - ts).max(0);
    if d < 45_000 {
        return t("time.now", &[]);
    }
    if d < HOUR {
        return t("time.min", &[("n", &(d as f64 / MIN as f64).round().max(1.0).to_string())]);
    }
    if d < 24 * HOUR {
        return t("time.hr", &[("n", &(d as f64 / HOUR as f64).round().to_string())]);
    }
    let (Some(a), Some(b)) = (Local.timestamp_millis_opt(ts).single(), Local.timestamp_millis_opt(now).single())
    else {
        return String::new();
    };
    let days = (b.date_naive() - a.date_naive()).num_days();
    if days <= 1 {
        return t("time.yesterday", &[]);
    }
    // ponytail: English month/weekday names; Intl-style localized dates need ICU data, add if a translator asks.
    if days < 7 {
        a.format("%a").to_string()
    } else if a.year() == b.year() {
        a.format("%b %-d").to_string()
    } else {
        a.format("%b %-d, %Y").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_locale_parses_and_falls_back() {
        set_lang("en");
        assert_eq!(t("untitled", &[]), "Untitled");
        assert_eq!(t("tabs.close", &[("title", "X")]), "Close X");
        // Never switch the global language to another one here: other tests run in parallel and read it.
        assert_ne!(t_in("id", "untitled", &[]), "");
        assert_eq!(t_in("id", "no.such.key", &[]), "no.such.key");
        set_lang("xx");
        assert_eq!(lang(), "en");
    }
}
