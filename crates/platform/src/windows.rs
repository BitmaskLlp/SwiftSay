use std::{
    cell::RefCell,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Sender, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, GlobalFree, HWND, LPARAM, LRESULT,
        LocalFree, SetLastError, WAIT_OBJECT_0, WPARAM,
    },
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        SECURITY_ATTRIBUTES,
    },
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
        LibraryLoader::GetModuleHandleW,
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        Threading::{
            CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
            WaitForSingleObject,
        },
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

use crate::{Callback, Delivery, Modifier, PlatformError, Shortcut, ShortcutEvent, Target};

const CF_UNICODETEXT: u32 = 13;
const INITIAL_ID: i32 = 1;

fn error(message: &str) -> PlatformError {
    PlatformError::Message(format!(
        "Windows: {message}: {}",
        std::io::Error::last_os_error()
    ))
}

struct Handle(usize);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

const TOGGLE_EVENT: &str = "Local\\SwiftSay.Toggle.v1";

fn create_toggle_event() -> Result<Handle, PlatformError> {
    // The owner-rights ACE gives the creating user access to the session-local event.
    let sddl = wide("D:P(A;;GA;;;OW)");
    let mut security_descriptor = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut security_descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(error("Could not protect local shortcut event"));
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security_descriptor,
        bInheritHandle: 0,
    };
    let name = wide(TOGGLE_EVENT);
    let handle = unsafe { CreateEventW(&attributes, 0, 0, name.as_ptr()) };
    let last_error = unsafe { GetLastError() };
    unsafe { LocalFree(security_descriptor.cast()) };
    if handle.is_null() {
        return Err(PlatformError::Message(format!(
            "Windows: Could not create local shortcut event: {}",
            std::io::Error::from_raw_os_error(last_error as i32)
        )));
    }
    let handle = Handle(handle as usize);
    if last_error == ERROR_ALREADY_EXISTS {
        return Err(PlatformError::Message(
            "Windows: The local shortcut event is already in use".into(),
        ));
    }
    Ok(handle)
}

pub(crate) fn send_toggle() -> Result<(), PlatformError> {
    let name = wide(TOGGLE_EVENT);
    let event = unsafe { OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr()) };
    if event.is_null() {
        return Err(error("Could not connect to the running desktop app"));
    }
    let event = Handle(event as usize);
    if unsafe { SetEvent(event.0 as _) } == 0 {
        return Err(error("Could not send toggle to the running desktop app"));
    }
    Ok(())
}

