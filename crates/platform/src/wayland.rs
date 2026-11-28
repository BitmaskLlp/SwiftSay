//! Wayland global shortcuts use compositor consent. Text delivery remains manual.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use ashpd::{
    AppID,
    desktop::global_shortcuts::{Activated, GlobalShortcuts, NewShortcut, ShortcutsChanged},
};
use futures_util::{StreamExt, pin_mut};
use tokio::{
    runtime,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    time::timeout,
};

use crate::{Callback, Modifier, PlatformError, Shortcut, ShortcutEvent, ShortcutStatus};

const APP_ID: &str = "in.bitmask.SwiftSay";
const ID: &str = "dictation";
const FALLBACK: &str = "Set a compositor shortcut to run swiftsay --toggle";
const APP_ICON_PNG: &[u8] =
    include_bytes!("../../../release/icons/hicolor/256x256/apps/in.bitmask.SwiftSay.png");
static HOST_APP_REGISTRATION: OnceLock<tokio::sync::Mutex<bool>> = OnceLock::new();

enum PortalCommand {
    Rebind(Shortcut),
    Configure,
    Shutdown,
}

enum SessionOutcome {
    Shutdown,
    Restart {
        shortcut: Shortcut,
        prompt_bind: bool,
        preserve_status: bool,
    },
    Failed(String),
}

struct SharedState {
    status: Mutex<Option<String>>,
    active_trigger: Mutex<Option<String>>,
    shortcut_status: Mutex<ShortcutStatus>,
    revision: AtomicU64,
}

impl SharedState {
    fn new(auto_restore: bool) -> Self {
        Self {
            status: Mutex::new(None),
            active_trigger: Mutex::new(None),
            shortcut_status: Mutex::new(if auto_restore {
                ShortcutStatus::PendingConfirmation
            } else {
                ShortcutStatus::NeedsApproval
            }),
            revision: AtomicU64::new(1),
        }
    }

