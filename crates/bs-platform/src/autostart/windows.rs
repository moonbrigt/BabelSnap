use std::{
    io,
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};

use windows_sys::Win32::{
    Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS},
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW,
    },
};

use super::{OsAutoStart, PlatformError};

const RUN: *const u16 = windows_sys::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

pub(super) struct Entry {
    kind: REG_VALUE_TYPE,
    bytes: Vec<u8>,
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: this key was opened by RegOpenKeyExW or RegCreateKeyExW.
        unsafe { RegCloseKey(self.0) };
    }
}

fn value_name(startup: &OsAutoStart) -> Result<Vec<u16>, PlatformError> {
    if startup.app_name.is_empty() || startup.app_name.contains('\0') {
        return Err(PlatformError::Unavailable("开机启动项名称无效"));
    }
    Ok(startup.app_name.encode_utf16().chain([0]).collect())
}

pub(super) fn read(startup: &OsAutoStart) -> Result<Option<Entry>, PlatformError> {
    let name = value_name(startup)?;
    let mut raw = null_mut();
    // SAFETY: RUN and name are NUL-terminated and raw is valid output storage.
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_QUERY_VALUE, &mut raw) };
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    checked(status)?;
    let key = Key(raw);
    let mut bytes = Vec::new();
    loop {
        let mut size = bytes.len() as u32;
        let mut kind = 0;
        let buffer = if bytes.is_empty() {
            null_mut()
        } else {
            bytes.as_mut_ptr()
        };
        // SAFETY: the handle is live and buffer is either null for a size query or size bytes long.
        let status =
            unsafe { RegQueryValueExW(key.0, name.as_ptr(), null(), &mut kind, buffer, &mut size) };
        match status {
            ERROR_FILE_NOT_FOUND => return Ok(None),
            ERROR_MORE_DATA => bytes.resize(size as usize, 0),
            ERROR_SUCCESS if size as usize > bytes.len() => bytes.resize(size as usize, 0),
            ERROR_SUCCESS => {
                bytes.truncate(size as usize);
                return Ok(Some(Entry { kind, bytes }));
            }
            error => return Err(io::Error::from_raw_os_error(error as i32).into()),
        }
    }
}

pub(super) fn write(startup: &OsAutoStart, entry: Option<&Entry>) -> Result<(), PlatformError> {
    let name = value_name(startup)?;
    let mut raw = null_mut();
    // SAFETY: RUN is NUL-terminated and raw is valid output storage.
    let status = unsafe {
        if entry.is_some() {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN,
                0,
                null(),
                0,
                KEY_SET_VALUE,
                null(),
                &mut raw,
                null_mut(),
            )
        } else {
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN, 0, KEY_SET_VALUE, &mut raw)
        }
    };
    if entry.is_none() && status == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    checked(status)?;
    let key = Key(raw);
    // SAFETY: key and name remain live. If present, the data buffer is bytes.len() bytes long.
    let status = unsafe {
        if let Some(entry) = entry {
            RegSetValueExW(
                key.0,
                name.as_ptr(),
                0,
                entry.kind,
                entry.bytes.as_ptr(),
                entry.bytes.len() as u32,
            )
        } else {
            let status = RegDeleteValueW(key.0, name.as_ptr());
            if status == ERROR_FILE_NOT_FOUND {
                ERROR_SUCCESS
            } else {
                status
            }
        }
    };
    checked(status)
}

pub(super) fn set(startup: &OsAutoStart, enabled: bool) -> Result<(), PlatformError> {
    if !enabled {
        return write(startup, None);
    }
    let executable = startup.executable()?;
    let command = [b'"' as u16]
        .into_iter()
        .chain(executable.as_os_str().encode_wide())
        .chain([b'"' as u16, 0])
        .flat_map(u16::to_le_bytes)
        .collect();
    write(
        startup,
        Some(&Entry {
            kind: REG_SZ,
            bytes: command,
        }),
    )
}

fn checked(status: u32) -> Result<(), PlatformError> {
    if status == ERROR_SUCCESS {
        return Ok(());
    }
    Err(io::Error::from_raw_os_error(status as i32).into())
}

#[cfg(test)]
pub(super) struct TestEntry(OsAutoStart);

#[cfg(test)]
impl TestEntry {
    pub(super) fn new(directory: &tempfile::TempDir) -> Self {
        Self(OsAutoStart::new(
            &format!(
                "BabelSnap-Test-{}-{}",
                std::process::id(),
                directory.path().file_name().unwrap().to_string_lossy()
            ),
            directory.path().join("BabelSnap Test.exe"),
            false,
        ))
    }
}

#[cfg(test)]
impl std::ops::Deref for TestEntry {
    type Target = OsAutoStart;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestEntry {
    fn drop(&mut self) {
        let _ = set(&self.0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AutoStart;

    #[test]
    fn registry_roundtrip_quotes_the_executable_and_restores_previous_value() {
        let directory = tempfile::tempdir().unwrap();
        let startup = TestEntry::new(&directory);
        assert!(!startup.is_enabled().unwrap());
        startup.set_enabled(true).unwrap();
        let entry = read(&startup).unwrap().unwrap();
        let expected: Vec<_> = format!("\"{}\"\0", startup.executable.display())
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(entry.kind, REG_SZ);
        assert_eq!(entry.bytes, expected);
        assert!(
            startup
                .persist_enabled(false, || {
                    assert!(!startup.is_enabled().unwrap());
                    Err(PlatformError::Unavailable("save failed"))
                })
                .is_err()
        );
        assert_eq!(read(&startup).unwrap().unwrap().bytes, expected);
        startup.set_enabled(false).unwrap();
        assert!(!startup.is_enabled().unwrap());
    }
}
