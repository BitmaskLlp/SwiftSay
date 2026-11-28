//! A same-user local command for compositor-configured shortcuts.

use std::{
    fs::{File, OpenOptions, remove_file, symlink_metadata},
    io::ErrorKind,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixDatagram,
        },
    },
    path::PathBuf,
    sync::Arc,
    sync::atomic::{AtomicBool, Ordering},
    thread::{self, JoinHandle},
};

use crate::{Callback, PlatformError, ShortcutEvent};

fn error(error: std::io::Error) -> PlatformError {
    PlatformError::Message(format!("Local shortcut command: {error}"))
}

fn session_dir() -> Result<PathBuf, PlatformError> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    if let Some(runtime) = &runtime {
        require_private(runtime)?;
    }
    let session = std::env::var_os("WAYLAND_DISPLAY")
        .or_else(|| std::env::var_os("DISPLAY"))
        .unwrap_or_default();
    use std::os::unix::ffi::OsStrExt;
    let display = session.as_bytes().iter().fold(0u64, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u64::from(*byte))
    });
    if let Some(runtime) = runtime {
        Ok(runtime.join(format!("swiftsay-{display:x}")))
    } else {
        let own_uid = unsafe { libc::geteuid() };
        Ok(PathBuf::from(format!(
            "/tmp/swiftsay-{own_uid}-{display:x}"
        )))
    }
}

fn require_private(path: &std::path::Path) -> Result<(), PlatformError> {
    let metadata = symlink_metadata(path).map_err(error)?;
    // The kernel assigns the effective uid of this process.
    let own_uid = unsafe { libc::geteuid() };
    if metadata.is_dir() && metadata.uid() == own_uid && metadata.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(PlatformError::Message(
            "The runtime directory must be private to this user".into(),
        ))
    }
}

pub fn send_toggle() -> Result<(), PlatformError> {
    let directory = session_dir()?;
    require_private(&directory)?;
    UnixDatagram::unbound()
        .and_then(|socket| socket.send_to(b"toggle", directory.join("toggle.sock")))
        .map_err(error)?;
    Ok(())
}

pub(crate) struct Listener {
    path: PathBuf,
    running: Arc<AtomicBool>,
    wake_tx: OwnedFd,
    thread: Option<JoinHandle<()>>,
    _lock: File,
}

fn wake_pipe() -> Result<(OwnedFd, OwnedFd), PlatformError> {
    let mut fds = [-1; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(error(std::io::Error::last_os_error()));
    }
    // pipe2 populated two fresh, valid file descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

impl Listener {
    pub(crate) fn start(callback: Callback) -> Result<Self, PlatformError> {
        Self::start_at(session_dir()?, callback)
    }

    fn start_at(directory: PathBuf, callback: Callback) -> Result<Self, PlatformError> {
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        match builder.create(&directory) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(error(err)),
        }
        require_private(&directory)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(directory.join("instance.lock"))
            .map_err(error)?;
        // The lock stays held throughout the listener lifetime.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::WouldBlock {
                return Err(PlatformError::AlreadyRunning);
            }
            return Err(error(err));
        }
        let path = directory.join("toggle.sock");
        match symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                remove_file(&path).map_err(error)?
            }
            Ok(_) => {
                return Err(PlatformError::Message(
                    "The shortcut socket path is occupied".into(),
                ));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(error(err)),
        }
        let socket = UnixDatagram::bind(&path).map_err(error)?;
        socket.set_nonblocking(true).map_err(error)?;
        let (wake_rx, wake_tx) = wake_pipe()?;
        let running = Arc::new(AtomicBool::new(true));
        let run = running.clone();
        let thread = thread::Builder::new()
            .name("swiftsay-ipc".into())
            .spawn(move || {
                let mut message = [0; 16];
                let mut poll_fds = [
                    libc::pollfd {
                        fd: socket.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: wake_rx.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                while run.load(Ordering::Relaxed) {
                    loop {
                        match socket.recv(&mut message) {
                            Ok(length) if &message[..length] == b"toggle" => {
                                callback(ShortcutEvent::Toggle)
                            }
                            Ok(_) => {}
                            Err(err)
                                if matches!(
                                    err.kind(),
                                    ErrorKind::WouldBlock | ErrorKind::Interrupted
                                ) =>
                            {
                                break;
                            }
                            Err(_) => return,
                        }
                    }
                    if !run.load(Ordering::Relaxed) {
                        break;
                    }
                    poll_fds[0].revents = 0;
                    poll_fds[1].revents = 0;
                    let ready = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, -1) };
                    if ready < 0 {
                        if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if poll_fds[1].revents != 0 {
                        break;
                    }
                }
            })
            .map_err(error)?;
        Ok(Self {
            path,
            running,
            wake_tx,
            thread: Some(thread),
            _lock: lock,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        let byte: u8 = 1;
        let _ = unsafe { libc::write(self.wake_tx.as_raw_fd(), (&raw const byte).cast(), 1) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::mpsc,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    #[test]
    #[ignore = "requires permission to bind a local Unix socket"]
    fn one_listener_forwards_only_toggle_and_releases_its_socket() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("swiftsay-ipc-{}-{nonce}", std::process::id()));
        let (sender, receiver) = mpsc::channel();
        let listener = Listener::start_at(
            directory.clone(),
            Arc::new(move |event| sender.send(event).unwrap()),
        )
        .unwrap();
        let duplicate = Listener::start_at(directory.clone(), Arc::new(|_| {}));
        assert!(matches!(duplicate, Err(error) if error.is_already_running()));
        let socket = UnixDatagram::unbound().unwrap();
        socket.send_to(b"other", &listener.path).unwrap();
        socket.send_to(b"toggle", &listener.path).unwrap();
        assert_eq!(
            receiver.recv_timeout(Duration::from_secs(1)).unwrap(),
            ShortcutEvent::Toggle
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(listener);
        assert!(!directory.join("toggle.sock").exists());
        drop(Listener::start_at(directory.clone(), Arc::new(|_| {})).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }
}