impl Handle {
    fn acquire() -> Result<Self, PlatformError> {
        let name = "Local\\SwiftSay.Desktop.v1\0"
            .encode_utf16()
            .collect::<Vec<_>>();
        let handle = unsafe { CreateMutexW(null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(error("Could not create desktop instance mutex"));
        }
        let instance = Self(handle as usize);
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return Err(PlatformError::AlreadyRunning);
        }
        Ok(instance)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0 as _) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Chord {
    key: u32,
    mods: u32,
}

impl Chord {
    fn parse(shortcut: &Shortcut) -> Result<Self, PlatformError> {
        let key = match shortcut.key.to_ascii_uppercase().as_str() {
            "SPACE" | " " => u32::from(VK_SPACE),
            "ENTER" | "RETURN" => u32::from(VK_RETURN),
            "ESC" | "ESCAPE" => u32::from(VK_ESCAPE),
            "TAB" => u32::from(VK_TAB),
            "BACKSPACE" => u32::from(VK_BACK),
            "INSERT" | "INS" => u32::from(VK_INSERT),
            "DELETE" | "DEL" => u32::from(VK_DELETE),
            "HOME" => u32::from(VK_HOME),
            "END" => u32::from(VK_END),
            "PAGEUP" | "PAGE_UP" => u32::from(VK_PRIOR),
            "PAGEDOWN" | "PAGE_DOWN" => u32::from(VK_NEXT),
            "PAUSE" | "BREAK" => u32::from(VK_PAUSE),
            "PRINTSCREEN" | "PRINT" => u32::from(VK_SNAPSHOT),
            "`" | "GRAVE" | "BACKQUOTE" => u32::from(VK_OEM_3),
            "-" | "MINUS" => u32::from(VK_OEM_MINUS),
            "=" | "EQUAL" => u32::from(VK_OEM_PLUS),
            "[" | "BRACKETLEFT" => u32::from(VK_OEM_4),
            "]" | "BRACKETRIGHT" => u32::from(VK_OEM_6),
            "\\" | "BACKSLASH" => u32::from(VK_OEM_5),
            ";" | "SEMICOLON" => u32::from(VK_OEM_1),
            "'" | "APOSTROPHE" => u32::from(VK_OEM_7),
            "," | "COMMA" => u32::from(VK_OEM_COMMA),
            "." | "PERIOD" => u32::from(VK_OEM_PERIOD),
            "/" | "SLASH" => u32::from(VK_OEM_2),
            name if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() => {
                u32::from(name.as_bytes()[0])
            }
            name => name
                .strip_prefix('F')
                .and_then(|number| number.parse::<u32>().ok())
                .filter(|number| (1..=24).contains(number))
                .map(|number| u32::from(VK_F1) + number - 1)
                .ok_or_else(|| {
                    PlatformError::Message("Windows: Unsupported shortcut key".into())
                })?,
        };
        let mods = shortcut.modifiers.iter().fold(0, |mods, modifier| {
            mods | match modifier {
                Modifier::Control => MOD_CONTROL,
                Modifier::Alt => MOD_ALT,
                Modifier::Shift => MOD_SHIFT,
                Modifier::Super => MOD_WIN,
            }
        });
        Ok(Self { key, mods })
    }
}

fn current_modifiers() -> u32 {
    let pressed = |key| unsafe { GetAsyncKeyState(i32::from(key)) < 0 };
    let mut mods = 0;
    for (key, mask) in [
        (VK_CONTROL, MOD_CONTROL),
        (VK_MENU, MOD_ALT),
        (VK_SHIFT, MOD_SHIFT),
    ] {
        if pressed(key) {
            mods |= mask;
        }
    }
    if pressed(VK_LWIN) || pressed(VK_RWIN) {
        mods |= MOD_WIN;
    }
    mods
}

struct HookState {
    chord: Option<Chord>,
    id: i32,
    pressed: bool,
    events: Sender<ShortcutEvent>,
}

impl HookState {
    fn rebind(&mut self, shortcut: &Shortcut) -> Result<(), PlatformError> {
        let chord = Chord::parse(shortcut)?;
        if self.chord == Some(chord) {
            return Ok(());
        }
        if self.pressed {
            return Err(PlatformError::Message(
                "Release the current shortcut before changing it".into(),
            ));
        }
        let id = if self.id == INITIAL_ID {
            INITIAL_ID + 1
        } else {
            INITIAL_ID
        };
        if unsafe { RegisterHotKey(null_mut(), id, chord.mods | MOD_NOREPEAT, chord.key) } == 0 {
            return Err(error(
                "Could not register the shortcut. It may already be in use",
            ));
        }
        if self.chord.is_some() {
            unsafe { UnregisterHotKey(null_mut(), self.id) };
        }
        self.chord = Some(chord);
        self.id = id;
        Ok(())
    }
}

thread_local! {
    static HOOK: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn keyboard_hook(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // The system supplies a KBDLLHOOKSTRUCT for HC_ACTION.
        let key = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if key.flags & LLKHF_INJECTED == 0 {
            let handled = HOOK.with_borrow_mut(|hook| {
                let Some(state) = hook.as_mut() else {
                    return false;
                };
                let Some(chord) = state.chord else {
                    return false;
                };
                if chord.key != key.vkCode {
                    return false;
                }
                match message as u32 {
                    WM_KEYDOWN | WM_SYSKEYDOWN if state.pressed => true,
                    WM_KEYDOWN | WM_SYSKEYDOWN if current_modifiers() == chord.mods => {
                        state.pressed = true;
                        let _ = state.events.send(ShortcutEvent::Pressed);
                        true
                    }
                    WM_KEYUP | WM_SYSKEYUP if state.pressed => {
                        state.pressed = false;
                        let _ = state.events.send(ShortcutEvent::Released);
                        true
                    }
                    _ => false,
                }
            });
            if handled {
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

type RebindRequest = (Shortcut, SyncSender<Result<(), PlatformError>>);

pub(crate) struct Desktop {
    _instance: Handle,
    running: Arc<AtomicBool>,
    commands: Sender<RebindRequest>,
    error: Arc<Mutex<Option<String>>>,
    worker: Option<JoinHandle<()>>,
    dispatch: Option<JoinHandle<()>>,
}

impl Desktop {
    pub(crate) fn start(shortcut: Shortcut, callback: Callback) -> Result<Self, PlatformError> {
        let instance = Handle::acquire()?;
        let toggle = create_toggle_event();
        let running = Arc::new(AtomicBool::new(true));
        let (commands, requests) = mpsc::channel::<RebindRequest>();
        let (events, receive_events) = mpsc::channel();
        let dispatch = thread::spawn(move || {
            while let Ok(event) = receive_events.recv() {
                callback(event);
            }
        });
        let worker_running = running.clone();
        let error = Arc::new(Mutex::new(None));
        let worker_error = error.clone();
        let (ready, started) = mpsc::sync_channel(0);
        let worker = thread::spawn(move || {
            let module = unsafe { GetModuleHandleW(null()) };
            let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0) };
            let mut state = HookState {
                chord: None,
                id: INITIAL_ID,
                pressed: false,
                events,
            };
            if hook.is_null() {
                *worker_error.lock().unwrap() =
                    Some(self::error("Could not install the keyboard hook").to_string());
            } else if let Err(err) = state.rebind(&shortcut) {
                *worker_error.lock().unwrap() = Some(err.to_string());
            }
            HOOK.with_borrow_mut(|current| *current = Some(state));
            let _ = ready.send(());
            let mut message = MSG::default();
            while worker_running.load(Ordering::Relaxed) {
                while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
                if toggle.as_ref().is_ok_and(|event| unsafe {
                    WaitForSingleObject(event.0 as _, 0) == WAIT_OBJECT_0
                }) {
                    HOOK.with_borrow(|state| {
                        let _ = state.as_ref().unwrap().events.send(ShortcutEvent::Toggle);
                    });
                }
                while let Ok((shortcut, reply)) = requests.try_recv() {
                    let result = if hook.is_null() {
                        Err(PlatformError::Message(
                            "Windows keyboard hook is unavailable".into(),
                        ))
                    } else {
                        HOOK.with_borrow_mut(|state| state.as_mut().unwrap().rebind(&shortcut))
                    };
                    if result.is_ok() {
                        *worker_error.lock().unwrap() = None;
                    }
                    let _ = reply.send(result);
                }
                thread::sleep(Duration::from_millis(5));
            }
            if let Some(state) = HOOK.with_borrow_mut(Option::take)
                && state.chord.is_some()
            {
                unsafe { UnregisterHotKey(null_mut(), state.id) };
            }
            if !hook.is_null() {
                unsafe { UnhookWindowsHookEx(hook) };
            }
        });
        started.recv().map_err(|_| {
            PlatformError::Message("Windows shortcut thread failed to start".into())
        })?;
        Ok(Self {
            _instance: instance,
            running,
            commands,
            error,
            worker: Some(worker),
            dispatch: Some(dispatch),
        })
    }

    pub(crate) fn shortcut_error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }

    pub(crate) fn rebind(&self, shortcut: Shortcut) -> Result<(), PlatformError> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send((shortcut, reply))
            .map_err(|_| PlatformError::Message("Windows shortcut thread closed".into()))?;
        result
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| PlatformError::Message("Windows shortcut registration timed out".into()))?
    }