    fn set_status(&self, value: Option<String>) {
        let mut status = self.status.lock().unwrap();
        if *status != value {
            *status = value;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    fn set_shortcut_status(&self, value: ShortcutStatus) {
        let mut status = self.shortcut_status.lock().unwrap();
        if *status != value {
            *status = value;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    fn set_active_trigger(&self, value: Option<String>) {
        let mut trigger = self.active_trigger.lock().unwrap();
        if *trigger != value {
            *trigger = value;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }
}

pub(crate) struct Portal {
    shared: Arc<SharedState>,
    commands: UnboundedSender<PortalCommand>,
    worker: Option<JoinHandle<()>>,
}

impl Portal {
    pub(crate) fn start(shortcut: Shortcut, callback: Callback) -> Result<Self, PlatformError> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                PlatformError::Message(format!("Could not start shortcut portal worker: {error}"))
            })?;
        let (commands, mut command_rx) = mpsc::unbounded_channel();
        let shared = Arc::new(SharedState::new(has_saved_binding()));
        let worker_shared = shared.clone();
        let worker = thread::spawn(move || {
            runtime.block_on(async move {
                let mut current = shortcut;
                let mut prompt_bind = false;
                let mut preserve_status = false;
                loop {
                    match observe(
                        current.clone(),
                        prompt_bind,
                        preserve_status,
                        &callback,
                        &worker_shared,
                        &mut command_rx,
                    )
                    .await
                    {
                        SessionOutcome::Shutdown => break,
                        SessionOutcome::Restart {
                            shortcut: next,
                            prompt_bind: next_prompt,
                            preserve_status: next_preserve,
                        } => {
                            current = next;
                            prompt_bind = next_prompt;
                            preserve_status = next_preserve;
                        }
                        SessionOutcome::Failed(message) => {
                            worker_shared.set_active_trigger(None);
                            worker_shared.set_shortcut_status(ShortcutStatus::Unavailable);
                            worker_shared.set_status(Some(format!("{message}. {FALLBACK}.")));
                            // Stay alive so a subsequent Rebind or Configure can retry.
                            match command_rx.recv().await {
                                Some(PortalCommand::Rebind(next)) => {
                                    current = next;
                                    prompt_bind = false;
                                    preserve_status = false;
                                }
                                Some(PortalCommand::Configure) => {
                                    prompt_bind = true;
                                    preserve_status = false;
                                }
                                Some(PortalCommand::Shutdown) | None => break,
                            }
                        }
                    }
                }
            });
        });
        Ok(Self {
            shared,
            commands,
            worker: Some(worker),
        })
    }

    pub(crate) fn shortcut_error(&self) -> Option<String> {
        self.shared.status.lock().unwrap().clone()
    }

    pub(crate) fn active_shortcut(&self) -> Option<String> {
        self.shared.active_trigger.lock().unwrap().clone()
    }

    pub(crate) fn shortcut_status(&self) -> ShortcutStatus {
        *self.shared.shortcut_status.lock().unwrap()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    pub(crate) fn rebind(&self, shortcut: Shortcut) -> Result<(), PlatformError> {
        self.commands
            .send(PortalCommand::Rebind(shortcut))
            .map_err(|_| {
                PlatformError::Message("The Wayland shortcut portal worker is unavailable".into())
            })
    }

    pub(crate) fn configure(&self) -> Result<(), PlatformError> {
        self.commands.send(PortalCommand::Configure).map_err(|_| {
            PlatformError::Message("The Wayland shortcut portal worker is unavailable".into())
        })
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        let _ = self.commands.send(PortalCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn trigger(shortcut: &Shortcut) -> String {
    let mut parts = [
        (Modifier::Control, "CTRL"),
        (Modifier::Alt, "ALT"),
        (Modifier::Shift, "SHIFT"),
        (Modifier::Super, "LOGO"),
    ]
    .into_iter()
    .filter_map(|(modifier, name)| shortcut.modifiers.contains(&modifier).then_some(name))
    .collect::<Vec<_>>();
    let normalized = shortcut.key.to_ascii_lowercase();
    let function = shortcut.key.to_ascii_uppercase();
    let key = match normalized.as_str() {
        "space" | " " => "space",
        "enter" | "return" => "Return",
        "escape" | "esc" => "Escape",
        "tab" => "Tab",
        "backspace" => "BackSpace",
        "insert" | "ins" => "Insert",
        "delete" | "del" => "Delete",
        "home" => "Home",
        "end" => "End",
        "pageup" | "page_up" => "Page_Up",
        "pagedown" | "page_down" => "Page_Down",
        "pause" | "break" => "Pause",
        "printscreen" | "print" => "Print",
        "`" | "grave" | "backquote" => "grave",
        "-" | "minus" => "minus",
        "=" | "equal" => "equal",
        "[" | "bracketleft" => "bracketleft",
        "]" | "bracketright" => "bracketright",
        "\\" | "backslash" => "backslash",
        ";" | "semicolon" => "semicolon",
        "'" | "apostrophe" => "apostrophe",
        "," | "comma" => "comma",
        "." | "period" => "period",
        "/" | "slash" => "slash",
        _ if normalized.starts_with('f')
            && normalized[1..]
                .parse::<u8>()
                .is_ok_and(|number| (1..=24).contains(&number)) =>
        {
            &function
        }
        _ => &normalized,
    };
    parts.push(key);
    parts.join("+")
}

fn trigger_matches(actual: &str, expected: &Shortcut) -> bool {
    let normalize = |raw: &str| {
        raw.replace(['<', '>'], "+")
            .split('+')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(|token| match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" | "primary" => "ctrl".to_owned(),
                "alt" => "alt".to_owned(),
                "shift" => "shift".to_owned(),
                "super" | "logo" | "meta" | "win" => "super".to_owned(),
                "return" | "enter" => "return".to_owned(),
                "escape" | "esc" => "escape".to_owned(),
                "page_up" | "pageup" => "pageup".to_owned(),
                "page_down" | "pagedown" => "pagedown".to_owned(),
                "print" | "printscreen" => "print".to_owned(),
                "`" | "grave" | "backquote" => "grave".to_owned(),
                "-" | "minus" => "minus".to_owned(),
                "=" | "equal" => "equal".to_owned(),
                "[" | "bracketleft" => "bracketleft".to_owned(),
                "]" | "bracketright" => "bracketright".to_owned(),
                "\\" | "backslash" => "backslash".to_owned(),
                ";" | "semicolon" => "semicolon".to_owned(),
                "'" | "apostrophe" => "apostrophe".to_owned(),
                "," | "comma" => "comma".to_owned(),
                "." | "period" => "period".to_owned(),
                "/" | "slash" => "slash".to_owned(),
                other => other.to_owned(),
            })
            .collect::<std::collections::BTreeSet<_>>()
    };
    let expected_trigger = trigger(expected);
    normalize(actual) == normalize(&expected_trigger)
}

fn format_display(shortcut: &Shortcut) -> String {
    let mut parts = [
        (Modifier::Control, "Ctrl"),
        (Modifier::Alt, "Alt"),
        (Modifier::Shift, "Shift"),
        (Modifier::Super, "Super"),
    ]
    .into_iter()
    .filter(|(modifier, _)| shortcut.modifiers.contains(modifier))
    .map(|(_, label)| label.to_owned())
    .collect::<Vec<_>>();
    parts.push(shortcut.key.clone());
    parts.join("+")
}

fn find_trigger(shortcuts: &[ashpd::desktop::global_shortcuts::Shortcut]) -> Option<String> {
    shortcuts
        .iter()
        .find(|shortcut| shortcut.id() == ID)
        .map(|shortcut| shortcut.trigger_description().trim().to_owned())
        .filter(|description| !description.is_empty())
}

fn desktop_exec_quote(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let needs_quotes = raw.is_empty()
        || raw.chars().any(|ch| {
            matches!(
                ch,
                ' ' | '\t'
                    | '\n'
                    | '"'
                    | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
        });
    if !needs_quotes {
        return raw.into_owned();
    }
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for ch in raw.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(ch);
    }
    quoted.push('"');
    quoted
}

fn desktop_entry_contents(executable: &Path) -> String {
    let exec = desktop_exec_quote(executable);
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=SwiftSay\n\
         Comment=Dictate text with a keyboard shortcut\n\
         Exec={exec}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=Utility;Accessibility;\n\
         StartupWMClass={APP_ID}\n"
    )
}

fn has_system_desktop_entry() -> bool {
    let dirs = env::var_os("XDG_DATA_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    env::split_paths(&dirs)
        .map(|dir| dir.join("applications").join(format!("{APP_ID}.desktop")))
        .any(|path| path.is_file())
}

fn user_data_home() -> Option<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".local/share"))
        })
}

