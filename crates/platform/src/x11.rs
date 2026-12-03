use std::{
    collections::BTreeSet,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use x11rb::{
    CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    protocol::{
        Event, xkb,
        xproto::{
            self, Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt, CreateWindowAux,
            EventMask, GrabMode, ModMask, PropMode, SelectionNotifyEvent, SelectionRequestEvent,
            Window, WindowClass,
        },
        xtest,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

use crate::{Callback, Delivery, Modifier, PlatformError, Shortcut, ShortcutEvent, Target};

const KEY_PRESS: u8 = 2;
const KEY_RELEASE: u8 = 3;
const KEYSPACE: u32 = 0x20;
const INSERT: u32 = 0xff63;
const CONTROL_LEFT: u32 = 0xffe3;
const CONTROL_RIGHT: u32 = 0xffe4;
const SHIFT_LEFT: u32 = 0xffe1;
const SHIFT_RIGHT: u32 = 0xffe2;
const ALT_LEFT: u32 = 0xffe9;
const ALT_RIGHT: u32 = 0xffea;
const SUPER_LEFT: u32 = 0xffeb;
const SUPER_RIGHT: u32 = 0xffec;
const NUM_LOCK: u32 = 0xff7f;
const CAPS_LOCK: u32 = 0xffe5;
const SCROLL_LOCK: u32 = 0xff14;

fn platform_error(error: impl std::fmt::Display) -> PlatformError {
    PlatformError::Message(format!("X11: {error}"))
}

#[derive(Clone, Copy)]
struct Atoms {
    clipboard: Atom,
    primary: Atom,
    targets: Atom,
    utf8: Atom,
    plain: Atom,
    client_leader: Atom,
    wm_class: Atom,
}

impl Atoms {
    fn load(connection: &RustConnection) -> Result<Self, PlatformError> {
        let intern = |name: &[u8]| {
            connection
                .intern_atom(false, name)
                .map_err(platform_error)?
                .reply()
                .map(|reply| reply.atom)
                .map_err(platform_error)
        };
        Ok(Self {
            clipboard: intern(b"CLIPBOARD")?,
            primary: Atom::from(AtomEnum::PRIMARY),
            targets: intern(b"TARGETS")?,
            utf8: intern(b"UTF8_STRING")?,
            plain: intern(b"text/plain;charset=utf-8")?,
            client_leader: intern(b"WM_CLIENT_LEADER")?,
            wm_class: intern(b"WM_CLASS")?,
        })
    }
}

struct Mapping {
    first: u8,
    symbols: Vec<u32>,
    stride: usize,
    modifier_keys: Vec<u8>,
    modifier_stride: usize,
}

impl Mapping {
    fn read(connection: &RustConnection) -> Result<Self, PlatformError> {
        let first = connection.setup().min_keycode;
        let key_count = connection.setup().max_keycode - first + 1;
        let keys = connection
            .get_keyboard_mapping(first, key_count)
            .map_err(platform_error)?;
        let modifiers = connection.get_modifier_mapping().map_err(platform_error)?;
        let keys = keys.reply().map_err(platform_error)?;
        let modifiers = modifiers.reply().map_err(platform_error)?;
        let stride = usize::from(keys.keysyms_per_keycode);
        if stride == 0 {
            return Err(platform_error("No keyboard layout is available"));
        }
        Ok(Self {
            first,
            symbols: keys.keysyms,
            stride,
            modifier_stride: modifiers.keycodes.len() / 8,
            modifier_keys: modifiers.keycodes,
        })
    }

    fn key(&self, symbol: u32) -> Option<u8> {
        self.symbols
            .chunks_exact(self.stride)
            .position(|row| row.first() == Some(&symbol))
            .map(|index| self.first + index as u8)
    }

    fn mask(&self, symbols: &[u32]) -> u16 {
        if self.modifier_stride == 0 {
            return 0;
        }
        self.modifier_keys
            .chunks_exact(self.modifier_stride)
            .enumerate()
            .fold(0, |mask, (index, keys)| {
                let found = keys
                    .iter()
                    .filter_map(|&key| key.checked_sub(self.first))
                    .any(|offset| {
                        let start = usize::from(offset) * self.stride;
                        self.symbols
                            .get(start..start + self.stride)
                            .is_some_and(|row| row.iter().any(|symbol| symbols.contains(symbol)))
                    });
                if found { mask | (1 << index) } else { mask }
            })
    }
}

type Grab = (u8, u16);

fn keysym(key: &str) -> Option<u32> {
    match key.to_ascii_lowercase().as_str() {
        "space" | " " => Some(KEYSPACE),
        "escape" | "esc" => Some(0xff1b),
        "return" | "enter" => Some(0xff0d),
        "tab" => Some(0xff09),
        "backspace" => Some(0xff08),
        "pause" | "break" => Some(0xff13),
        "home" => Some(0xff50),
        "pageup" | "page_up" => Some(0xff55),
        "pagedown" | "page_down" => Some(0xff56),
        "end" => Some(0xff57),
        "printscreen" | "print" => Some(0xff61),
        "insert" | "ins" => Some(0xff63),
        "delete" | "del" => Some(0xffff),
        "grave" | "backquote" => Some(u32::from(b'`')),
        "minus" => Some(u32::from(b'-')),
        "equal" => Some(u32::from(b'=')),
        "bracketleft" => Some(u32::from(b'[')),
        "bracketright" => Some(u32::from(b']')),
        "backslash" => Some(u32::from(b'\\')),
        "semicolon" => Some(u32::from(b';')),
        "apostrophe" => Some(u32::from(b'\'')),
        "comma" => Some(u32::from(b',')),
        "period" => Some(u32::from(b'.')),
        "slash" => Some(u32::from(b'/')),
        name if name.len() == 1 && name.is_ascii() => Some(u32::from(name.as_bytes()[0])),
        name => name
            .strip_prefix('f')
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|number| (1..=24).contains(number))
            .map(|number| 0xffbd + number),
    }
}

fn grabs(mapping: &Mapping, shortcut: &Shortcut) -> Result<BTreeSet<Grab>, PlatformError> {
    let key = keysym(&shortcut.key)
        .and_then(|symbol| mapping.key(symbol))
        .ok_or_else(|| {
            platform_error("The shortcut key is unavailable in the active keyboard layout")
        })?;
    let mut active = 0;
    for modifier in &shortcut.modifiers {
        let mask = match modifier {
            Modifier::Control => mapping.mask(&[CONTROL_LEFT, CONTROL_RIGHT]),
            Modifier::Alt => mapping.mask(&[ALT_LEFT, ALT_RIGHT]),
            Modifier::Shift => mapping.mask(&[SHIFT_LEFT, SHIFT_RIGHT]),
            Modifier::Super => mapping.mask(&[SUPER_LEFT, SUPER_RIGHT]),
        };
        if mask.count_ones() != 1 {
            return Err(platform_error(
                "A shortcut modifier has an unsupported keyboard mapping",
            ));
        }
        active |= mask;
    }
    let locks = mapping.mask(&[CAPS_LOCK, NUM_LOCK, SCROLL_LOCK]);
    Ok((0..=0xffu16)
        .filter(|variant| variant & !locks == 0)
        .map(|variant| (key, active | variant))
        .collect())
}

#[derive(Default)]
struct Binding {
    shortcut: Option<Shortcut>,
    grabs: BTreeSet<Grab>,
    pressed: Option<u8>,
    error: Option<String>,
}

#[derive(Default)]
struct FocusWatch {
    window: Option<Window>,
    generation: u64,
}

impl FocusWatch {
    fn invalidate(&mut self, window: Window) {
        if self.window == Some(window) {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

struct Clipboard {
    text: String,
    paste_target: Option<Window>,
    primary: bool,
}

pub(crate) struct Desktop {
    connection: Arc<RustConnection>,
    root: Window,
    window: Window,
    atoms: Atoms,
    binding: Arc<Mutex<Binding>>,
    clipboard: Arc<Mutex<Option<Clipboard>>>,
    watch: Arc<Mutex<FocusWatch>>,
    clipboard_operation: Mutex<()>,
    transfers: Arc<AtomicU64>,
    revision: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    wake_tx: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

fn wake_pipe() -> Result<(OwnedFd, OwnedFd), PlatformError> {
    let mut fds = [-1; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(platform_error(std::io::Error::last_os_error()));
    }
    // pipe2 populated two fresh, valid file descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

impl Desktop {
    pub(crate) fn start(shortcut: Shortcut, callback: Callback) -> Result<Self, PlatformError> {
        let (connection, screen) = x11rb::connect(None).map_err(platform_error)?;
        let connection = Arc::new(connection);
        let root = connection.setup().roots[screen].root;
        let window = connection.generate_id().map_err(platform_error)?;
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .map_err(platform_error)?
            .check()
            .map_err(platform_error)?;
        let atoms = Atoms::load(&connection)?;
        let binding = Arc::new(Mutex::new(Binding::default()));
        let clipboard = Arc::new(Mutex::new(None));
        let transfers = Arc::new(AtomicU64::new(0));
        let revision = Arc::new(AtomicU64::new(1));
        let running = Arc::new(AtomicBool::new(true));
        let (wake_rx, wake_tx) = wake_pipe()?;
        let mut desktop = Self {
            connection,
            root,
            window,
            atoms,
            binding,
            clipboard,
            watch: Arc::new(Mutex::new(FocusWatch::default())),
            clipboard_operation: Mutex::new(()),
            transfers,
            revision,
            running,
            wake_tx,
            thread: None,
        };
        if let Err(error) =
            detectable_repeat(&desktop.connection).and_then(|()| desktop.rebind(shortcut.clone()))
        {
            let mut binding = desktop.binding.lock().unwrap();
            binding.shortcut = Some(shortcut);
            binding.error = Some(error.to_string());
            desktop.revision.fetch_add(1, Ordering::Release);
        }
        let event_loop = EventLoop {
            connection: desktop.connection.clone(),
            callback,
            root,
            window,
            atoms,
            binding: desktop.binding.clone(),
            clipboard: desktop.clipboard.clone(),
            watch: desktop.watch.clone(),
            transfers: desktop.transfers.clone(),
            revision: desktop.revision.clone(),
            running: desktop.running.clone(),
            wake_rx,
        };
        desktop.thread = Some(
            thread::Builder::new()
                .name("swiftsay-x11".into())
                .spawn(move || event_loop.run())
                .map_err(platform_error)?,
        );
        Ok(desktop)
    }

    pub(crate) fn shortcut_error(&self) -> Option<String> {
        self.binding.lock().unwrap().error.clone()
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub(crate) fn rebind(&self, shortcut: Shortcut) -> Result<(), PlatformError> {
        detectable_repeat(&self.connection)?;
        let mut binding = self.binding.lock().unwrap();
        if binding.pressed.is_some() {
            return Err(platform_error(
                "Release the current shortcut before changing it",
            ));
        }
        let result = rebind(&self.connection, self.root, &mut binding, shortcut);
        self.revision.fetch_add(1, Ordering::Release);
        result
    }

    pub(crate) fn target(&self) -> Target {
        let mut watch = self.watch.lock().unwrap();
        let Some(window) = focus(&self.connection).filter(|focus| *focus != self.root) else {
            return Target::Unavailable;
        };
        if watch.window != Some(window) {
            let result = self
                .connection
                .change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new()
                        .event_mask(EventMask::FOCUS_CHANGE | EventMask::STRUCTURE_NOTIFY),
                )
                .is_ok_and(|cookie| cookie.check().is_ok());
            if !result {
                return Target::Unavailable;
            }
            if let Some(previous) = watch.window {
                let _ = self.connection.change_window_attributes(
                    previous,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                );
            }
            watch.window = Some(window);
        }
        watch.generation = watch.generation.wrapping_add(1);
        if focus(&self.connection) != Some(window) {
            return Target::Unavailable;
        }
        Target::X11 {
            window,
            generation: watch.generation,
        }
    }

    fn target_matches(&self, target: &Target) -> bool {
        let Target::X11 { window, generation } = *target else {
            return false;
        };
        let watch = self.watch.lock().unwrap();
        watch.window == Some(window)
            && watch.generation == generation
            && focus(&self.connection) == Some(window)
    }

    pub(crate) fn copy(&self, text: &str) -> Result<(), PlatformError> {
        let _operation = self.clipboard_operation.lock().unwrap();
        self.offer(text, None, false)
    }

    fn offer(
        &self,
        text: &str,
        paste_target: Option<Window>,
        include_primary: bool,
    ) -> Result<(), PlatformError> {
        // A text selection fits into a single ChangeProperty request.
        if text.len().saturating_add(32) > self.connection.maximum_request_bytes() {
            return Err(platform_error(
                "The transcript exceeds the X11 selection transfer limit",
            ));
        }
        let mut clipboard = self.clipboard.lock().unwrap();
        self.connection
            .set_selection_owner(self.window, self.atoms.clipboard, CURRENT_TIME)
            .map_err(platform_error)?
            .check()
            .map_err(platform_error)?;
        if selection_owner(&self.connection, self.atoms.clipboard) != Some(self.window) {
            *clipboard = None;
            return Err(platform_error("Another application owns the clipboard"));
        }
        let primary = if include_primary {
            let _ = self
                .connection
                .set_selection_owner(self.window, self.atoms.primary, CURRENT_TIME)
                .and_then(|cookie| Ok(cookie.check()));
            selection_owner(&self.connection, self.atoms.primary) == Some(self.window)
        } else {
            false
        };
        *clipboard = Some(Clipboard {
            text: text.into(),
            paste_target,
            primary,
        });
        Ok(())
    }

    pub(crate) fn deliver(&self, target: &Target, text: &str, confirmed: bool) -> Delivery {
        let Target::X11 {
            window: expected, ..
        } = *target
        else {
            return Delivery::ManualPaste;
        };
        if !self.target_matches(target) {
            return Delivery::ManualPaste;
        }
        if !confirmed {
            return Delivery::NeedsConfirmation;
        }
        let _operation = self.clipboard_operation.lock().unwrap();
        let Ok(mapping) = Mapping::read(&self.connection) else {
            return Delivery::ManualPaste;
        };
        let terminal = is_terminal(&self.connection, expected, self.atoms);
        let (modifiers, paste_key) = match (mapping.key(SHIFT_LEFT), mapping.key(INSERT)) {
            // Prefer Shift+Insert universally: GUI apps paste from CLIPBOARD and
            // terminals paste from PRIMARY without forwarding raw Ctrl+V to CLIs.
            (Some(shift), Some(insert)) => (vec![shift], insert),
            _ if terminal => match (
                mapping.key(CONTROL_LEFT),
                mapping.key(SHIFT_LEFT),
                mapping.key(u32::from(b'v')),
            ) {
                (Some(control), Some(shift), Some(v)) => (vec![control, shift], v),
                _ => return Delivery::ManualPaste,
            },
            _ => match (mapping.key(CONTROL_LEFT), mapping.key(u32::from(b'v'))) {
                (Some(control), Some(v)) => (vec![control], v),
                _ => return Delivery::ManualPaste,
            },
        };
        let pointer = self
            .connection
            .query_pointer(self.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let pressed_modifiers = mapping.mask(&[
            CONTROL_LEFT,
            CONTROL_RIGHT,
            SHIFT_LEFT,
            SHIFT_RIGHT,
            ALT_LEFT,
            ALT_RIGHT,
            SUPER_LEFT,
            SUPER_RIGHT,
        ]);
        if pointer.is_none_or(|pointer| u16::from(pointer.mask) & pressed_modifiers != 0)
            || self
                .connection
                .extension_information(xtest::X11_EXTENSION_NAME)
                .ok()
                .flatten()
                .is_none()
        {
            return Delivery::ManualPaste;
        }
        let transfers = self.transfers.load(Ordering::Acquire);
        if self.offer(text, Some(expected), true).is_err() {
            return Delivery::ManualPaste;
        }
        let sent = self.paste(target, &modifiers, paste_key, pressed_modifiers);
        if sent != Delivery::Inserted {
            return sent;
        }
        let deadline = Instant::now() + Duration::from_millis(750);
        while Instant::now() < deadline {
            if self.transfers.load(Ordering::Acquire) != transfers {
                return Delivery::Inserted;
            }
            let owns_selection =
                selection_owner(&self.connection, self.atoms.clipboard) == Some(self.window)
                    || selection_owner(&self.connection, self.atoms.primary) == Some(self.window);
            if !self.target_matches(target) || !owns_selection {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        Delivery::Uncertain
    }
    fn paste(
        &self,
        target: &Target,
        modifiers: &[u8],
        paste_key: u8,
        modifier_mask: u16,
    ) -> Delivery {
        use xkb::ConnectionExt;
        // Keep other clients from changing the checked focus or clipboard owner
        // while the X server consumes the paste key sequence.
        let connection = &*self.connection;
        let Some(_server) = ServerGrab::acquire(connection) else {
            return Delivery::ManualPaste;
        };
        let pointer = connection
            .query_pointer(self.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        let layout = connection
            .xkb_get_state(u16::from(xkb::ID::USE_CORE_KBD))
            .ok()
            .and_then(|cookie| cookie.reply().ok());
        if pointer.is_none_or(|pointer| u16::from(pointer.mask) & modifier_mask != 0)
            || layout.is_none_or(|state| u8::from(state.group) != 0)
            || selection_owner(connection, self.atoms.clipboard) != Some(self.window)
            || !self.target_matches(target)
        {
            return Delivery::ManualPaste;
        }
        let mut sequence = Vec::with_capacity(modifiers.len() * 2 + 2);
        for &modifier in modifiers {
            sequence.push((KEY_PRESS, modifier));
        }
        sequence.push((KEY_PRESS, paste_key));
        sequence.push((KEY_RELEASE, paste_key));
        for &modifier in modifiers.iter().rev() {
            sequence.push((KEY_RELEASE, modifier));
        }
        let first_modifier = modifiers.first().copied();
        let mut complete = true;
        for (event, key) in sequence {
            let sent = xtest::fake_input(connection, event, key, CURRENT_TIME, self.root, 0, 0, 0)
                .is_ok_and(|cookie| cookie.check().is_ok());
            complete &= sent;
            if !sent && event == KEY_PRESS && Some(key) == first_modifier {
                return Delivery::Uncertain;
            }
        }
        if complete {
            Delivery::Inserted
        } else {
            Delivery::Uncertain
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let byte: u8 = 1;
        let _ = unsafe { libc::write(self.wake_tx.as_raw_fd(), (&raw const byte).cast(), 1) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct ServerGrab<'a>(&'a RustConnection);

impl<'a> ServerGrab<'a> {
    fn acquire(connection: &'a RustConnection) -> Option<Self> {
        connection.grab_server().ok()?.check().ok()?;
        Some(Self(connection))
    }
}

impl Drop for ServerGrab<'_> {
    fn drop(&mut self) {
        let _ = self.0.ungrab_server();
        let _ = self.0.flush();
    }
}

fn detectable_repeat(connection: &RustConnection) -> Result<(), PlatformError> {
    use xkb::ConnectionExt;
    let xkb = connection
        .xkb_use_extension(1, 0)
        .map_err(platform_error)?
        .reply()
        .map_err(platform_error)?;
    if !xkb.supported {
        return Err(platform_error(
            "The X server does not support detectable key repeat",
        ));
    }
    let repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
    let reply = connection
        .xkb_per_client_flags(
            u16::from(xkb::ID::USE_CORE_KBD),
            repeat,
            repeat,
            0u32.into(),
            0u32.into(),
            0u32.into(),
        )
        .map_err(platform_error)?
        .reply()
        .map_err(platform_error)?;
    if reply.value.contains(repeat) {
        Ok(())
    } else {
        Err(platform_error(
            "The X server rejected detectable key repeat",
        ))
    }
}

fn rebind(
    connection: &RustConnection,
    root: Window,
    binding: &mut Binding,
    shortcut: Shortcut,
) -> Result<(), PlatformError> {
    let desired = grabs(&Mapping::read(connection)?, &shortcut)?;
    let mut added = Vec::new();
    for &(key, mask) in desired.difference(&binding.grabs) {
        let result = connection
            .grab_key(
                false,
                root,
                mask.into(),
                key,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .map_err(platform_error)
            .and_then(|cookie| cookie.check().map_err(platform_error));
        if let Err(error) = result {
            for (key, mask) in added {
                let _ = connection.ungrab_key(key, root, ModMask::from(mask));
            }
            let _ = connection.flush();
            return Err(platform_error(format!(
                "Could not register the shortcut. It may already be in use ({error})"
            )));
        }
        added.push((key, mask));
    }
    for &(key, mask) in binding.grabs.difference(&desired) {
        connection
            .ungrab_key(key, root, mask.into())
            .map_err(platform_error)?;
    }
    connection.flush().map_err(platform_error)?;
    binding.grabs = desired;
    binding.shortcut = Some(shortcut);
    binding.error = None;
    Ok(())
}

fn focus(connection: &RustConnection) -> Option<Window> {
    let focus = connection.get_input_focus().ok()?.reply().ok()?.focus;
    (focus > 1).then_some(focus)
}

fn selection_owner(connection: &RustConnection, atom: Atom) -> Option<Window> {
    Some(
        connection
            .get_selection_owner(atom)
            .ok()?
            .reply()
            .ok()?
            .owner,
    )
}

fn ancestors(connection: &RustConnection, window: Window) -> impl Iterator<Item = Window> + '_ {
    std::iter::successors(Some(window), |window| {
        let reply = connection.query_tree(*window).ok()?.reply().ok()?;
        (reply.parent != NONE).then_some(reply.parent)
    })
    .take(24)
}

fn leader(connection: &RustConnection, window: Window, atom: Atom) -> Option<u32> {
    ancestors(connection, window).find_map(|window| {
        connection
            .get_property(false, window, atom, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?
            .value32()?
            .next()
    })
}

fn is_terminal(connection: &RustConnection, window: Window, atoms: Atoms) -> bool {
    ancestors(connection, window).any(|window| {
        connection
            .get_property(false, window, atoms.wm_class, AtomEnum::STRING, 0, 64)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .is_some_and(|reply| {
                let class = String::from_utf8_lossy(&reply.value).to_ascii_lowercase();
                [
                    "terminal",
                    "ptyxis",
                    "konsole",
                    "xterm",
                    "urxvt",
                    "rxvt",
                    "kitty",
                    "alacritty",
                    "wezterm",
                    "foot",
                    "ghostty",
                    "tilix",
                    "terminator",
                    "guake",
                    "yakuake",
                    "sakura",
                    "contour",
                    "tabby",
                    "hyper",
                    "rio",
                ]
                .iter()
                .any(|name| class.contains(name))
            })
    })
}

struct EventLoop {
    connection: Arc<RustConnection>,
    callback: Callback,
    root: Window,
    window: Window,
    atoms: Atoms,
    binding: Arc<Mutex<Binding>>,
    clipboard: Arc<Mutex<Option<Clipboard>>>,
    watch: Arc<Mutex<FocusWatch>>,
    transfers: Arc<AtomicU64>,
    revision: Arc<AtomicU64>,
    running: Arc<AtomicBool>,
    wake_rx: OwnedFd,
}

impl EventLoop {
    fn run(self) {
        let mut poll_fds = [
            libc::pollfd {
                fd: self.connection.stream().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.wake_rx.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        while self.running.load(Ordering::Relaxed) {
            match self.connection.poll_for_event() {
                Ok(Some(Event::KeyPress(event))) => {
                    let mut binding = self.binding.lock().unwrap();
                    if binding.pressed.is_none()
                        && binding
                            .grabs
                            .contains(&(event.detail, u16::from(event.state) & 0xff))
                    {
                        binding.pressed = Some(event.detail);
                        drop(binding);
                        (self.callback)(ShortcutEvent::Pressed);
                    }
                }
                Ok(Some(Event::KeyRelease(event))) => {
                    let mut binding = self.binding.lock().unwrap();
                    if binding.pressed == Some(event.detail) {
                        binding.pressed = None;
                        drop(binding);
                        (self.callback)(ShortcutEvent::Released);
                    }
                }
                Ok(Some(Event::SelectionRequest(event))) => self.selection(event),
                Ok(Some(Event::SelectionClear(event)))
                    if event.selection == self.atoms.clipboard
                        || event.selection == self.atoms.primary =>
                {
                    let mut clipboard = self.clipboard.lock().unwrap();
                    let owns_clipboard =
                        selection_owner(&self.connection, self.atoms.clipboard)
                            == Some(self.window);
                    let owns_primary =
                        selection_owner(&self.connection, self.atoms.primary) == Some(self.window);
                    if !owns_clipboard && !owns_primary {
                        *clipboard = None;
                    } else if !owns_primary
                        && let Some(entry) = clipboard.as_mut()
                    {
                        entry.primary = false;
                    }
                }
                Ok(Some(Event::FocusOut(event))) if event.mode == xproto::NotifyMode::NORMAL => {
                    self.watch.lock().unwrap().invalidate(event.event);
                }
                Ok(Some(Event::DestroyNotify(event))) => {
                    self.watch.lock().unwrap().invalidate(event.window);
                }
                Ok(Some(Event::MappingNotify(_))) => self.mapping_changed(),
                Ok(Some(_)) => {}
                Ok(None) => {
                    poll_fds[0].revents = 0;
                    poll_fds[1].revents = 0;
                    let ready = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, -1) };
                    if ready < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                        {
                            continue;
                        }
                        break;
                    }
                    if poll_fds[1].revents != 0 {
                        break;
                    }
                }
                Err(error) => {
                    self.binding.lock().unwrap().error = Some(platform_error(error).to_string());
                    self.revision.fetch_add(1, Ordering::Release);
                    (self.callback)(ShortcutEvent::Cancel);
                    break;
                }
            }
        }
    }

    fn mapping_changed(&self) {
        let mut binding = self.binding.lock().unwrap();
        let was_pressed = binding.pressed.take().is_some();
        if let Some(shortcut) = binding.shortcut.clone()
            && let Err(error) = detectable_repeat(&self.connection)
                .and_then(|()| rebind(&self.connection, self.root, &mut binding, shortcut))
        {
            for (key, mask) in std::mem::take(&mut binding.grabs) {
                let _ = self.connection.ungrab_key(key, self.root, mask.into());
            }
            let _ = self.connection.flush();
            binding.error = Some(error.to_string());
        }
        self.revision.fetch_add(1, Ordering::Release);
        drop(binding);
        if was_pressed {
            (self.callback)(ShortcutEvent::Cancel);
        }
    }

    fn selection(&self, request: SelectionRequestEvent) {
        let connection = &*self.connection;
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let clipboard = self.clipboard.lock().unwrap();
        let mut matches_target = false;
        let success = clipboard.as_ref().is_some_and(|clipboard| {
            let valid_selection = request.selection == self.atoms.clipboard
                || (clipboard.primary && request.selection == self.atoms.primary);
            if request.owner != self.window || !valid_selection {
                return false;
            }
            if request.target == self.atoms.targets {
                return connection
                    .change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &[self.atoms.targets, self.atoms.utf8, self.atoms.plain],
                    )
                    .is_ok_and(|cookie| cookie.check().is_ok());
            }
            if request.target != self.atoms.utf8 && request.target != self.atoms.plain {
                return false;
            }
            if let Some(target) = clipboard.paste_target {
                matches_target = ancestors(connection, request.requestor)
                    .any(|window| window == target)
                    || leader(connection, target, self.atoms.client_leader).is_some_and(
                        |target_leader| {
                            leader(connection, request.requestor, self.atoms.client_leader)
                                == Some(target_leader)
                        },
                    );
            }
            connection
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    request.target,
                    clipboard.text.as_bytes(),
                )
                .is_ok_and(|cookie| cookie.check().is_ok())
        });
        let event = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if success { property } else { NONE },
        };
        let notified = connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)
            .is_ok_and(|cookie| cookie.check().is_ok());
        if success && notified && matches_target {
            self.transfers.fetch_add(1, Ordering::Release);
        }
    }
}
