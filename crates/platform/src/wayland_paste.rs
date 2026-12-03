//! Voluntary Wayland auto-paste via `org.freedesktop.portal.RemoteDesktop` + `wl-copy`.
//!
//! Uses a keyboard-only RemoteDesktop portal session with `PersistMode::ExplicitlyRevoked`
//! and persists the portal restore token so Fedora/GNOME only asks for permission once.

use std::{
    env, fs,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc as std_mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use ashpd::desktop::{
    PersistMode, Session,
    remote_desktop::{DeviceType, KeyState, RemoteDesktop},
};
use futures_util::{StreamExt, pin_mut};
use tokio::{
    runtime,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    time::timeout,
};

use crate::{AutoPasteStatus, Delivery, PlatformError, wayland, wayland_copy_both};

// Linux input-event-codes.h keycodes for Shift+Insert.
// Using Shift+Insert avoids raw Ctrl+V in terminals (where CLI tools like
// Codex CLI bind Ctrl+V to image paste) while still pasting in GUI editors.
const KEY_LEFTSHIFT: i32 = 42;
const KEY_INSERT: i32 = 110;

enum PasteCommand {
    Enable,
    SendPaste(std_mpsc::SyncSender<bool>),
    Shutdown,
}

struct SharedPasteState {
    status: Mutex<AutoPasteStatus>,
    notice: Mutex<Option<String>>,
    revision: AtomicU64,
}

impl SharedPasteState {
    fn new() -> Self {
        Self {
            status: Mutex::new(AutoPasteStatus::NeedsApproval),
            notice: Mutex::new(None),
            revision: AtomicU64::new(1),
        }
    }

    fn set(&self, status: AutoPasteStatus, notice: Option<String>) {
        let mut changed = false;
        {
            let mut cur = self.status.lock().unwrap();
            if *cur != status {
                *cur = status;
                changed = true;
            }
        }
        {
            let mut cur = self.notice.lock().unwrap();
            if *cur != notice {
                *cur = notice;
                changed = true;
            }
        }
        if changed {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

pub(crate) struct WaylandPaste {
    shared: Arc<SharedPasteState>,
    commands: UnboundedSender<PasteCommand>,
    worker: Option<JoinHandle<()>>,
}

impl WaylandPaste {
    pub(crate) fn start() -> Result<Self, PlatformError> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                PlatformError::Message(format!("Could not start Wayland paste worker: {error}"))
            })?;
        let (commands, mut command_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(SharedPasteState::new());
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("swiftsay-paste".into())
            .spawn(move || {
                runtime.block_on(run_worker(&worker_shared, &mut command_rx));
            })
            .map_err(|error| {
                PlatformError::Message(format!("Could not spawn Wayland paste worker: {error}"))
            })?;
        Ok(Self {
            shared,
            commands,
            worker: Some(worker),
        })
    }

    pub(crate) fn status(&self) -> AutoPasteStatus {
        *self.shared.status.lock().unwrap()
    }

    pub(crate) fn notice(&self) -> Option<String> {
        self.shared.notice.lock().unwrap().clone()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    pub(crate) fn enable(&self) -> Result<(), PlatformError> {
        self.commands.send(PasteCommand::Enable).map_err(|_| {
            PlatformError::Message("The Wayland auto-paste service is unavailable".into())
        })
    }

    pub(crate) fn deliver(&self, text: &str) -> Delivery {
        if wayland_copy_both(text).is_err() {
            return Delivery::ManualPaste;
        }
        let (reply_tx, reply_rx) = std_mpsc::sync_channel(1);
        if self
            .commands
            .send(PasteCommand::SendPaste(reply_tx))
            .is_err()
        {
            return Delivery::Copied;
        }
        match reply_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(true) => Delivery::Inserted,
            _ => Delivery::Copied,
        }
    }
}

impl Drop for WaylandPaste {
    fn drop(&mut self) {
        let _ = self.commands.send(PasteCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn token_path() -> Option<PathBuf> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    Some(config_home.join("swiftsay").join("remote-desktop-token"))
}

fn load_token() -> Option<String> {
    let path = token_path()?;
    let token = fs::read_to_string(path).ok()?;
    let trimmed = token.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn save_token(token: &str) {
    let Some(path) = token_path() else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if builder.create(parent).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut file) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
        {
            let _ = file.write_all(token.as_bytes());
        }
    }
}

fn clear_token() {
    if let Some(path) = token_path() {
        let _ = fs::remove_file(path);
    }
}

enum ConnectOutcome<'a> {
    Connected(Session<'a, RemoteDesktop<'a>>),
    Failed(String),
    Shutdown,
}

async fn open_session<'a>(
    portal: &'a RemoteDesktop<'a>,
    restore_token: Option<&str>,
    interactive: bool,
    commands: &mut UnboundedReceiver<PasteCommand>,
) -> ConnectOutcome<'a> {
    let wait_limit = if interactive {
        Duration::from_secs(120)
    } else {
        Duration::from_secs(3)
    };
    let connect = async {
        let session = portal.create_session().await.map_err(|e| e.to_string())?;
        let select_req = portal
            .select_devices(
                &session,
                DeviceType::Keyboard.into(),
                restore_token,
                PersistMode::ExplicitlyRevoked,
            )
            .await
            .map_err(|e| e.to_string())?;
        select_req.response().map_err(|e| e.to_string())?;
        let start_req = portal
            .start(&session, None)
            .await
            .map_err(|e| e.to_string())?;
        let selected = start_req.response().map_err(|e| e.to_string())?;
        if !selected.devices().contains(DeviceType::Keyboard) {
            let _ = session.close().await;
            return Err("Keyboard permission was not granted".to_owned());
        }
        if let Some(token) = selected.restore_token() {
            save_token(token);
        }
        Ok::<Session<'a, RemoteDesktop<'a>>, String>(session)
    };

    let timed = timeout(wait_limit, connect);
    pin_mut!(timed);
    loop {
        tokio::select! {
            result = &mut timed => {
                return match result {
                    Ok(Ok(session)) => ConnectOutcome::Connected(session),
                    Ok(Err(err)) => ConnectOutcome::Failed(err),
                    Err(_) => ConnectOutcome::Failed(
                        "Timed out waiting for keyboard permission".into()
                    ),
                };
            }
            command = commands.recv() => {
                match command {
                    Some(PasteCommand::Shutdown) | None => return ConnectOutcome::Shutdown,
                    Some(PasteCommand::SendPaste(reply)) => {
                        let _ = reply.send(false);
                    }
                    Some(PasteCommand::Enable) => {}
                }
            }
        }
    }
}

