//! Notes to Markdown or plain text, and the "export everything" folder, ported from desktop-v5/src/main/export.ts.
//! No dialogs: callers pass paths. v5's `noteHtml` exists only to feed the PDF window, so it is not ported.
use crate::guards;
use crate::media::MEDIA_SCHEME;
use crate::model::{ExportAllResult, ExportFormat, ListFilter, Note};
use crate::store::Store;
use anyhow::{Result, bail};
use chrono::DateTime;
use regex::Regex;
use rusqlite::OptionalExtension;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use unicode_normalization::UnicodeNormalization;

pub fn mime_ext(mime: &str) -> Option<&'static str> {
    Some(match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        _ => return None,
    })
}

/// A YAML double-quoted string is a JSON string, so JSON is the escaper.
fn q(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

/// JS `new Date(ms).toISOString()`
fn iso(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn note_markdown(n: &Note, with_pinned: bool) -> String {
    let mut fm = vec![
        format!("title: {}", q(&n.title)),
        format!("tags: [{}]", n.tags.iter().map(|t| q(t)).collect::<Vec<_>>().join(", ")),
        format!("created: {}", iso(n.created_at)),
        format!("updated: {}", iso(n.updated_at)),
    ];
    if with_pinned {
        fm.push(format!("pinned: {}", n.pinned));
    }
    format!("---\n{}\n---\n\n{}", fm.join("\n"), n.body)
}

pub fn note_text(title: &str, body: &str) -> String {
    format!("{title}\n\n{body}")
}

pub fn slugify(title: &str) -> String {
    static NON: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap());
    let lower: String = title.nfkc().collect::<String>().to_lowercase();
    let dashed = NON.replace_all(&lower, "-");
    let trimmed = dashed.trim_matches('-');
    // slice(0, 60) counts UTF-16 units like the JS original; never cut a char in half
    let mut units = 0;
    let cut: String = trimmed
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 60
        })
        .collect();
    let s = cut.trim_end_matches('-');
    if s.is_empty() { "untitled".into() } else { s.into() }
}

/// What the save dialog should offer: `<slug>.<ext>`.
pub fn default_file_name(title: &str, format: ExportFormat) -> String {
    format!("{}.{}", slugify(title), format.ext())
}

/// v5 `exporter:note` without the dialog: the file contents for md or txt. Locked notes are never exported, not even
/// while unlocked. ponytail: PDF used Electron's printToPDF; add it once the app has an HTML-to-PDF path.
pub fn export_note(store: &Store, id: &str, format: ExportFormat) -> Result<String> {
    let note = store.get(guards::id(id)?)?;
    if note.locked {
        bail!("note is locked");
    }
    match format {
        ExportFormat::Md => Ok(note_markdown(&note, false)),
        ExportFormat::Txt => Ok(note_text(&note.title, &note.body)),
        ExportFormat::Pdf => bail!("pdf export is not available yet"),
    }
}

pub fn export_note_to(store: &Store, id: &str, format: ExportFormat, path: &Path) -> Result<()> {
    fs::write(path, export_note(store, id, format)?)?;
    Ok(())
}