    pub(crate) fn deliver(&self, target: &Target, text: &str, confirmed: bool) -> Delivery {
        let Target::Windows { foreground, focus } = *target else {
            return Delivery::ManualPaste;
        };
        if target != &desktop_target() {
            return Delivery::ManualPaste;
        }
        let terminal = is_terminal_window(foreground as HWND);
        if !confirmed && (terminal || !native_edit(focus as HWND)) {
            return Delivery::NeedsConfirmation;
        }
        if terminal {
            return self.deliver_terminal_paste(target, text);
        }
        let events = text
            .encode_utf16()
            .flat_map(|unit| {
                [0, KEYEVENTF_KEYUP].map(move |release| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: 0,
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | release,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                })
            })
            .collect::<Vec<_>>();
        let Ok(count) = u32::try_from(events.len()) else {
            return Delivery::ManualPaste;
        };
        if events.is_empty() || current_modifiers() != 0 || target != &desktop_target() {
            return Delivery::ManualPaste;
        }
        let delivered = unsafe { SendInput(count, events.as_ptr(), size_of::<INPUT>() as i32) };
        match delivered {
            sent if sent == count => Delivery::Inserted,
            0 => Delivery::ManualPaste,
            _ => Delivery::Uncertain,
        }
    }

    fn deliver_terminal_paste(&self, target: &Target, text: &str) -> Delivery {
        if text.is_empty() || current_modifiers() != 0 || target != &desktop_target() {
            return Delivery::ManualPaste;
        }
        if copy(text).is_err() || current_modifiers() != 0 || target != &desktop_target() {
            return Delivery::ManualPaste;
        }
        // Send Shift+Insert (extended Insert key) so Windows Terminal, conhost,
        // ConEmu, and Mintty paste from clipboard as bracketed text instead of
        // forwarding raw Ctrl+V to CLI apps like Codex CLI.
        let events = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SHIFT,
                        wScan: 0x2A,
                        dwFlags: 0,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_INSERT,
                        wScan: 0x52,
                        dwFlags: KEYEVENTF_EXTENDEDKEY,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_INSERT,
                        wScan: 0x52,
                        dwFlags: KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_SHIFT,
                        wScan: 0x2A,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        let count = events.len() as u32;
        let delivered = unsafe { SendInput(count, events.as_ptr(), size_of::<INPUT>() as i32) };
        match delivered {
            sent if sent == count => Delivery::Inserted,
            0 => Delivery::ManualPaste,
            _ => Delivery::Uncertain,
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(dispatch) = self.dispatch.take() {
            let _ = dispatch.join();
        }
    }
}