async fn send_shift_insert(
    portal: &RemoteDesktop<'_>,
    session: &Session<'_, RemoteDesktop<'_>>,
) -> Result<(), String> {
    // Allow wl-copy's newly published Wayland selections to settle in the compositor.
    tokio::time::sleep(Duration::from_millis(35)).await;
    portal
        .notify_keyboard_keycode(session, KEY_LEFTSHIFT, KeyState::Pressed)
        .await
        .map_err(|e| e.to_string())?;
    let press_insert = portal
        .notify_keyboard_keycode(session, KEY_INSERT, KeyState::Pressed)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let release_insert = portal
        .notify_keyboard_keycode(session, KEY_INSERT, KeyState::Released)
        .await;
    let release_shift = portal
        .notify_keyboard_keycode(session, KEY_LEFTSHIFT, KeyState::Released)
        .await;
    press_insert
        .and(release_insert)
        .and(release_shift)
        .map_err(|e| e.to_string())?;
    tokio::time::sleep(Duration::from_millis(20)).await;
    Ok(())
}

async fn run_worker(shared: &SharedPasteState, commands: &mut UnboundedReceiver<PasteCommand>) {
    wayland::register_host_app_once().await;
    let portal = match timeout(Duration::from_secs(5), RemoteDesktop::new()).await {
        Ok(Ok(portal)) => portal,
        _ => {
            shared.set(
                AutoPasteStatus::Unavailable,
                Some("RemoteDesktop portal is unavailable on this desktop.".into()),
            );
            while let Some(command) = commands.recv().await {
                match command {
                    PasteCommand::SendPaste(reply) => {
                        let _ = reply.send(false);
                    }
                    PasteCommand::Shutdown => break,
                    PasteCommand::Enable => {}
                }
            }
            return;
        }
    };

    // Only attempt a silent restore on startup if the user previously approved auto-paste.
    let mut active_session: Option<Session<'_, RemoteDesktop<'_>>> = None;
    if let Some(saved) = load_token() {
        match open_session(&portal, Some(&saved), false, commands).await {
            ConnectOutcome::Connected(session) => {
                active_session = Some(session);
                shared.set(AutoPasteStatus::Active, None);
            }
            ConnectOutcome::Shutdown => return,
            ConnectOutcome::Failed(_) => {
                clear_token();
                shared.set(AutoPasteStatus::NeedsApproval, None);
            }
        }
    } else {
        shared.set(AutoPasteStatus::NeedsApproval, None);
    }

    loop {
        if let Some(session) = active_session.take() {
            let outcome = run_active_session(&portal, session, shared, commands).await;
            match outcome {
                ActiveOutcome::Shutdown => return,
                ActiveOutcome::Closed => {
                    shared.set(
                        AutoPasteStatus::NeedsApproval,
                        Some(
                            "Auto-paste session ended. Click Enable auto-paste to re-enable."
                                .into(),
                        ),
                    );
                }
            }
        }

        // Wait passively until user enables auto-paste or a paste/shutdown arrives.
        match commands.recv().await {
            Some(PasteCommand::Enable) => {
                shared.set(
                    AutoPasteStatus::PendingConfirmation,
                    Some(
                        "Approve keyboard input in your desktop’s Remote Desktop dialog (keep “Remember this decision” on so it only asks once)…"
                            .into(),
                    ),
                );
                let token = load_token();
                match open_session(&portal, token.as_deref(), true, commands).await {
                    ConnectOutcome::Connected(session) => {
                        active_session = Some(session);
                        shared.set(AutoPasteStatus::Active, None);
                    }
                    ConnectOutcome::Shutdown => return,
                    ConnectOutcome::Failed(err) => {
                        shared.set(
                            AutoPasteStatus::NeedsApproval,
                            Some(format!(
                                "{err}. Click Enable auto-paste whenever you’re ready."
                            )),
                        );
                    }
                }
            }
            Some(PasteCommand::SendPaste(reply)) => {
                // If a saved restore token exists (e.g. after suspend), try one silent restore.
                if let Some(saved) = load_token() {
                    match open_session(&portal, Some(&saved), false, commands).await {
                        ConnectOutcome::Connected(session) => {
                            let ok = send_shift_insert(&portal, &session).await.is_ok();
                            let _ = reply.send(ok);
                            if ok {
                                active_session = Some(session);
                                shared.set(AutoPasteStatus::Active, None);
                            } else {
                                let _ = session.close().await;
                                shared.set(AutoPasteStatus::NeedsApproval, None);
                            }
                            continue;
                        }
                        ConnectOutcome::Shutdown => {
                            let _ = reply.send(false);
                            return;
                        }
                        ConnectOutcome::Failed(_) => {
                            clear_token();
                        }
                    }
                }
                let _ = reply.send(false);
            }
            Some(PasteCommand::Shutdown) | None => return,
        }
    }
}

