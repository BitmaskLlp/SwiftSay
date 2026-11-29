mod choices;
mod feedback;
mod worker;

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, SyncSender},
    },
    thread,
};

use swiftsay_audio::InputDevice;
use swiftsay_platform::{AutoPasteStatus, Backend, ShortcutEvent, ShortcutStatus};
use swiftsay_storage::{HistoryEntry, Settings};
use worker::Worker;

pub use choices::{
    ALL_PROVIDERS, format_shortcut, parse_shortcut, provider_label, provider_monogram,
    provider_tagline, shortcut_can_leak_text_on_hold, shortcut_keycaps, speech_vendor_for,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionSource {
    Saved,
    Session,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStatus {
    pub id: String,
    pub label: String,
    pub origin: String,
    pub connection: Option<ConnectionSource>,
}

pub enum Command {
    Start,
    Stop,
    Cancel,
    Retry,
    Dismiss,
    Refresh,
    TestMic,
    TestProvider(Settings),
    ResetSettings,
    SetTheme(ThemePreference),
    Save(Settings, SettingsGroup),
    SetShortcut(String),
    ConfigureShortcut,
    EnableAutoPaste,
    ConnectProvider {
        provider: String,
        custom_endpoint: Option<String>,
        key: String,
        persistent: bool,
    },
    SetDefaultProvider(String),
    Key {
        origin: String,
        key: String,
        persistent: bool,
    },
    ForgetKey(String),
    DeleteHistory(i64),
    ClearHistory,
    Shortcut(ShortcutEvent),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ThemePreference {
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub fn from_setting(value: Option<&str>) -> Self {
        match value {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
        }
    }

    fn setting(self) -> Option<String> {
        match self {
            Self::System => None,
            Self::Light => Some("light".into()),
            Self::Dark => Some("dark".into()),
        }
    }
}

#[derive(Clone, Copy)]
pub enum SettingsGroup {
    Dictation,
    Providers,
    Cleanup,
    Vocabulary,
    History,
}

#[derive(Clone, Default, PartialEq)]
pub enum Status {
    #[default]
    Ready,
    Listening {
        seconds: u64,
        level: f32,
        near_limit: bool,
    },
    Processing,
    Final {
        text: String,
        raw: String,
        message: String,
        confirm: bool,
    },
    Error {
        message: String,
        retry: bool,
    },
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub revision: u64,
    pub settings_resets: u64,
    pub settings: Settings,
    pub devices: Arc<[InputDevice]>,
    pub provider_statuses: Arc<[ProviderStatus]>,
    pub history: Arc<[HistoryEntry]>,
    pub status: Status,
    pub notice: Option<String>,
    pub shortcut_notice: Option<String>,
    pub shortcut_status: ShortcutStatus,
    pub auto_paste_status: AutoPasteStatus,
    pub auto_paste_notice: Option<String>,
    pub active_shortcut: Option<String>,
    pub backend: Option<Backend>,
    pub mic_level: Option<f32>,
}

#[derive(Clone)]
pub struct Controller {
    tx: SyncSender<Command>,
    state: Arc<Mutex<Snapshot>>,
    revisions: tokio::sync::watch::Receiver<u64>,
}

impl Controller {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::sync_channel(64);
        let state = Arc::new(Mutex::new(Snapshot::default()));
        let (revision_tx, revisions) = tokio::sync::watch::channel(0u64);
        let shared = Arc::clone(&state);
        let shortcut_tx = tx.clone();
        let _ = thread::Builder::new()
            .name("swiftsay-worker".into())
            .spawn(move || Worker::run(rx, shortcut_tx, shared, revision_tx));
        Self {
            tx,
            state,
            revisions,
        }
    }

    pub fn send(&self, command: Command) -> Result<(), &'static str> {
        self.tx.try_send(command).map_err(|err| match err {
            mpsc::TrySendError::Full(_) => "Dictation is busy. Try again in a moment.",
            mpsc::TrySendError::Disconnected(_) => "Dictation stopped. Reopen SwiftSay.",
        })
    }

    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.revisions.clone()
    }

    pub fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