fn ensure_desktop_entry() {
    let Some(data_home) = user_data_home() else {
        return;
    };
    let applications_dir = data_home.join("applications");
    let path = applications_dir.join(format!("{APP_ID}.desktop"));
    let icon_dir = data_home.join("icons/hicolor/256x256/apps");
    let icon_path = icon_dir.join(format!("{APP_ID}.png"));
    let Ok(executable) = env::current_exe() else {
        return;
    };
    let executable = executable.canonicalize().unwrap_or(executable);
    if has_system_desktop_entry() {
        // When running from a system-installed binary (e.g. RPM / DEB), clean up any stale
        // per-user .desktop or icon overrides left behind by earlier local dev builds.
        if executable.starts_with("/usr/bin") || executable.starts_with("/usr/local/bin") {
            if fs::read_to_string(&path)
                .ok()
                .is_some_and(|existing| existing.contains(&format!("StartupWMClass={APP_ID}")))
            {
                let _ = fs::remove_file(&path);
            }
            let _ = fs::remove_file(&icon_path);
        }
        return;
    }
    if fs::read(&icon_path).ok().as_deref() != Some(APP_ICON_PNG)
        && fs::create_dir_all(&icon_dir).is_ok()
    {
        let _ = fs::write(&icon_path, APP_ICON_PNG);
    }
    let contents = desktop_entry_contents(&executable);
    if fs::read_to_string(&path).ok().as_deref() == Some(contents.as_str()) {
        return;
    }
    if fs::create_dir_all(&applications_dir).is_ok() {
        let _ = fs::write(&path, contents);
    }
}

fn binding_marker_path() -> Option<PathBuf> {
    let config_home = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        })?;
    Some(config_home.join("swiftsay").join("global-shortcut-bound"))
}

fn has_saved_binding_at(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|contents| !contents.trim().is_empty())
}

fn save_binding_marker_at(path: &Path, trigger: &str) {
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
    let value = trigger.trim();
    let content = if value.is_empty() { "bound" } else { value };
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        if let Ok(mut file) = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
        {
            let _ = file.write_all(content.as_bytes());
        }
    }
}

