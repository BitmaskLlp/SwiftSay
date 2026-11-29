mod dictation;
mod preferences;
mod provider;

use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, SyncSender},
    },
    time::{Duration, Instant, SystemTime},
};

use swiftsay_audio::Microphone;
use swiftsay_core::SessionId;
use swiftsay_formatting::{Phrase, Vocabulary};
use swiftsay_platform::{
    AutoPasteStatus, Platform, Shortcut, ShortcutEvent, ShortcutStatus, Target,
};
use swiftsay_providers::{ServiceError, SpeechAdapter};
use swiftsay_session::{Phase, Session};
use swiftsay_storage::{Credentials, History, SettingsStore};

use super::{
    Command, Snapshot, Status,
    choices::{normalize_portal_shortcut, parse_shortcut},
};

struct Capturing {
    mic: Microphone,
    started: Instant,
    target: Option<Target>,
    speech: SpeechAdapter,
}

type UploadResult = Result<(String, String), (ServiceError, Vec<u8>)>;

struct Upload {
    task: tokio::task::JoinHandle<()>,
    rx: Receiver<UploadResult>,
    duration: Duration,
    target: Option<Target>,
    id: SessionId,
    released_at: Instant,
}

struct Retry {
    expires: Instant,
    available: Instant,
    wav: Vec<u8>,
    duration: Duration,
}

pub(super) struct Worker {
    session: Session,
    view: Snapshot,
    already_running: bool,
    confirmation: Option<Target>,
    confirm_pressed: bool,
    confirm_at: Option<Instant>,
    store: Option<SettingsStore>,
    history: Option<History>,
    vocabulary: Arc<Vocabulary>,
    last_shortcut_revision: u64,
    settings_readable: bool,
    platform: Option<Platform>,
    credentials: Credentials,
    runtime: tokio::runtime::Runtime,
    capture: Option<Capturing>,
    test_mic: Option<(Microphone, Instant)>,
    upload: Option<Upload>,
    retry: Option<Retry>,
    test_provider: Option<Receiver<Result<(), ServiceError>>>,
}

impl Worker {
    pub(super) fn run(
        rx: Receiver<Command>,
        shortcut_tx: SyncSender<Command>,
        shared: Arc<Mutex<Snapshot>>,
        revision_tx: tokio::sync::watch::Sender<u64>,
    ) {
        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("swiftsay-net")
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(_) => {
                let mut snapshot = shared.lock().unwrap();
                snapshot.status = Status::Error {
                    message: "The dictation service could not start. Reopen SwiftSay.".into(),
                    retry: false,
                };
                snapshot.revision += 1;
                revision_tx.send_replace(snapshot.revision);
                return;
            }
        };
        let mut worker = Self {
            session: Session::default(),
            view: Snapshot::default(),
            already_running: false,
            confirmation: None,
            confirm_pressed: false,
            confirm_at: None,
            store: None,
            history: None,
            vocabulary: Arc::new(Vocabulary::default()),
            last_shortcut_revision: 0,
            settings_readable: false,
            platform: None,
            credentials: Credentials::default(),
            runtime,
            capture: None,
            test_mic: None,
            upload: None,
            retry: None,
            test_provider: None,
        };
        match SettingsStore::open() {
            Ok(store) => {
                match store.migrate() {
                    Ok(settings) => {
                        worker.view.settings = settings;
                        worker.settings_readable = true;
                        worker.rebuild_vocabulary();
                    }
                    Err(error) => worker.view.notice = Some(error.to_string()),
                }
                worker.store = Some(store);
            }
            Err(error) => worker.view.notice = Some(error.to_string()),
        }
        let (startup_shortcut, invalid_shortcut_notice) =
            match parse_shortcut(&worker.view.settings.shortcut) {
                Ok(shortcut) => (shortcut, None),
                Err(error) => (Shortcut::default(), Some(error)),
            };
        match Platform::start(startup_shortcut, move |event| {
            let _ = shortcut_tx.try_send(Command::Shortcut(event));
        }) {
            Ok(platform) => {
                platform.set_toggle_mode(worker.view.settings.toggle);
                worker.last_shortcut_revision = platform.shortcut_revision();
                worker.view.shortcut_notice =
                    invalid_shortcut_notice.or_else(|| platform.shortcut_error());
                worker.view.shortcut_status = platform.shortcut_status();
                worker.view.auto_paste_status = platform.auto_paste_status();
                worker.view.auto_paste_notice = platform.auto_paste_notice();
                worker.view.active_shortcut = platform
                    .active_shortcut()
                    .map(|raw| normalize_portal_shortcut(&raw));
                worker.view.backend = Some(platform.backend());
                worker.platform = Some(platform);
            }
            Err(error) => {
                worker.already_running = error.is_already_running();
                worker.view.shortcut_notice = Some(error.to_string());
                worker.view.shortcut_status = ShortcutStatus::Unavailable;
                worker.view.auto_paste_status = AutoPasteStatus::Unavailable;
                if worker.already_running {
                    worker.error(
                        "SwiftSay is open in another window. Use that window to dictate.",
                        false,
                    );
                }
            }
        }
        worker.refresh();
        worker.publish(&shared, &revision_tx);
        let mut last_tick = SystemTime::now();
        loop {
            let timeout = worker.poll_interval();
            let mut changed = match rx.recv_timeout(timeout) {
                Ok(command) => {
                    worker.handle(command);
                    true
                }
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if last_tick
                .elapsed()
                .is_ok_and(|delay| delay > Duration::from_secs(5))
                && worker.session.phase() != Phase::Idle
            {
                worker.cancel();
                worker.error(
                    "The desktop stopped responding during dictation. Record again.",
                    false,
                );
                changed = true;
            }
            last_tick = SystemTime::now();
            if worker.tick() || changed {
                worker.publish(&shared, &revision_tx);
            }
        }
        worker.cancel();
    }

