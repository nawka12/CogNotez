//! Note templates, ported from desktop-v5/src/renderer/src/lib/templates.ts. Built-ins are Markdown files whose
//! first line is "# Title"; custom ones live in setting `templates.custom` as [{id, name, body}].
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub id: String,
    pub name: String,
    pub body: String,
}

/// The setting holds at most 64 KB; leave room for the JSON around the text.
pub const MAX_CUSTOM_BYTES: usize = 60_000;

const BUILTIN: [(&str, &str); 9] = [
    ("book-notes", include_str!("../templates/book-notes.md")),
    ("brainstorm", include_str!("../templates/brainstorm.md")),
    ("code-snippet", include_str!("../templates/code-snippet.md")),
    ("daily-journal", include_str!("../templates/daily-journal.md")),
    ("meeting-notes", include_str!("../templates/meeting-notes.md")),
    ("project-plan", include_str!("../templates/project-plan.md")),
    ("recipe", include_str!("../templates/recipe.md")),
    ("research-notes", include_str!("../templates/research-notes.md")),
    ("to-do-list", include_str!("../templates/to-do-list.md")),
];

/// "# Daily journal {{date}}\n\nbody" -> a template named "Daily journal" whose body is the whole file.
pub fn parse_builtin(id: &str, raw: &str) -> Template {
    let first = raw.lines().next().unwrap_or("");
    let name = first.trim_start_matches('#').replace("{{date}}", "").trim().to_string();
    Template { id: id.into(), name: if name.is_empty() { id.into() } else { name }, body: raw.into() }
}

/// Built-in templates, sorted by name.
pub fn builtins() -> Vec<Template> {
    let mut v: Vec<Template> = BUILTIN.iter().map(|(id, raw)| parse_builtin(id, raw)).collect();
    v.sort_by_key(|t| t.name.to_lowercase());
    v
}

/// `{{date}}` becomes `ymd` (YYYY-MM-DD, local time).
pub fn fill_date(text: &str, ymd: &str) -> String {
    text.replace("{{date}}", ymd)
}

/// What a new note from this template starts as (title, body): built-ins carry their title in the first line.
pub fn note_from(t: &Template, builtin: bool, ymd: &str) -> (String, String) {
    let text = fill_date(&t.body, ymd);
    if !builtin {
        return (t.name.clone(), text);
    }
    let Some(rest) = text.strip_prefix('#').filter(|r| r.starts_with([' ', '\t'])) else {
        return (t.name.clone(), text);
    };
    let (title, body) = rest.split_once('\n').unwrap_or((rest, ""));
    (title.trim().to_string(), body.strip_prefix('\n').unwrap_or(body).to_string())
}

/// Reads `[{id,name,body}]` defensively; anything malformed is dropped.
pub fn parse_custom(v: &Value) -> Vec<Template> {
    let Value::Array(a) = v else { return vec![] };
    a.iter()
        .filter_map(|t| serde_json::from_value::<Template>(t.clone()).ok())
        .filter(|t| !t.name.trim().is_empty())
        .collect()
}

/// v4 stored custom templates as {id, name, description, icon, content}. Keeps only what fits the setting size.
pub fn from_v4(v: &Value) -> Vec<Template> {
    let Value::Array(a) = v else { return vec![] };
    let mut out = vec![];
    let mut size = 2;
    for t in a {
        let Some(name) = t.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else { continue };
        let id = match t.get("id") {
            Some(Value::String(s)) => s.clone(),
            Some(v @ Value::Number(_)) => v.to_string(),
            _ => out.len().to_string(),
        };
        let body = t.get("content").and_then(Value::as_str).unwrap_or("").to_string();
        let tpl = Template { id: format!("v4-{id}"), name: name.into(), body };
        size += serde_json::to_string(&tpl).map_or(0, |s| s.len()) + 1;
        if size > MAX_CUSTOM_BYTES {
            break;
        }
        out.push(tpl);
    }
    out
}

/// `custom` is setting templates.custom (None if never set); `v4` is setting import.v4_templates.
/// Returns the list and whether it came from the v4 import (then save it as the user's own).
pub fn seed_custom(custom: Option<&Value>, v4: Option<&Value>) -> (Vec<Template>, bool) {
    match custom {
        Some(c) if !c.is_null() => (parse_custom(c), false),
        _ => {
            let t = v4.map(from_v4).unwrap_or_default();
            let seeded = !t.is_empty();
            (t, seeded)
        }
    }
}

pub fn new_id() -> String {
    format!("custom-{}", uuid::Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builtins_parse_and_fill() {
        let b = builtins();
        assert_eq!(b.len(), 9);
        let j = b.iter().find(|t| t.id == "daily-journal").unwrap();
        assert_eq!(j.name, "Daily journal");
        let (title, body) = note_from(j, true, "2026-01-15");
        assert_eq!(title, "Daily journal 2026-01-15");
        assert!(body.starts_with("## Mood") && !body.contains("{{date}}"));
        let c = Template { id: "c".into(), name: "Mine".into(), body: "# x {{date}}".into() };
        assert_eq!(note_from(&c, false, "D"), ("Mine".into(), "# x D".into()));
    }

    #[test]
    fn custom_and_v4_seeding() {
        let v4 = json!([{ "id": 3, "name": " A ", "content": "body" }, { "name": "" }, "junk"]);
        let (t, seeded) = seed_custom(None, Some(&v4));
        assert!(seeded);
        assert_eq!(t, [Template { id: "v4-3".into(), name: "A".into(), body: "body".into() }]);
        let (t, seeded) = seed_custom(Some(&json!([{ "id": "x", "name": "N", "body": "" }, { "id": 1 }])), Some(&v4));
        assert!(!seeded);
        assert_eq!(t.len(), 1);
    }
}
