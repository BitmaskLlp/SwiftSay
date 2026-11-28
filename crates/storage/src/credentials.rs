use std::{collections::HashMap, sync::Mutex};

use url::Url;
use zeroize::Zeroizing;

use crate::StorageError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialStatus {
    Missing,
    Session,
    Saved,
}

#[derive(Default)]
pub struct Credentials {
    session: Mutex<HashMap<String, Zeroizing<String>>>,
}

impl Credentials {
    pub fn status(&self, endpoint: &str) -> CredentialStatus {
        let Ok(origin) = origin(endpoint) else {
            return CredentialStatus::Missing;
        };
        if let Ok(session) = self.session.lock()
            && session.contains_key(&origin)
        {
            return CredentialStatus::Session;
        }
        match platform::get(&origin) {
            Ok(Some(secret)) => {
                drop(Zeroizing::new(secret));
                CredentialStatus::Saved
            }
            _ => CredentialStatus::Missing,
        }
    }

    pub fn get(&self, endpoint: &str) -> Result<Option<String>, StorageError> {
        let origin = origin(endpoint)?;
        let session = self
            .session
            .lock()
            .map_err(|_| StorageError::CredentialStoreUnavailable)?;
        if let Some(secret) = session.get(&origin) {
            return Ok(Some(secret.as_str().to_owned()));
        }
        platform::get(&origin)
    }

    pub fn set(&self, endpoint: &str, secret: &str) -> Result<(), StorageError> {
        let origin = origin(endpoint)?;
        check_secret(secret)?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| StorageError::CredentialStoreUnavailable)?;
        platform::set(&origin, secret)?;
        session.remove(&origin);
        Ok(())
    }

    pub fn set_for_session(&self, endpoint: &str, secret: &str) -> Result<(), StorageError> {
        let origin = origin(endpoint)?;
        check_secret(secret)?;
        self.session
            .lock()
            .map_err(|_| StorageError::CredentialStoreUnavailable)?
            .insert(origin, Zeroizing::new(secret.to_owned()));
        Ok(())
    }

    pub fn remove(&self, endpoint: &str) -> Result<(), StorageError> {
        let origin = origin(endpoint)?;
        let mut session = self
            .session
            .lock()
            .map_err(|_| StorageError::CredentialStoreUnavailable)?;
        session.remove(&origin);
        platform::remove(&origin)
    }
}

fn check_secret(secret: &str) -> Result<(), StorageError> {
    if secret.trim().is_empty() || secret.len() > 2560 || secret.chars().any(char::is_control) {
        return Err(StorageError::InvalidCredential);
    }
    Ok(())
}