/// Writes every live, unlocked note to `dir` as <slug>.md, copies the media they use to `media/`, and rewrites
/// cognotez-media:// links to relative paths. Locked notes are never exported, only listed by title.
/// Existing files are never overwritten.
pub fn export_all_markdown(store: &Store, media_dir: &Path, dir: &Path) -> Result<ExportAllResult> {
    static MEDIA_URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("{MEDIA_SCHEME}://([0-9a-fA-F]{{64}})")).unwrap());
    fs::create_dir_all(dir)?;
    let mut taken = HashSet::new();
    let mut unique = |base: &str| {
        for i in 1.. {
            let name = if i == 1 { base.to_string() } else { format!("{base}-{i}") };
            if !taken.contains(&name) && !dir.join(format!("{name}.md")).exists() {
                taken.insert(name.clone());
                return name;
            }
        }
        unreachable!()
    };
    let mut copied = HashSet::new();
    let mut locked: Vec<String> = Vec::new();
    let mut notes = 0;

    for s in store.list(&ListFilter::All)? {
        if s.locked {
            locked.push(if s.title.is_empty() { "Untitled".into() } else { s.title });
            continue;
        }
        let mut n = store.get(&s.id)?;
        if n.locked {
            continue; // locked between the list and the read
        }
        let mut failed: Option<anyhow::Error> = None;
        n.body = MEDIA_URL
            .replace_all(&n.body, |c: &regex::Captures| {
                let whole = c[0].to_string();
                let hash = c[1].to_lowercase();
                let mime: Option<String> = store
                    .db
                    .query_row("SELECT mime FROM media WHERE hash = ?", [&hash], |r| r.get(0))
                    .optional()
                    .unwrap_or(None);
                let src = media_dir.join(&hash);
                let Some(mime) = mime.filter(|_| src.exists()) else { return whole };
                let rel = format!("media/{hash}.{}", mime_ext(&mime).unwrap_or("bin"));
                if !copied.contains(&hash) {
                    let r = fs::create_dir_all(dir.join("media")).and_then(|()| fs::copy(&src, dir.join(&rel)));
                    if let Err(e) = r {
                        failed.get_or_insert(e.into());
                        return whole;
                    }
                    copied.insert(hash);
                }
                rel
            })
            .into_owned();
        if let Some(e) = failed {
            return Err(e);
        }
        fs::write(dir.join(format!("{}.md", unique(&slugify(&n.title)))), note_markdown(&n, true))?;
        notes += 1;
    }
    if !locked.is_empty() {
        fs::write(
            dir.join("_locked-notes-not-exported.txt"),
            format!("Locked notes are never exported.\n\n{}\n", locked.join("\n")),
        )?;
    }
    Ok(ExportAllResult { dir: dir.to_path_buf(), notes, locked_skipped: locked.len(), media: copied.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::Media;
    use crate::model::NoteInput;
    use base64::Engine;

    fn png() -> Vec<u8> {
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/q842iQAAAABJRU5ErkJggg==")
            .unwrap()
    }
    fn sample() -> Note {
        Note {
            id: "x".into(),
            title: "Plan: \"Q3\"".into(),
            body: "Hello\n\n- [ ] task".into(),
            created_at: 1767323045000, // 2026-01-02T03:04:05Z
            updated_at: 1767398400000, // 2026-01-03T00:00:00Z
            deleted_at: None,
            pinned: true,
            locked: false,
            unlocked: None,
            tags: vec!["work/projects".into(), "idea".into()],
            conflict_of: None,
        }
    }
    fn create(s: &Store, title: &str, body: &str, tags: &[&str]) -> String {
        let tags = Some(tags.iter().map(|t| t.to_string()).collect());
        s.create(NoteInput { title: Some(title.into()), body: Some(body.into()), tags }).unwrap().id
    }
    fn sorted_names(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn md_export_has_yaml_front_matter_then_the_body_and_txt_has_title_blank_line_body() {
        let n = sample();
        assert_eq!(
            note_markdown(&n, false),
            "---\ntitle: \"Plan: \\\"Q3\\\"\"\ntags: [\"work/projects\", \"idea\"]\ncreated: 2026-01-02T03:04:05.000Z\nupdated: 2026-01-03T00:00:00.000Z\n---\n\nHello\n\n- [ ] task"
        );
        assert!(note_markdown(&n, true).contains("\npinned: true\n---"));
        assert_eq!(note_text(&n.title, &n.body), "Plan: \"Q3\"\n\nHello\n\n- [ ] task");
    }

    #[test]
    fn slugs_are_readable_and_never_empty() {
        assert_eq!(slugify("Plan: Q3 / Roadmap!"), "plan-q3-roadmap");
        assert_eq!(slugify("日本語 メモ"), "日本語-メモ");
        assert_eq!(slugify("???"), "untitled");
        assert_eq!(slugify("ＡＢＣ　ｄｅｆ"), "abc-def"); // NFKC
        assert_eq!(slugify(&format!("{}-tail", "a".repeat(59))), "a".repeat(59)); // cut at 60, trailing dash dropped
        assert_eq!(default_file_name("Hi There", ExportFormat::Txt), "hi-there.txt");
    }

    #[test]
    fn export_note_refuses_locked_notes_and_pdf() {
        let s = Store::open_in_memory().unwrap();
        let id = create(&s, "T", "B", &[]);
        assert_eq!(export_note(&s, &id, ExportFormat::Txt).unwrap(), "T\n\nB");
        assert!(export_note(&s, &id, ExportFormat::Md).unwrap().ends_with("---\n\nB"));
        assert!(export_note(&s, &id, ExportFormat::Pdf).is_err());
        s.db.execute("UPDATE notes SET locked = 1 WHERE id = ?", [&id]).unwrap();
        assert_eq!(export_note(&s, &id, ExportFormat::Md).unwrap_err().to_string(), "note is locked");
    }

    #[test]
    fn export_all_unique_names_media_copied_links_rewritten_locked_skipped_but_listed() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open_in_memory().unwrap();
        let media = Media::new(d.path().join("media")).unwrap();
        let r = media.import_bytes(&s, &png(), "image/png").unwrap();
        create(&s, "Same", &format!("![pic]({}) and {}", r.url, r.url), &["t"]);
        create(&s, "Same", "second", &[]);
        let gone = create(&s, "Gone", "in trash", &[]);
        s.trash(&gone).unwrap();
        let secret = create(&s, "Diary", "top secret plaintext", &[]);
        s.db.execute("UPDATE notes SET locked = 1 WHERE id = ?", [&secret]).unwrap();
        create(&s, "Broken", &format!("![x](cognotez-media://{})", "b".repeat(64)), &[]);

        let out = d.path().join("out");
        let res = export_all_markdown(&s, media.dir(), &out).unwrap();
        assert_eq!((res.notes, res.locked_skipped, res.media), (3, 1, 1));
        assert_eq!(sorted_names(&out), ["_locked-notes-not-exported.txt", "broken.md", "media", "same-2.md", "same.md"]);
        assert_eq!(sorted_names(&out.join("media")), [format!("{}.png", r.hash)]);
        assert_eq!(fs::read(out.join("media").join(format!("{}.png", r.hash))).unwrap(), png());
        let texts: Vec<String> = ["same.md", "same-2.md"].iter().map(|f| fs::read_to_string(out.join(f)).unwrap()).collect();
        let with_img = texts.iter().find(|t| t.contains("media/")).unwrap();
        assert!(with_img.contains(&format!("![pic](media/{0}.png) and media/{0}.png", r.hash)));
        assert!(!with_img.contains("cognotez-media://"));
        assert!(with_img.contains("pinned: false"));
        assert!(fs::read_to_string(out.join("broken.md")).unwrap().contains(&format!("cognotez-media://{}", "b".repeat(64))));
        assert!(fs::read_to_string(out.join("_locked-notes-not-exported.txt")).unwrap().contains("Diary"));
        let all: String = sorted_names(&out)
            .iter()
            .filter(|f| f.ends_with(".md") || f.ends_with(".txt"))
            .map(|f| fs::read_to_string(out.join(f)).unwrap())
            .collect();
        assert!(!all.contains("top secret"));
        assert!(!out.join("diary.md").exists());

        // exporting again never overwrites
        let again = export_all_markdown(&s, media.dir(), &out).unwrap();
        assert_eq!(again.notes, 3);
        assert!(out.join("same-3.md").exists());
    }
}