pub(crate) fn desktop_target() -> Target {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return Target::Unavailable;
    }
    let thread = unsafe { GetWindowThreadProcessId(foreground, null_mut()) };
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..GUITHREADINFO::default()
    };
    if thread == 0
        || unsafe { GetGUIThreadInfo(thread, &mut info) } == 0
        || info.hwndFocus.is_null()
    {
        return Target::Unavailable;
    }
    Target::Windows {
        foreground: foreground as usize,
        focus: info.hwndFocus as usize,
    }
}

fn window_class(window: HWND) -> String {
    let mut class = [0u16; 64];
    let count = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    String::from_utf16_lossy(&class[..count.max(0) as usize]).to_ascii_lowercase()
}

fn is_terminal_window(window: HWND) -> bool {
    matches!(
        window_class(window).as_str(),
        "consolewindowclass"
            | "cascadia_hosting_window_class"
            | "virtualconsoleclass"
            | "mintty"
    )
}

fn native_edit(window: HWND) -> bool {
    let class = window_class(window);
    class == "edit" || class.starts_with("richedit")
}

pub(crate) fn copy(text: &str) -> Result<(), PlatformError> {
    if text.contains('\0') {
        return Err(PlatformError::Message(
            "Text contains a character Windows clipboard cannot represent".into(),
        ));
    }
    let text = text
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    // A real top-level owner is required after EmptyClipboard.
    let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
    let owner = unsafe {
        CreateWindowExW(
            WS_EX_NOACTIVATE,
            class.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        )
    };
    if owner.is_null() {
        return Err(error("Could not create clipboard owner"));
    }
    let result = copy_with_owner(owner, &text);
    unsafe { DestroyWindow(owner) };
    result
}

fn copy_with_owner(owner: HWND, text: &[u16]) -> Result<(), PlatformError> {
    let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(text)) };
    if handle.is_null() {
        return Err(error("Could not allocate clipboard text"));
    }
    let memory = unsafe { GlobalLock(handle) as *mut u16 };
    if memory.is_null() {
        let err = error("Could not lock clipboard text");
        unsafe { GlobalFree(handle) };
        return Err(err);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(text.as_ptr(), memory, text.len());
        GlobalUnlock(handle);
    }
    if unsafe { OpenClipboard(owner) } == 0 {
        let err = error("Clipboard is busy");
        unsafe { GlobalFree(handle) };
        return Err(err);
    }
    let result = if unsafe { EmptyClipboard() } == 0
        || unsafe { SetClipboardData(CF_UNICODETEXT, handle) }.is_null()
    {
        let err = error("Could not publish clipboard text");
        unsafe { GlobalFree(handle) };
        Err(err)
    } else {
        Ok(())
    };
    unsafe { CloseClipboard() };
    result
}

pub(crate) fn show_passive_popup(
    popup: HWND,
    main: HWND,
    width: i32,
    height: i32,
) -> Result<(), PlatformError> {
    let monitor = unsafe { MonitorFromWindow(main, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return Err(error("Could not locate the recording indicator display"));
    }
    let previous = unsafe { GetWindowLongPtrW(popup, GWL_EXSTYLE) };
    unsafe { SetLastError(0) };
    if unsafe { SetWindowLongPtrW(popup, GWL_EXSTYLE, previous | WS_EX_NOACTIVATE as isize) } == 0
        && unsafe { GetLastError() } != 0
    {
        return Err(error(
            "Could not make the recording indicator non-activating",
        ));
    }
    let work = info.rcWork;
    let x = work.left + (work.right - work.left - width) / 2;
    let y = work.bottom - height - 20;
    if unsafe {
        SetWindowPos(
            popup,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    } == 0
    {
        return Err(error("Could not show the recording indicator"));
    }
    Ok(())
}