fn clear_binding_marker_at(path: &Path) {
    let _ = fs::remove_file(path);
}

fn has_saved_binding() -> bool {
    binding_marker_path().is_some_and(|path| has_saved_binding_at(&path))
}

fn save_binding_marker(trigger: &str) {
    if let Some(path) = binding_marker_path() {
        save_binding_marker_at(&path, trigger);
    }
}

fn clear_binding_marker() {
    if let Some(path) = binding_marker_path() {
        clear_binding_marker_at(&path);
    }
}

pub(crate) async fn register_host_app_once() {
    let mutex = HOST_APP_REGISTRATION.get_or_init(|| tokio::sync::Mutex::new(false));
    let mut registered = mutex.lock().await;
    if *registered {
        return;
    }
    ensure_desktop_entry();
    let Ok(app_id) = AppID::try_from(APP_ID) else {
        return;
    };
    // xdg-desktop-portal >= 1.20 requires unsandboxed apps to register an app ID
    // via org.freedesktop.host.portal.Registry before GlobalShortcuts.CreateSession.
    if matches!(
        timeout(Duration::from_secs(5), ashpd::register_host_app(app_id)).await,
        Ok(Ok(()))
    ) {
        *registered = true;
    }
}

async fn bind_dictation(
    portal: &GlobalShortcuts<'_>,
    session: &ashpd::desktop::Session<'_, GlobalShortcuts<'_>>,
    shortcut: &Shortcut,
) -> Result<Option<String>, String> {
    let preferred = trigger(shortcut);
    let configured = [NewShortcut::new(ID, "Start or stop SwiftSay dictation")
        .preferred_trigger(preferred.as_str())];
    let response = match timeout(
        Duration::from_secs(120),
        portal.bind_shortcuts(session, &configured, None),
    )
    .await
    {
        Ok(Ok(request)) => request.response().map_err(|error| error.to_string())?,
        Ok(Err(error)) => return Err(error.to_string()),
        Err(_) => return Err("Timed out waiting for shortcut approval".into()),
    };
    if !response
        .shortcuts()
        .iter()
        .any(|shortcut| shortcut.id() == ID)
    {
        return Err("Approval was cancelled in your desktop shortcut dialog".into());
    }
    Ok(find_trigger(response.shortcuts()))
}

enum BindOutcome {
    Bound(Option<String>),
    Failed(String),
    Shutdown,
}

async fn bind_dictation_interruptible(
    portal: &GlobalShortcuts<'_>,
    session: &ashpd::desktop::Session<'_, GlobalShortcuts<'_>>,
    shortcut: &Shortcut,
    commands: &mut UnboundedReceiver<PortalCommand>,
    notify_if_slow: Option<&SharedState>,
) -> BindOutcome {
    let bind = bind_dictation(portal, session, shortcut);
    pin_mut!(bind);
    let slow_notice = tokio::time::sleep(Duration::from_millis(500));
    pin_mut!(slow_notice);
    let mut notified_pending = notify_if_slow.is_none();
    loop {
        tokio::select! {
            result = &mut bind => {
                return match result {
                    Ok(trigger) => BindOutcome::Bound(trigger),
                    Err(error) => BindOutcome::Failed(error),
                };
            }
            _ = &mut slow_notice, if !notified_pending => {
                notified_pending = true;
                if let Some(shared) = notify_if_slow {
                    shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                    shared.set_status(Some(
                        "Approve the dictation shortcut in your desktop’s Global Shortcuts dialog…"
                            .into(),
                    ));
                }
            }
            command = commands.recv() => {
                if matches!(command, Some(PortalCommand::Shutdown) | None) {
                    return BindOutcome::Shutdown;
                }
            }
        }
    }
}

