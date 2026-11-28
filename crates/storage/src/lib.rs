mod credentials;
mod history;

pub use credentials::{CredentialStatus, Credentials};
pub use history::{History, HistoryEntry};

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("The desktop did not provide a per-user storage directory")]
    MissingDirectory,
    #[error("The local file could not be read or written")]
    Io(#[from] io::Error),
    #[error("The settings file has an invalid format")]
    SettingsFormat(#[from] serde_json::Error),
    #[error("Settings version {0} requires a newer application")]
    UnsupportedSettings(u32),
    #[error("The local transcript database operation failed")]
    History(#[from] rusqlite::Error),
    #[error("Credential lookup requires an HTTPS origin without user information")]
    InvalidOrigin,
    #[error("The credential must be a nonempty API key without control characters")]
    InvalidCredential,
    #[error("The operating system credential store is locked or unavailable")]
    CredentialStoreUnavailable,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Settings {
    pub device: Option<String>,
    pub provider: String,
    pub model: Option<String>,
    pub language: Option<String>,
    pub keyterms: Vec<String>,
    pub shortcut: String,
    pub toggle: bool,
    pub history_retention_days: Option<u32>,
    pub cleanup_enabled: bool,
    pub custom_endpoint: Option<String>,
    pub cleanup_vendor: String,
    pub cleanup_model: Option<String>,
    pub dictionary: Vec<(String, String)>,
    pub snippets: Vec<(String, String)>,
    pub theme: Option<String>,
    pub setup_complete: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device: None,
            provider: "groq".into(),
            model: None,
            language: None,
            keyterms: Vec::new(),
            shortcut: "Ctrl+Shift+Space".into(),
            toggle: false,
            history_retention_days: None,
            cleanup_enabled: false,
            custom_endpoint: None,
            cleanup_vendor: "groq".into(),
            cleanup_model: None,
            dictionary: Vec::new(),
            snippets: Vec::new(),
            theme: None,
            setup_complete: false,
        }
    }
}

#[derive(Deserialize, Serialize)]
struct StoredSettings {
    #[serde(default)]
    version: u32,
    #[serde(flatten)]
    settings: Settings,
}

pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    pub fn open() -> Result<Self, StorageError> {
        Ok(Self::open_at(user_directory(false)?.join("settings.json")))
    }

    pub fn open_at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn load(&self) -> Result<Settings, StorageError> {
        Ok(self.read()?.settings)
    }

    pub fn migrate(&self) -> Result<Settings, StorageError> {
        let stored = self.read()?;
        if stored.version < SCHEMA_VERSION {
            self.save(&stored.settings)?;
        }
        Ok(stored.settings)
    }

    fn read(&self) -> Result<StoredSettings, StorageError> {
        let stored = match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<StoredSettings>(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => StoredSettings {
                version: SCHEMA_VERSION,
                settings: Settings::default(),
            },
            Err(error) => return Err(error.into()),
        };
        if stored.version > SCHEMA_VERSION {
            return Err(StorageError::UnsupportedSettings(stored.version));
        }
        Ok(stored)
    }

    pub fn save(&self, settings: &Settings) -> Result<(), StorageError> {
        let directory = parent_directory(&self.path);
        create_private_directory(directory)?;
        let mut temp = tempfile::NamedTempFile::new_in(directory)?;
        let stored = StoredSettings {
            version: SCHEMA_VERSION,
            settings: settings.clone(),
        };
        serde_json::to_writer_pretty(&mut temp, &stored)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|error| error.error)?;
        #[cfg(unix)]
        fs::File::open(directory)?.sync_all()?;
        Ok(())
    }

    pub fn reset(&self) -> Result<Settings, StorageError> {
        let settings = Settings::default();
        self.save(&settings)?;
        Ok(settings)
    }
}

fn parent_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn user_directory(data: bool) -> Result<PathBuf, StorageError> {
    #[cfg(windows)]
    let base = absolute_env(if data { "LOCALAPPDATA" } else { "APPDATA" });
    #[cfg(not(windows))]
    let base = if data {
        absolute_env("XDG_DATA_HOME")
            .or_else(|| absolute_env("HOME").map(|home| home.join(".local/share")))
    } else {
        absolute_env("XDG_CONFIG_HOME")
            .or_else(|| absolute_env("HOME").map(|home| home.join(".config")))
    };
    base.map(|base| base.join("swiftsay"))
        .ok_or(StorageError::MissingDirectory)
}

fn absolute_env(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_migrate_persist_on_restart_and_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        fs::write(&path, r#"{"provider":"openai","toggle":true}"#).unwrap();
        let settings = SettingsStore::open_at(&path).migrate().unwrap();
        assert_eq!(settings.provider, "openai");
        assert!(settings.toggle);
        assert_eq!(settings.shortcut, Settings::default().shortcut);
        assert_eq!(SettingsStore::open_at(&path).load().unwrap(), settings);

        let persisted: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(persisted["version"], SCHEMA_VERSION);
        assert_eq!(
            SettingsStore::open_at(&path).reset().unwrap(),
            Settings::default()
        );
        assert_eq!(
            SettingsStore::open_at(&path).load().unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn invalid_or_future_settings_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let contents = b"{\"version\":99}";
        fs::write(&path, contents).unwrap();
        assert!(matches!(
            SettingsStore::open_at(&path).migrate(),
            Err(StorageError::UnsupportedSettings(99))
        ));
        assert_eq!(fs::read(&path).unwrap(), contents);
    }

    #[test]
    fn session_secret_is_scoped_to_origin_and_never_written_to_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let endpoint = "https://api.example.com:443/v1/speech";
        let secret = "sentinel-credential-591e0c";
        let credentials = Credentials::default();
        credentials.set_for_session(endpoint, secret).unwrap();
        let retrieved = credentials
            .get("https://API.EXAMPLE.COM/v2/cleanup")
            .unwrap();
        assert!(retrieved.as_deref() == Some(secret));
        assert_eq!(
            credentials.status("https://api.example.com"),
            CredentialStatus::Session
        );
        assert_eq!(
            credentials.status("http://insecure.example.com"),
            CredentialStatus::Missing
        );
        assert!(matches!(
            credentials.get("http://api.example.com/v2/cleanup"),
            Err(StorageError::InvalidOrigin)
        ));
        SettingsStore::open_at(&path)
            .save(&Settings {
                custom_endpoint: Some(endpoint.to_owned()),
                ..Settings::default()
            })
            .unwrap();
        let saved = fs::read_to_string(path).unwrap();
        assert!(!saved.contains(secret));
    }
}