    fn poll_interval(&self) -> Duration {
        if self.capture.is_some() || self.test_mic.is_some() {
            Duration::from_millis(33)
        } else if self.upload.is_some() || self.test_provider.is_some() || self.confirm_at.is_some()
        {
            Duration::from_millis(25)
        } else {
            Duration::from_millis(250)
        }
    }

    pub(super) fn rebuild_vocabulary(&mut self) {
        let phrases = |values: &[(String, String)]| {
            values
                .iter()
                .map(|(spoken, replacement)| Phrase::new(spoken.clone(), replacement.clone()))
                .collect()
        };
        self.vocabulary = Arc::new(Vocabulary::new(
            phrases(&self.view.settings.dictionary),
            phrases(&self.view.settings.snippets),
        ));
    }

    pub(super) fn history_db(&mut self) -> Result<&History, swiftsay_storage::StorageError> {
        if self.history.is_none() {
            self.history = Some(History::open()?);
        }
        Ok(self.history.as_ref().expect("history initialized"))
    }

    fn publish(&mut self, shared: &Mutex<Snapshot>, revision_tx: &tokio::sync::watch::Sender<u64>) {
        self.view.revision = self.view.revision.wrapping_add(1);
        *shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = self.view.clone();
        revision_tx.send_replace(self.view.revision);
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Start => self.start(false),
            Command::Stop => self.stop(),
            Command::Cancel | Command::Shortcut(ShortcutEvent::Cancel) => self.cancel(),
            Command::Retry => self.retry_upload(),
            Command::TestProvider(settings) => self.test_provider(settings),
            Command::Dismiss if self.session.phase() == Phase::Idle => {
                self.view.status = Status::Ready;
                self.retry = None;
                self.clear_confirmation();
            }
            Command::Dismiss => {}
            Command::Refresh => self.refresh(),
            Command::ResetSettings => self.reset_settings(),
            Command::SetTheme(theme) => self.set_theme(theme),
            Command::TestMic => self.test_mic(),
            Command::Save(settings, group) => self.save(settings, group),
            Command::SetShortcut(shortcut) => self.set_shortcut(shortcut),
            Command::ConfigureShortcut => {
                if let Some(platform) = &self.platform {
                    if let Err(error) = platform.configure_shortcut() {
                        self.view.notice = Some(error.to_string());
                    } else {
                        self.view.notice = None;
                    }
                } else {
                    self.view.notice =
                        Some("Global shortcuts are unavailable in this desktop session.".into());
                }
            }
            Command::EnableAutoPaste => {
                if let Some(platform) = &self.platform {
                    if let Err(error) = platform.enable_auto_paste() {
                        self.view.notice = Some(error.to_string());
                    } else {
                        self.view.notice = None;
                    }
                } else {
                    self.view.notice =
                        Some("Auto-paste is unavailable in this desktop session.".into());
                }
            }
            Command::ConnectProvider {
                provider,
                custom_endpoint,
                key,
                persistent,
            } => self.connect_provider(provider, custom_endpoint, key, persistent),
            Command::SetDefaultProvider(provider) => self.set_default_provider(provider),
            Command::Key {
                origin,
                key,
                persistent,
            } => {
                let result = if persistent {
                    self.credentials.set(&origin, &key)
                } else {
                    self.credentials.set_for_session(&origin, &key)
                };
                self.refresh_provider_statuses();
                self.view.notice = Some(match result {
                    Ok(()) if persistent => "Saved the key in your system credential store.".into(),
                    Ok(()) => "Key available until you quit SwiftSay.".into(),
                    Err(error) => format!("{error} You can use the key for this session instead."),
                });
            }
            Command::ForgetKey(origin) => {
                let removed = self.credentials.remove(&origin);
                self.refresh_provider_statuses();
                if removed.is_ok() {
                    // If the disconnected provider was the default, promote another connected provider if one exists.
                    let default_disconnected = self
                        .view
                        .provider_statuses
                        .iter()
                        .find(|status| status.id == self.view.settings.provider)
                        .is_none_or(|status| status.connection.is_none());
                    if default_disconnected
                        && let Some(next) = self
                            .view
                            .provider_statuses
                            .iter()
                            .find(|status| status.connection.is_some())
                            .map(|status| status.id.clone())
                    {
                        self.set_default_provider(next);
                        return;
                    }
                }
                self.view.notice = Some(match removed {
                    Ok(()) => "Provider disconnected and key removed.".into(),
                    Err(error) => error.to_string(),
                });
            }
            Command::DeleteHistory(id) => {
                if let Err(error) = self.history_db().and_then(|history| history.delete(id)) {
                    self.view.notice = Some(error.to_string());
                }
                self.refresh_history();
            }
            Command::ClearHistory => {
                if let Err(error) = self.history_db().and_then(|history| history.clear()) {
                    self.view.notice = Some(error.to_string());
                }
                self.refresh_history();
            }
            Command::Shortcut(ShortcutEvent::Toggle) if self.confirmation.is_some() => {
                self.confirm_at = Some(Instant::now() + Duration::from_millis(180));
            }
            Command::Shortcut(ShortcutEvent::Pressed) if self.confirmation.is_some() => {
                self.confirm_pressed = true;
            }
            Command::Shortcut(ShortcutEvent::Released) if self.confirm_pressed => {
                self.confirm_pressed = false;
                self.confirm_at = Some(Instant::now() + Duration::from_millis(180));
            }
            Command::Shortcut(ShortcutEvent::Toggle) => self.toggle(),
            Command::Shortcut(ShortcutEvent::Pressed) if self.view.settings.toggle => self.toggle(),
            Command::Shortcut(ShortcutEvent::Pressed) => self.start(true),
            Command::Shortcut(ShortcutEvent::Released) if !self.view.settings.toggle => self.stop(),
            Command::Shortcut(ShortcutEvent::Released) => {}
        }
    }

    fn toggle(&mut self) {
        match self.session.phase() {
            Phase::Idle => self.start(true),
            Phase::Capturing(_) => self.stop(),
            Phase::Processing(_) => {}
        }
    }
}
