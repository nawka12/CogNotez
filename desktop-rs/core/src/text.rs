//! UI-free text helpers, ported from desktop-v5/src/renderer/src/lib/{tags,text}.ts.
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

/// One tag from user text: no leading '#', spaces become '-', slashes tidied. None if unusable.
pub fn clean_tag(raw: &str) -> Option<String> {
    static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    static SLASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/{2,}").unwrap());
    let s = raw.trim().trim_start_matches('#');
    let s = SPACES.replace_all(s, "-");
    let s = SLASHES.replace_all(&s, "/");
    let s = s.trim_matches('/');
    (!s.is_empty() && s.encode_utf16().count() <= 100 && !s.chars().any(|c| c.is_control())).then(|| s.to_string())
}

/// Adds cleaned names to an existing list, skipping case-insensitive duplicates.
pub fn merge_tags(existing: &[String], add: &[&str]) -> Vec<String> {
    let mut seen: HashSet<String> = existing.iter().map(|t| t.to_lowercase()).collect();
    let mut out = existing.to_vec();
    for t in add.iter().filter_map(|raw| clean_tag(raw)) {
        if seen.insert(t.to_lowercase()) {
            out.push(t);
        }
    }
    out
}

/// "work, #ideas/new,, a b" -> ["work", "ideas/new", "a-b"].
pub fn parse_tag_input(text: &str) -> Vec<String> {
    merge_tags(&[], &text.split([',', '\n']).collect::<Vec<_>>())
}

#[derive(Debug, Clone, PartialEq)]
pub struct TagRow {
    pub path: String,
    pub label: String,
    pub depth: usize,
    pub count: usize,
}

/// Flat, depth-indented rows for the tag tree. Parents are implied by 'a/b' and counted with their children.
pub fn tag_rows<'a>(names: impl IntoIterator<Item = &'a str>, note_tags: impl IntoIterator<Item = &'a [String]>) -> Vec<TagRow> {
    let mut paths: HashMap<String, String> = HashMap::new(); // lower -> display
    for name in names {
        let parts: Vec<&str> = name.split('/').collect();
        for i in 1..=parts.len() {
            let p = parts[..i].join("/");
            paths.entry(p.to_lowercase()).or_insert(p);
        }
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for tags in note_tags {
        let mut seen = HashSet::new();
        for tag in tags {
            let parts: Vec<String> = tag.to_lowercase().split('/').map(String::from).collect();
            for i in 1..=parts.len() {
                seen.insert(parts[..i].join("/"));
            }
        }
        for p in seen {
            *counts.entry(p).or_default() += 1;
        }
    }
    let mut rows: Vec<String> = paths.into_values().collect();
    rows.sort_by_key(|p| p.to_lowercase().split('/').map(String::from).collect::<Vec<_>>());
    rows.into_iter()
        .map(|path| TagRow {
            label: path.rsplit('/').next().unwrap_or(&path).to_string(),
            depth: path.matches('/').count(),
            count: counts.get(&path.to_lowercase()).copied().unwrap_or(0),
            path,
        })
        .collect()
}

/// Markdown with syntax marks removed, so word counts see only prose.
pub fn plain_text(md: &str) -> String {
    static FENCE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^ {0,3}(```|~~~).*$").unwrap());
    static IMAGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!\[([^\]]*)\]\([^)]*\)").unwrap());
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]]*)\]\([^)]*\)").unwrap());
    static LEAD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\s{0,3}(?:#{1,6}|>|[-*+]|\d+[.)])\s+(?:\[[ xX]\]\s+)?").unwrap());
    static MARKS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[*_`~]").unwrap());
    let s = FENCE.replace_all(md, " ");
    let s = IMAGE.replace_all(&s, "$1");
    let s = LINK.replace_all(&s, "$1");
    let s = LEAD.replace_all(&s, "");
    MARKS.replace_all(&s, "").into_owned()
}

/// Words in the prose. CJK runs count per character, like Intl.Segmenter's word-like segments roughly do.
// ponytail: whitespace words + per-char CJK; ICU word segmentation if a translator reports bad counts.
pub fn count_words(md: &str) -> usize {
    let cjk = |c: char| matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af);
    plain_text(md)
        .split_whitespace()
        .map(|w| {
            let n = w.chars().filter(|&c| cjk(c)).count();
            let rest = w.chars().any(|c| c.is_alphanumeric() && !cjk(c));
            n + usize::from(rest)
        })
        .sum()
}

/// About 230 words per minute, never below one minute.
pub fn reading_minutes(words: usize) -> usize {
    ((words as f64 / 230.0).round() as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_parse_and_clean() {
        assert_eq!(parse_tag_input("work, #ideas/new,, a b"), ["work", "ideas/new", "a-b"]);
        assert_eq!(parse_tag_input("A, a, //x//y//"), ["A", "x/y"]);
        assert_eq!(clean_tag("  "), None);
        assert_eq!(merge_tags(&["Work".into()], &["work", "play"]), ["Work", "play"]);
    }

    #[test]
    fn tag_rows_imply_parents_and_count_notes_once() {
        let notes: Vec<Vec<String>> = vec![vec!["a/b".into(), "a/c".into()], vec!["A".into()], vec!["z".into()]];
        let rows = tag_rows(["a/b", "a/c", "z"], notes.iter().map(|v| v.as_slice()));
        let got: Vec<(&str, usize, usize)> = rows.iter().map(|r| (r.path.as_str(), r.depth, r.count)).collect();
        assert_eq!(got, [("a", 0, 2), ("a/b", 1, 1), ("a/c", 1, 1), ("z", 0, 1)]);
        assert_eq!(rows[1].label, "b");
    }

    #[test]
    fn words_skip_markdown() {
        assert_eq!(count_words("# Title\n\n- [x] one **two**\n```rust\n[link](http://x) ![img](y)"), 5);
        assert_eq!(count_words("日本語 text"), 4);
        assert_eq!(count_words(""), 0);
        assert_eq!(reading_minutes(0), 1);
        assert_eq!(reading_minutes(460), 2);
    }
}
