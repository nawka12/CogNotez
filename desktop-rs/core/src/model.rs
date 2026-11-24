//! The data contract, ported from desktop-v5/src/shared/api.ts. Field names serialize camelCase like v5.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub pinned: bool,
    pub locked: bool,
    /// Some(true) while a locked note's key is held in memory (body is then plaintext). None for plain notes.
    pub unlocked: Option<bool>,
    pub tags: Vec<String>,
    /// Set on a conflicted copy created by sync: the id of the note it was split from.
    pub conflict_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSummary {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub updated_at: i64,
    pub pinned: bool,
    pub locked: bool,
    pub tags: Vec<String>,
    pub conflict_of: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoteInput {
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// Only the given fields change. `clear_conflict` = "Keep both" on a conflicted copy (v5: `conflictOf: null`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NotePatch {
    pub id: String,
    pub title: Option<String>,
    pub body: Option<String>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
    pub clear_conflict: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ListFilter {
    All,
    Pinned,
    Trash,
    Tag(String),
}