fn origin(endpoint: &str) -> Result<String, StorageError> {
    let url = Url::parse(endpoint).map_err(|_| StorageError::InvalidOrigin)?;
    if url.scheme() != "https"
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(StorageError::InvalidOrigin);
    }
    Ok(url.origin().ascii_serialization())
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        io::Write,
        path::Path,
        process::{Command, Output, Stdio},
        thread,
        time::{Duration, Instant},
    };

    use zeroize::Zeroizing;

    use crate::StorageError;

    const UNAVAILABLE: StorageError = StorageError::CredentialStoreUnavailable;
    const SERVICE: &str = "SwiftSay";

    pub fn get(origin: &str) -> Result<Option<String>, StorageError> {
        let output = invoke("lookup", origin, None)?;
        if output.status.success() {
            let bytes = Zeroizing::new(output.stdout);
            let secret =
                std::str::from_utf8(&bytes).map_err(|_| StorageError::InvalidCredential)?;
            let secret = secret.strip_suffix('\n').unwrap_or(secret);
            super::check_secret(secret)?;
            return Ok(Some(secret.to_owned()));
        }
        let _bytes = Zeroizing::new(output.stdout);
        if output.status.code() == Some(1) && output.stderr.is_empty() {
            return Ok(None);
        }
        Err(UNAVAILABLE)
    }

    pub fn set(origin: &str, secret: &str) -> Result<(), StorageError> {
        let output = invoke("store", origin, Some(secret))?;
        output.status.success().then_some(()).ok_or(UNAVAILABLE)
    }

    pub fn remove(origin: &str) -> Result<(), StorageError> {
        // Lookup asks Secret Service to unlock a matching item. The clear
        // operation only removes unlocked items.
        let Some(secret) = get(origin)? else {
            return Ok(());
        };
        drop(Zeroizing::new(secret));
        let output = invoke("clear", origin, None)?;
        if output.status.success() && get(origin)?.map(Zeroizing::new).is_none() {
            Ok(())
        } else {
            Err(UNAVAILABLE)
        }
    }

    fn invoke(operation: &str, origin: &str, secret: Option<&str>) -> Result<Output, StorageError> {
        let executable = [
            "/usr/bin/secret-tool",
            "/run/current-system/sw/bin/secret-tool",
        ]
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .ok_or(UNAVAILABLE)?;
        let mut command = Command::new(executable);
        command.arg(operation);
        if secret.is_some() {
            command.arg("--label=SwiftSay API key");
        }
        let mut child = command
            .args(["application", SERVICE, "origin", origin])
            .stdin(if secret.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| UNAVAILABLE)?;

        if let Some(secret) = secret
            && child
                .stdin
                .take()
                .ok_or(UNAVAILABLE)?
                .write_all(secret.as_bytes())
                .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(UNAVAILABLE);
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut backoff = Duration::from_millis(1);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return child.wait_with_output().map_err(|_| UNAVAILABLE),
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(UNAVAILABLE);
                }
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{ptr, slice};

    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError},
        Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
            CredReadW, CredWriteW,
        },
    };
    use zeroize::Zeroizing;

    use crate::StorageError;

    const UNAVAILABLE: StorageError = StorageError::CredentialStoreUnavailable;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    fn target(origin: &str) -> Vec<u16> {
        wide(&format!("SwiftSay:{origin}"))
    }

    pub fn get(origin: &str) -> Result<Option<String>, StorageError> {
        let mut credential = ptr::null_mut();
        // Credential Manager allocates the result and keeps it valid until CredFree.
        unsafe {
            if CredReadW(
                target(origin).as_ptr(),
                CRED_TYPE_GENERIC,
                0,
                &mut credential,
            ) == 0
            {
                return if GetLastError() == ERROR_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(UNAVAILABLE)
                };
            }
            let record = &*credential;
            let result = if record.CredentialBlobSize == 0 || record.CredentialBlob.is_null() {
                Err(StorageError::InvalidCredential)
            } else {
                let bytes = slice::from_raw_parts_mut(
                    record.CredentialBlob,
                    record.CredentialBlobSize as usize,
                );
                let secret = std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| StorageError::InvalidCredential);
                zeroize::Zeroize::zeroize(bytes);
                secret
            };
            CredFree(credential.cast());
            result.map(Some)
        }
    }

    pub fn set(origin: &str, secret: &str) -> Result<(), StorageError> {
        let mut target = target(origin);
        let mut username = wide("SwiftSay");
        let mut bytes = Zeroizing::new(secret.as_bytes().to_vec());
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: bytes.len() as u32,
            CredentialBlob: bytes.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: username.as_mut_ptr(),
            ..Default::default()
        };
        // The record and its buffers remain live throughout this synchronous call.
        let success = unsafe { CredWriteW(&record, 0) };
        (success != 0).then_some(()).ok_or(UNAVAILABLE)
    }

    pub fn remove(origin: &str) -> Result<(), StorageError> {
        // Keep the null-terminated target alive through the Credential Manager call.
        unsafe {
            if CredDeleteW(target(origin).as_ptr(), CRED_TYPE_GENERIC, 0) != 0
                || GetLastError() == ERROR_NOT_FOUND
            {
                Ok(())
            } else {
                Err(UNAVAILABLE)
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use crate::StorageError;

    pub fn get(_origin: &str) -> Result<Option<String>, StorageError> {
        Err(StorageError::CredentialStoreUnavailable)
    }

    pub fn set(_origin: &str, _secret: &str) -> Result<(), StorageError> {
        Err(StorageError::CredentialStoreUnavailable)
    }

    pub fn remove(_origin: &str) -> Result<(), StorageError> {
        Err(StorageError::CredentialStoreUnavailable)
    }
}