enum ActiveOutcome {
    Shutdown,
    Closed,
}

async fn run_active_session<'a>(
    portal: &'a RemoteDesktop<'a>,
    session: Session<'a, RemoteDesktop<'a>>,
    shared: &SharedPasteState,
    commands: &mut UnboundedReceiver<PasteCommand>,
) -> ActiveOutcome {
    let closed = match session.receive_closed().await {
        Ok(stream) => stream,
        Err(_) => {
            let _ = session.close().await;
            return ActiveOutcome::Closed;
        }
    };
    pin_mut!(closed);

    loop {
        tokio::select! {
            command = commands.recv() => {
                match command {
                    Some(PasteCommand::Enable) => {
                        shared.set(AutoPasteStatus::Active, None);
                    }
                    Some(PasteCommand::SendPaste(reply)) => {
                        match send_shift_insert(portal, &session).await {
                            Ok(()) => {
                                let _ = reply.send(true);
                            }
                            Err(_) => {
                                let _ = session.close().await;
                                let _ = reply.send(false);
                                return ActiveOutcome::Closed;
                            }
                        }
                    }
                    Some(PasteCommand::Shutdown) | None => {
                        let _ = session.close().await;
                        return ActiveOutcome::Shutdown;
                    }
                }
            }
            _ = closed.next() => {
                return ActiveOutcome::Closed;
            }
        }
    }
}
