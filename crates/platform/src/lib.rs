use std::fmt;

#[cfg(target_os = "linux")]
pub mod ipc;
#[cfg(target_os = "linux")]
mod overlay;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod wayland_paste;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Modifier {
    Control,
    Alt,
    Shift,
    Super,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub key: String,
    pub modifiers: Vec<Modifier>,
}

impl Default for Shortcut {
    fn default() -> Self {
        Self {
            key: String::from("Space"),
            modifiers: vec![Modifier::Control, Modifier::Alt],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutEvent {
    Pressed,
    Released,
    Cancel,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Inserted,
    Copied,
    NeedsConfirmation,
    ManualPaste,
    Uncertain,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Unavailable,
    #[cfg(target_os = "linux")]
    X11 {
        window: u32,
        generation: u64,
    },
    #[cfg(windows)]
    Windows {
        foreground: usize,
        focus: usize,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OverlayState {
    Hidden,
    Listening {
        seconds: u64,
        level: f32,
        near_limit: bool,
    },
    Processing,
    Ready,
    Error,
}

pub struct Overlay {
    #[cfg(target_os = "linux")]
    native: overlay::NativeOverlay,
}

impl Overlay {
    pub fn start() -> Option<Self> {
        #[cfg(target_os = "linux")]
        return overlay::NativeOverlay::start().map(|native| Self { native });
        #[cfg(not(target_os = "linux"))]
        None
    }

    pub fn update(&self, state: OverlayState) {
        #[cfg(target_os = "linux")]
        self.native.update(state);
        #[cfg(not(target_os = "linux"))]
        let _ = state;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    X11,
    Wayland,
    Windows,
    Manual,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShortcutStatus {
    #[default]
    Active,
    NeedsApproval,
    PendingConfirmation,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoPasteStatus {
    #[default]
    Active,
    NeedsApproval,
    PendingConfirmation,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformError {
    AlreadyRunning,
    Message(String),
}

impl PlatformError {
    pub fn is_already_running(&self) -> bool {
        matches!(self, Self::AlreadyRunning)
    }
}

impl fmt::Display for PlatformError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => {
                formatter.write_str("SwiftSay is already running in this desktop session")
            }
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for PlatformError {}

type Callback = std::sync::Arc<dyn Fn(ShortcutEvent) + Send + Sync>;

pub fn send_toggle() -> Result<(), PlatformError> {
    #[cfg(target_os = "linux")]
    return ipc::send_toggle();
    #[cfg(windows)]
    return windows::send_toggle();
    #[cfg(not(any(target_os = "linux", windows)))]
    Err(PlatformError::Message(
        "The local shortcut command is unavailable on this platform".into(),
    ))
}

pub struct Platform {
    backend: Backend,
    #[cfg(target_os = "linux")]
    x11: Option<x11::Desktop>,
    #[cfg(target_os = "linux")]
    portal: Option<wayland::Portal>,
    #[cfg(target_os = "linux")]
    wayland_paste: Option<wayland_paste::WaylandPaste>,
    #[cfg(target_os = "linux")]
    _ipc: ipc::Listener,
    #[cfg(windows)]
    windows: windows::Desktop,
}

impl Platform {
    pub fn start(
        shortcut: Shortcut,
        callback: impl Fn(ShortcutEvent) + Send + Sync + 'static,
    ) -> Result<Self, PlatformError> {
        let callback = std::sync::Arc::new(callback);
        #[cfg(target_os = "linux")]
        {
            let wayland = match std::env::var("XDG_SESSION_TYPE").as_deref() {
                Ok("wayland") => true,
                Ok("x11") => false,
                _ => std::env::var_os("WAYLAND_DISPLAY").is_some(),
            };
            let ipc = ipc::Listener::start(callback.clone())?;
            let x11 = if !wayland && std::env::var_os("DISPLAY").is_some() {
                Some(x11::Desktop::start(shortcut.clone(), callback.clone())?)
            } else {
                None
            };
            let portal = if wayland {
                wayland::Portal::start(shortcut, callback).ok()
            } else {
                None
            };
            let wayland_paste = if wayland {
                wayland_paste::WaylandPaste::start().ok()
            } else {
                None
            };
            let backend = if wayland {
                Backend::Wayland
            } else if x11.is_some() {
                Backend::X11
            } else {
                Backend::Manual
            };
            Ok(Self {
                backend,
                x11,
                portal,
                wayland_paste,
                _ipc: ipc,
            })
        }
        #[cfg(windows)]
        {
            Ok(Self {
                backend: Backend::Windows,
                windows: windows::Desktop::start(shortcut, callback)?,
            })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = (shortcut, callback);
            Ok(Self {
                backend: Backend::Manual,
            })
        }
    }

    pub fn backend(&self) -> Backend {
        self.backend
    }

    pub fn shortcut_error(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        if let Some(desktop) = &self.x11 {
            return desktop.shortcut_error();
        }
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            return portal.shortcut_error();
        }
        #[cfg(windows)]
        return self.windows.shortcut_error();
        #[cfg(not(windows))]
        Some(
            match self.backend {
                Backend::Wayland => "Set a compositor shortcut to run swiftsay --toggle",
                _ => "Global shortcuts are unavailable in this desktop session",
            }
            .into(),
        )
    }

    pub fn active_shortcut(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            return portal.active_shortcut();
        }
        None
    }

    pub fn shortcut_status(&self) -> ShortcutStatus {
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            return portal.shortcut_status();
        }
        if self.shortcut_error().is_none() {
            ShortcutStatus::Active
        } else {
            ShortcutStatus::Unavailable
        }
    }

    pub fn shortcut_revision(&self) -> u64 {
        #[cfg(target_os = "linux")]
        {
            let shortcut_rev = self
                .portal
                .as_ref()
                .map(wayland::Portal::revision)
                .or_else(|| self.x11.as_ref().map(x11::Desktop::revision))
                .unwrap_or(0);
            let paste_rev = self
                .wayland_paste
                .as_ref()
                .map(wayland_paste::WaylandPaste::revision)
                .unwrap_or(0);
            shortcut_rev.wrapping_add(paste_rev.rotate_left(17))
        }
        #[cfg(not(target_os = "linux"))]
        0
    }

    pub fn auto_paste_status(&self) -> AutoPasteStatus {
        #[cfg(target_os = "linux")]
        if let Some(paste) = &self.wayland_paste {
            return paste.status();
        }
        #[cfg(target_os = "linux")]
        if self.x11.is_some() {
            return AutoPasteStatus::Active;
        }
        #[cfg(windows)]
        return AutoPasteStatus::Active;
        #[cfg(not(windows))]
        AutoPasteStatus::Unavailable
    }

    pub fn auto_paste_notice(&self) -> Option<String> {
        #[cfg(target_os = "linux")]
        if let Some(paste) = &self.wayland_paste {
            return paste.notice();
        }
        None
    }

    pub fn enable_auto_paste(&self) -> Result<(), PlatformError> {
        #[cfg(target_os = "linux")]
        if let Some(paste) = &self.wayland_paste {
            return paste.enable();
        }
        Err(PlatformError::Message(
            "Auto-paste setup is not required on this desktop session".into(),
        ))
    }

    pub fn configure_shortcut(&self) -> Result<(), PlatformError> {
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            return portal.configure();
        }
        Err(PlatformError::Message(
            "System shortcut configuration is unavailable in this desktop session".into(),
        ))
    }

    pub fn set_toggle_mode(&self, toggle: bool) {
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            portal.set_toggle_mode(toggle);
        }
        #[cfg(not(target_os = "linux"))]
        let _ = toggle;
    }

    pub fn rebind(&self, shortcut: Shortcut) -> Result<(), PlatformError> {
        #[cfg(target_os = "linux")]
        if let Some(desktop) = &self.x11 {
            return desktop.rebind(shortcut);
        }
        #[cfg(target_os = "linux")]
        if let Some(portal) = &self.portal {
            return portal.rebind(shortcut);
        }
        #[cfg(windows)]
        return self.windows.rebind(shortcut);
        #[cfg(not(windows))]
        {
            let _ = shortcut;
            if self.backend == Backend::Wayland {
                return Err(PlatformError::Message(
                    "Set a compositor shortcut to run swiftsay --toggle".into(),
                ));
            }
            Err(PlatformError::Message(
                self.shortcut_error().unwrap_or_default(),
            ))
        }
    }

    pub fn capture_target(&self) -> Target {
        #[cfg(target_os = "linux")]
        if let Some(desktop) = &self.x11 {
            return desktop.target();
        }
        #[cfg(windows)]
        return windows::desktop_target();
        #[cfg(not(windows))]
        Target::Unavailable
    }

    pub fn deliver(&self, target: &Target, text: &str, confirmed: bool) -> Delivery {
        #[cfg(target_os = "linux")]
        if let Some(desktop) = &self.x11 {
            return desktop.deliver(target, text, confirmed);
        }
        #[cfg(target_os = "linux")]
        if let Some(paste) = &self.wayland_paste {
            let _ = (target, confirmed);
            return paste.deliver(text);
        }
        #[cfg(target_os = "linux")]
        if self.backend == Backend::Wayland {
            let _ = (target, confirmed);
            return if wayland_copy(text).is_ok() {
                Delivery::Copied
            } else {
                Delivery::ManualPaste
            };
        }
        #[cfg(windows)]
        return self.windows.deliver(target, text, confirmed);
        #[cfg(not(windows))]
        {
            let _ = (target, text, confirmed);
            Delivery::ManualPaste
        }
    }

    pub fn copy(&self, text: &str) -> Result<(), PlatformError> {
        #[cfg(target_os = "linux")]
        {
            if let Some(desktop) = &self.x11 {
                return desktop.copy(text);
            }
            if self.backend == Backend::Wayland {
                return wayland_copy(text);
            }
        }
        #[cfg(windows)]
        return windows::copy(text);
        #[cfg(not(windows))]
        {
            let _ = text;
            Err(PlatformError::Message(
                "Clipboard is unavailable in this desktop session".into(),
            ))
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_copy(text: &str) -> Result<(), PlatformError> {
    wayland_copy_selection(text, false)
}

#[cfg(target_os = "linux")]
pub(crate) fn wayland_copy_both(text: &str) -> Result<(), PlatformError> {
    wayland_copy_selection(text, false)?;
    // Populate PRIMARY best-effort so Shift+Insert works in terminals that
    // paste from PRIMARY (e.g. VTE/Ptyxis, Alacritty, Kitty, Ghostty, Konsole)
    // as well as GUI apps that paste from CLIPBOARD.
    let _ = wayland_copy_selection(text, true);
    Ok(())
}

#[cfg(target_os = "linux")]
fn wayland_copy_selection(text: &str, primary: bool) -> Result<(), PlatformError> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut command = Command::new("wl-copy");
    if primary {
        command.arg("--primary");
    }
    let mut child = command
        .args(["--type", "text/plain;charset=utf-8"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| PlatformError::Message(format!("Could not launch wl-copy: {error}")))?;
    let write = child
        .stdin
        .take()
        .expect("wl-copy stdin is piped")
        .write_all(text.as_bytes());
    let status = child.wait();
    write
        .map_err(|error| PlatformError::Message(format!("Could not write to wl-copy: {error}")))?;
    if status.is_ok_and(|status| status.success()) {
        Ok(())
    } else {
        Err(PlatformError::Message(
            "The Wayland compositor rejected clipboard copy".into(),
        ))
    }
}

/// Compares a captured native target without changing the active focus watch.
#[cfg(windows)]
pub fn windows_target_is_current(target: &Target) -> bool {
    !matches!(target, Target::Unavailable) && windows::desktop_target() == *target
}

#[cfg(windows)]
pub fn show_passive_popup(
    popup: isize,
    main: isize,
    width: i32,
    height: i32,
) -> Result<(), PlatformError> {
    windows::show_passive_popup(popup as _, main as _, width, height)
}
