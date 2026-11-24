//! API keys, OAuth tokens and the sync DEK. v5 kept them as `safeStorage` ciphertext in secrets.json; here they live in
//! the OS credential store (Secret Service on Linux, Keychain on macOS, Credential Manager on Windows) through the
//! `keyring` crate: service "cognotez-v5", one entry per `SecretName`. Electron's secrets.json is not migrated (later).
//! `get` is for in-process features only; the UI never needs a way to read a secret back.
use crate::guards::invalid;
use crate::model::{SecretName, SecretsStatus};
use anyhow::{Result, anyhow};
use keyring_core::api::CredentialStore;
use keyring_core::{Entry, Error};
use std::sync::Arc;

pub const SERVICE: &str = "cognotez-v5";
/// v5's `LIMITS.secret`, in UTF-16 units.
pub const SECRET_MAX: usize = 16 * 1024;

/// What importers need from a secret store (v5: `Pick<Secrets, 'has' | 'set'>`), so tests can pass a fake.
pub trait SecretSink {
    fn has(&self, name: SecretName) -> bool;
    fn set(&self, name: SecretName, value: &str) -> Result<()>;
}

pub struct Secrets {
    store: Option<Arc<CredentialStore>>,
    backend: &'static str,
}

fn unavailable() -> anyhow::Error {
    anyhow!("secure storage is unavailable")
}

impl Secrets {
    /// The platform's credential store. Never fails: when there is none (no Secret Service on the session bus, say),
    /// `status().secure` is false and `set` says "secure storage is unavailable".
    pub fn system() -> Secrets {
        let backend = if cfg!(target_os = "macos") {
            "keychain"
        } else if cfg!(windows) {
            "wincred"
        } else {
            "secret-service"
        };
        // Initialising the store (one-time) registers it as keyring-core's default; entries are built on it directly.
        let store = match keyring::Entry::store_status() {
            Ok(()) => keyring_core::get_default_store(),
            Err(_) => None,
        };
        Secrets { store, backend }
    }

    /// Any keyring-core store (tests pass `keyring_core::mock::Store`).
    pub fn with_store(store: Arc<CredentialStore>, backend: &'static str) -> Secrets {
        Secrets { store: Some(store), backend }
    }

    fn entry(&self, name: SecretName) -> Result<Entry> {
        let store = self.store.as_ref().ok_or_else(unavailable)?;
        Entry::new_in_store(store, SERVICE, name.as_str()).map_err(|e| anyhow!("secure storage error: {e}"))
    }

    /// Validates like v5's `secretValue`: 1 to 16 K characters.
    pub fn set(&self, name: SecretName, value: &str) -> Result<()> {
        if value.is_empty() {
            return Err(invalid("value must not be empty"));
        }
        if value.encode_utf16().count() > SECRET_MAX {
            return Err(invalid(format!("value is too long (max {SECRET_MAX})")));
        }
        self.entry(name)?.set_password(value).map_err(|e| anyhow!("secure storage error: {e}"))
    }

    /// For in-process features only.
    pub fn get(&self, name: SecretName) -> Result<Option<String>> {
        match self.entry(name)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow!("secure storage error: {e}")),
        }
    }

    /// False when the store can't be read (locked keyring, no daemon): `status()` tells why.
    pub fn has(&self, name: SecretName) -> bool {
        matches!(self.get(name), Ok(Some(_)))
    }

    /// Deleting something that is not there is fine.
    pub fn delete(&self, name: SecretName) -> Result<()> {
        match self.entry(name)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow!("secure storage error: {e}")),
        }
    }

    /// Probes the store with a read: a missing entry is fine, a platform failure (daemon missing, keyring locked) is not.
    pub fn status(&self) -> SecretsStatus {
        let secure = self.get(SecretName::SyncDek).is_ok();
        SecretsStatus { backend: if self.store.is_some() { self.backend } else { "none" }.into(), secure }
    }
}

impl SecretSink for Secrets {
    fn has(&self, name: SecretName) -> bool {
        Secrets::has(self, name)
    }
    fn set(&self, name: SecretName, value: &str) -> Result<()> {
        Secrets::set(self, name, value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::mock;

    // Mock store only: these tests never touch the real credential store.
    fn mocked() -> Secrets {
        Secrets::with_store(mock::Store::new().unwrap(), "mock")
    }

    #[test]
    fn set_get_has_delete_round_trip_one_entry_per_name() {
        let s = mocked();
        assert!(!s.has(SecretName::OpenrouterApiKey));
        s.set(SecretName::OpenrouterApiKey, "sk-secret").unwrap();
        s.set(SecretName::SyncDek, "dek").unwrap();
        assert!(s.has(SecretName::OpenrouterApiKey));
        assert_eq!(s.get(SecretName::OpenrouterApiKey).unwrap().as_deref(), Some("sk-secret"));
        assert_eq!(s.get(SecretName::SyncDek).unwrap().as_deref(), Some("dek"));
        assert_eq!(s.get(SecretName::AiApiKey).unwrap(), None);
        s.delete(SecretName::OpenrouterApiKey).unwrap();
        assert!(!s.has(SecretName::OpenrouterApiKey));
        assert_eq!(s.get(SecretName::OpenrouterApiKey).unwrap(), None);
        assert!(s.has(SecretName::SyncDek)); // others untouched
        s.delete(SecretName::OpenrouterApiKey).unwrap(); // deleting twice is fine
    }

    #[test]
    fn uses_the_v5_names_under_the_cognotez_v5_service() {
        let names: Vec<_> = SecretName::ALL.iter().map(|n| n.as_str()).collect();
        assert_eq!(names, ["openrouter_api_key", "ai_api_key", "google_oauth_tokens", "google_client_secret", "sync_dek"]);
        assert_eq!(SERVICE, "cognotez-v5");
        assert_eq!(SecretName::parse("ai_api_key").unwrap(), SecretName::AiApiKey);
        assert!(SecretName::parse("nope").unwrap_err().to_string().contains("unknown secret name"));
        assert_eq!(serde_json::to_string(&SecretName::GoogleOauthTokens).unwrap(), "\"google_oauth_tokens\"");
    }

    #[test]
    fn validates_values_like_v5() {
        let s = mocked();
        assert!(s.set(SecretName::AiApiKey, "").unwrap_err().to_string().contains("must not be empty"));
        assert!(s.set(SecretName::AiApiKey, &"x".repeat(SECRET_MAX + 1)).unwrap_err().to_string().contains("too long"));
        s.set(SecretName::AiApiKey, &"x".repeat(SECRET_MAX)).unwrap();
    }

    #[test]
    fn refuses_to_store_when_there_is_no_store_and_reports_status() {
        let none = Secrets { store: None, backend: "secret-service" };
        assert_eq!(none.set(SecretName::SyncDek, "x").unwrap_err().to_string(), "secure storage is unavailable");
        assert!(!none.has(SecretName::SyncDek));
        assert_eq!(none.status(), SecretsStatus { backend: "none".into(), secure: false });
        assert_eq!(mocked().status(), SecretsStatus { backend: "mock".into(), secure: true });
    }

    #[test]
    fn a_store_failure_reads_as_not_secure() {
        let store = mock::Store::new().unwrap();
        let s = Secrets::with_store(store.clone(), "mock");
        let e = Entry::new_in_store(&(store as Arc<CredentialStore>), SERVICE, "sync_dek").unwrap();
        e.as_any().downcast_ref::<mock::Cred>().unwrap().set_error(Error::NoStorageAccess("locked".into()));
        assert!(!s.status().secure);
        assert!(s.status().secure); // the injected error is spent
    }
}