async fn observe(
    mut shortcut: Shortcut,
    prompt_bind: bool,
    preserve_status: bool,
    callback: &Callback,
    shared: &SharedState,
    commands: &mut UnboundedReceiver<PortalCommand>,
) -> SessionOutcome {
    let (portal, session) = match timeout(Duration::from_secs(5), async {
        register_host_app_once().await;
        let portal = GlobalShortcuts::new().await?;
        let session = portal.create_session().await?;
        if let Some(mutex) = HOST_APP_REGISTRATION.get()
            && let Ok(mut registered) = mutex.try_lock()
        {
            *registered = true;
        }
        Ok::<_, ashpd::Error>((portal, session))
    })
    .await
    {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => return SessionOutcome::Failed(error.to_string()),
        Err(_) => return SessionOutcome::Failed("Timed out contacting the shortcut portal".into()),
    };

    // ashpd serializes the session as its D-Bus object path.
    let path: String = match serde_json::to_value(&session)
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
    {
        Some(path) => path,
        None => {
            let _ = session.close().await;
            return SessionOutcome::Failed("Could not inspect the shortcut portal session".into());
        }
    };

    // One stream preserves the order of press and release signals during rapid taps.
    let mut signals = match portal.receive_all_signals().await {
        Ok(signals) => signals,
        Err(error) => {
            let _ = session.close().await;
            return SessionOutcome::Failed(error.to_string());
        }
    };
    let mut owner = match portal.receive_owner_changed().await {
        Ok(owner) => owner,
        Err(error) => {
            let _ = session.close().await;
            return SessionOutcome::Failed(error.to_string());
        }
    };
    let closed = match session.receive_closed().await {
        Ok(closed) => closed,
        Err(error) => {
            let _ = session.close().await;
            return SessionOutcome::Failed(error.to_string());
        }
    };
    pin_mut!(closed);

    // Check silently whether the compositor already lists a shortcut on this session.
    // GNOME's xdg-desktop-portal-gnome returns an empty list on every fresh session until
    // BindShortcuts is called, even when the shortcut is already saved in GNOME Settings,
    // so also check our persisted marker from a previous approved binding.
    let existing = match timeout(Duration::from_secs(5), portal.list_shortcuts(&session)).await {
        Ok(Ok(request)) => request
            .response()
            .ok()
            .and_then(|listed| find_trigger(listed.shortcuts())),
        _ => None,
    };
    let restoring = existing.is_some() || has_saved_binding();

    let mut bound = false;
    if restoring || prompt_bind {
        if prompt_bind {
            shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
            shared.set_status(Some(
                "Approve the dictation shortcut in your desktop’s Global Shortcuts dialog…".into(),
            ));
        }
        let notify_if_slow = (!prompt_bind).then_some(shared);
        match bind_dictation_interruptible(&portal, &session, &shortcut, commands, notify_if_slow)
            .await
        {
            BindOutcome::Bound(Some(actual)) => {
                bound = true;
                save_binding_marker(&actual);
                shared.set_active_trigger(Some(actual));
                shared.set_shortcut_status(ShortcutStatus::Active);
                shared.set_status(None);
            }
            BindOutcome::Bound(None) => {
                bound = true;
                clear_binding_marker();
                shared.set_active_trigger(None);
                shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                shared.set_status(Some(
                    "No key is assigned yet. Open your desktop’s Global Shortcuts dialog to pick a hotkey."
                        .into(),
                ));
            }
            BindOutcome::Shutdown => {
                let _ = session.close().await;
                return SessionOutcome::Shutdown;
            }
            BindOutcome::Failed(message) => {
                let _ = session.close().await;
                clear_binding_marker();
                if prompt_bind || restoring {
                    // User cancelled or closed the approval prompt, or a previously saved
                    // binding was removed externally — return cleanly to the voluntary state.
                    shared.set_active_trigger(None);
                    shared.set_shortcut_status(ShortcutStatus::NeedsApproval);
                    shared.set_status(Some(format!(
                        "{message}. Click Enable global shortcut whenever you’re ready."
                    )));
                    return SessionOutcome::Restart {
                        shortcut,
                        prompt_bind: false,
                        preserve_status: true,
                    };
                }
                return SessionOutcome::Failed(message);
            }
        }
    } else {
        shared.set_active_trigger(None);
        shared.set_shortcut_status(ShortcutStatus::NeedsApproval);
        if !preserve_status {
            shared.set_status(None);
        }
    }

    let mut pressed = false;
    loop {
        tokio::select! {
            command = commands.recv() => {
                match command {
                    Some(PortalCommand::Configure) => {
                        if !bound {
                            shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                            shared.set_status(Some(
                                "Approve the dictation shortcut in your desktop’s Global Shortcuts dialog…"
                                    .into(),
                            ));
                            match bind_dictation_interruptible(
                                &portal,
                                &session,
                                &shortcut,
                                commands,
                                None,
                            )
                            .await
                            {
                                BindOutcome::Bound(Some(actual)) => {
                                    bound = true;
                                    save_binding_marker(&actual);
                                    shared.set_active_trigger(Some(actual));
                                    shared.set_shortcut_status(ShortcutStatus::Active);
                                    shared.set_status(None);
                                }
                                BindOutcome::Bound(None) => {
                                    bound = true;
                                    clear_binding_marker();
                                    shared.set_active_trigger(None);
                                    shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                                    shared.set_status(Some(
                                        "No key is assigned yet. Click Open desktop dialog… to assign one."
                                            .into(),
                                    ));
                                }
                                BindOutcome::Shutdown => {
                                    let _ = session.close().await;
                                    return SessionOutcome::Shutdown;
                                }
                                BindOutcome::Failed(message) => {
                                    let _ = session.close().await;
                                    clear_binding_marker();
                                    shared.set_active_trigger(None);
                                    shared.set_shortcut_status(ShortcutStatus::NeedsApproval);
                                    shared.set_status(Some(format!(
                                        "{message}. Click Enable global shortcut to try again."
                                    )));
                                    return SessionOutcome::Restart {
                                        shortcut,
                                        prompt_bind: false,
                                        preserve_status: true,
                                    };
                                }
                            }
                        } else if let Err(error) = portal.configure_shortcuts(&session, None, None).await {
                            shared.set_status(Some(format!(
                                "Could not open desktop shortcut settings ({error}). {FALLBACK}."
                            )));
                        }
                    }
                    Some(PortalCommand::Rebind(next)) => {
                        shortcut = next;
                        if !bound {
                            // Voluntary mode: keep the preferred shortcut ready without popping up a dialog.
                            shared.set_shortcut_status(ShortcutStatus::NeedsApproval);
                            shared.set_status(None);
                        } else {
                            let current_active = shared.active_trigger.lock().unwrap().clone();
                            if current_active
                                .as_deref()
                                .is_some_and(|actual| trigger_matches(actual, &shortcut))
                            {
                                shared.set_shortcut_status(ShortcutStatus::Active);
                                shared.set_status(None);
                            } else {
                                if pressed {
                                    pressed = false;
                                    callback(ShortcutEvent::Cancel);
                                }
                                let desired = format_display(&shortcut);
                                shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                                match portal.configure_shortcuts(&session, None, None).await {
                                    Ok(()) => {
                                        let notice = match current_active {
                                            Some(old) => format!(
                                                "In your desktop’s Global Shortcuts dialog, replace {old} with {desired}. Updating it there automatically removes the old hotkey."
                                            ),
                                            None => format!(
                                                "In your desktop’s Global Shortcuts dialog, set SwiftSay’s dictation shortcut to {desired}."
                                            ),
                                        };
                                        shared.set_status(Some(notice));
                                    }
                                    Err(error) => {
                                        shared.set_status(Some(format!(
                                            "Could not open desktop shortcut settings ({error}). Update the shortcut manually in your desktop settings."
                                        )));
                                    }
                                }
                            }
                        }
                    }
                    Some(PortalCommand::Shutdown) | None => {
                        let _ = session.close().await;
                        return SessionOutcome::Shutdown;
                    }
                }
            }
            signal = signals.next() => {
                let Some(signal) = signal else { break };
                let header = signal.header();
                match header.member().map(|member| member.as_str()) {
                    Some("Activated" | "Deactivated") => {
                        // Activation and deactivation have the same wire signature.
                        let Ok(event) = signal.body().deserialize::<Activated>() else { continue };
                        if event.session_handle().as_str() != path || event.shortcut_id() != ID {
                            continue;
                        }
                        let active = header.member().is_some_and(|name| name.as_str() == "Activated");
                        if pressed != active {
                            pressed = active;
                            callback(if active { ShortcutEvent::Pressed } else { ShortcutEvent::Released });
                        }
                    }
                    Some("ShortcutsChanged") => {
                        let Ok(event) = signal.body().deserialize::<ShortcutsChanged>() else { continue };
                        if event.session_handle().as_str() != path {
                            continue;
                        }
                        if !event.shortcuts().iter().any(|shortcut| shortcut.id() == ID) {
                            bound = false;
                            clear_binding_marker();
                            shared.set_active_trigger(None);
                            shared.set_shortcut_status(ShortcutStatus::NeedsApproval);
                            shared.set_status(Some(
                                "Your desktop shortcut was removed. Click Enable global shortcut to bind one again."
                                    .into(),
                            ));
                            continue;
                        }
                        let updated = find_trigger(event.shortcuts());
                        shared.set_active_trigger(updated.clone());
                        if let Some(actual) = updated.as_deref() {
                            bound = true;
                            save_binding_marker(actual);
                            shared.set_shortcut_status(ShortcutStatus::Active);
                            shared.set_status(None);
                        } else {
                            clear_binding_marker();
                            shared.set_shortcut_status(ShortcutStatus::PendingConfirmation);
                            shared.set_status(Some(
                                "No global shortcut is assigned. Open your desktop’s Global Shortcuts dialog to bind one."
                                    .into(),
                            ));
                        }
                    }
                    _ => {}
                }
            },
            _ = owner.next() => break,
            _ = closed.next() => break,
        }
    }
    callback(ShortcutEvent::Cancel);
    SessionOutcome::Failed("The compositor shortcut session ended".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_triggers_use_xkb_names_and_canonical_modifier_order() {
        let modifiers = vec![Modifier::Super, Modifier::Shift, Modifier::Control];
        for (key, expected) in [
            ("G", "g"),
            ("f6", "F6"),
            ("SPACE", "space"),
            ("RETURN", "Return"),
            ("PageUp", "Page_Up"),
            ("Pause", "Pause"),
        ] {
            let shortcut = Shortcut {
                key: key.into(),
                modifiers: modifiers.clone(),
            };
            assert_eq!(trigger(&shortcut), format!("CTRL+SHIFT+LOGO+{expected}"));
        }

        let single = Shortcut {
            key: "F8".into(),
            modifiers: Vec::new(),
        };
        assert_eq!(trigger(&single), "F8");
    }

    #[test]
    fn trigger_matching_handles_gnome_and_portal_formats() {
        let shortcut = Shortcut {
            key: "Space".into(),
            modifiers: vec![Modifier::Control, Modifier::Alt],
        };
        assert!(trigger_matches("Ctrl+Alt+Space", &shortcut));
        assert!(trigger_matches("<Control><Alt>space", &shortcut));
        assert!(trigger_matches("<Primary><Alt>space", &shortcut));
        assert!(!trigger_matches("Ctrl+Shift+Space", &shortcut));
    }

    #[test]
    fn desktop_entry_quotes_paths_with_spaces_and_sets_wm_class() {
        let simple = desktop_entry_contents(Path::new("/usr/bin/swiftsay"));
        assert!(simple.contains("Exec=/usr/bin/swiftsay\n"));
        assert!(simple.contains("StartupWMClass=in.bitmask.SwiftSay\n"));

        let spaced = desktop_entry_contents(Path::new("/home/user/My Apps/swiftsay"));
        assert!(spaced.contains("Exec=\"/home/user/My Apps/swiftsay\"\n"));
    }

    #[test]
    fn binding_marker_round_trips_and_clears() {
        let dir = env::temp_dir().join(format!(
            "swiftsay-wayland-marker-test-{}",
            std::process::id()
        ));
        let path = dir.join("global-shortcut-bound");
        let _ = fs::remove_dir_all(&dir);

        assert!(!has_saved_binding_at(&path));
        save_binding_marker_at(&path, "<Control>space");
        assert!(has_saved_binding_at(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), "<Control>space");

        save_binding_marker_at(&path, "   ");
        assert!(has_saved_binding_at(&path));
        assert_eq!(fs::read_to_string(&path).unwrap(), "bound");

        clear_binding_marker_at(&path);
        assert!(!has_saved_binding_at(&path));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shared_state_starts_pending_when_auto_restoring() {
        let voluntary = SharedState::new(false);
        assert_eq!(
            *voluntary.shortcut_status.lock().unwrap(),
            ShortcutStatus::NeedsApproval
        );

        let restoring = SharedState::new(true);
        assert_eq!(
            *restoring.shortcut_status.lock().unwrap(),
            ShortcutStatus::PendingConfirmation
        );
    }
}
