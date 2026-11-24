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

// ---- R2: data features (media, backups, export, secrets, importers), from desktop-v5/src/shared/api.ts ----------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaRef {
    pub hash: String,
    /// Put this in Markdown, e.g. `![](cognotez-media://<sha256>)`.
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    pub id: String,
    pub created_at: i64,
    pub bytes: u64,
    pub auto: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Md,
    Txt,
    Pdf,
}

impl ExportFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ExportFormat::Md => "md",
            ExportFormat::Txt => "txt",
            ExportFormat::Pdf => "pdf",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportAllResult {
    pub dir: std::path::PathBuf,
    pub notes: usize,
    pub locked_skipped: usize,
    pub media: usize,
}

/// The secrets the app keeps in the OS credential store (v5: SECRET_NAMES).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretName {
    OpenrouterApiKey,
    AiApiKey,
    GoogleOauthTokens,
    GoogleClientSecret,
    SyncDek,
}

impl SecretName {
    pub const ALL: [SecretName; 5] = [
        SecretName::OpenrouterApiKey,
        SecretName::AiApiKey,
        SecretName::GoogleOauthTokens,
        SecretName::GoogleClientSecret,
        SecretName::SyncDek,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SecretName::OpenrouterApiKey => "openrouter_api_key",
            SecretName::AiApiKey => "ai_api_key",
            SecretName::GoogleOauthTokens => "google_oauth_tokens",
            SecretName::GoogleClientSecret => "google_client_secret",
            SecretName::SyncDek => "sync_dek",
        }
    }

    /// v5's `secretName` guard.
    pub fn parse(s: &str) -> anyhow::Result<SecretName> {
        Self::ALL.into_iter().find(|n| n.as_str() == s).ok_or_else(|| crate::guards::invalid("unknown secret name"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretsStatus {
    pub backend: String,
    pub secure: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportSourceKind {
    LocalStorage,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSource {
    pub kind: ImportSourceKind,
    pub notes: usize,
    pub newest_updated_at: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportStats {
    pub notes: usize,
    pub tags: usize,
    pub media: usize,
    pub media_missing: usize,
    pub locked: usize,
    pub locked_without_cipher: usize,
    pub conversations: usize,
    pub skipped_existing: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlreadyImported {
    pub at: i64,
    pub stats: ImportStats,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportDetect {
    pub found: bool,
    pub sources: Vec<ImportSource>,
    pub already_imported: Option<AlreadyImported>,
}
