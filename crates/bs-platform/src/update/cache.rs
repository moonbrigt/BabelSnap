use std::{
    fs::{self, File, OpenOptions},
    io,
    os::windows::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    process::Child,
    time::Duration,
};

use bs_core::update::valid_update_tag;
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_PARAMETER, ERROR_SHARING_VIOLATION, FILETIME, WAIT_OBJECT_0},
    Storage::FileSystem::SYNCHRONIZE,
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
    },
};

use super::{plain_metadata, private_dir};

const LEASE: &str = ".babelsnap-update";
const HANDOFF: &str = "handoff";
const INCOMPLETE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

pub struct UpdateCache {
    path: PathBuf,
    _directory: File,
}

impl UpdateCache {
    pub fn user() -> io::Result<Self> {
        Self::in_profile(&private_dir::local_profile()?)
    }

    fn in_profile(profile: &Path) -> io::Result<Self> {
        let path = profile.join("BabelSnap-updates");
        let directory = private_dir::open(&path)?;
        Ok(Self {
            path,
            _directory: directory,
        })
    }

    #[cfg(test)]
    pub(super) fn for_test(parent: &Path) -> io::Result<Self> {
        Self::in_profile(parent)
    }

    pub fn new_attempt(self, tag: &str) -> io::Result<UpdateAttempt> {
        if !valid_update_tag(tag) {
            return Err(io::Error::other("invalid update tag"));
        }
        self.cleanup();
        let path = loop {
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(io::Error::other)?;
            let path = self
                .path
                .join(format!("{tag}-{:032x}", u128::from_ne_bytes(random)));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        let mut attempt = UpdateAttempt {
            cache: self,
            path,
            tag: tag.into(),
            lease: None,
            handed_off: false,
        };
        attempt.lease = Some(lease(&attempt.path, true)?);
        Ok(attempt)
    }

    pub fn cleanup_after_startup(self) {
        if self.cleanup() {
            let _ = std::thread::Builder::new().spawn(move || {
                std::thread::sleep(Duration::from_secs(12));
                self.cleanup();
            });
        }
    }

    fn cleanup(&self) -> bool {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return false;
        };
        let mut skipped_active = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_name().to_str().is_some_and(is_attempt)
                || !plain_metadata(&path).is_ok_and(|meta| meta.is_dir())
            {
                continue;
            }
            match lease(&path, false) {
                Ok(lock) if !handoff_active(&path) => {
                    drop(lock);
                    let _ = fs::remove_dir_all(path);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound && is_old(&path) => {
                    let _ = fs::remove_dir_all(path);
                }
                Ok(_) => skipped_active = true,
                Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {
                    skipped_active = true;
                }
                _ => {}
            }
        }
        skipped_active
    }

    pub fn take_rollback_notice(&self, data_root: &Path) -> bool {
        // The marker has no payload. Only one startup can remove and display it.
        fs::remove_file(self.rollback_notice(data_root)).is_ok()
    }

    pub(super) fn rollback_notice(&self, data_root: &Path) -> PathBuf {
        let mut hash = Sha256::new();
        for unit in data_root.as_os_str().encode_wide() {
            hash.update(unit.to_le_bytes());
        }
        self.path.join(format!("rollback-{:x}", hash.finalize()))
    }

    #[cfg(test)]
    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

pub struct UpdateAttempt {
    cache: UpdateCache,
    path: PathBuf,
    tag: String,
    lease: Option<File>,
    handed_off: bool,
}

impl UpdateAttempt {
    pub fn directory(&self) -> &Path {
        &self.path
    }

    pub fn package(&self, kind: bs_core::update::InstallKind) -> PathBuf {
        self.path.join(kind.asset_name(&self.tag))
    }

    pub(super) fn rollback_notice(&self, data_root: &Path) -> PathBuf {
        self.cache.rollback_notice(data_root)
    }

    pub(super) fn begin_handoff(&self) -> io::Result<()> {
        // A crash between spawn and recording its PID must leave the helper's files intact.
        drop(File::create_new(self.path.join(HANDOFF))?);
        Ok(())
    }

    pub(super) fn handed_off(&mut self, child: Child) {
        self.handed_off = true;
        if let Ok(created) = creation_time(child.as_raw_handle()) {
            let _ = fs::write(self.path.join(HANDOFF), format!("{} {created}", child.id()));
        }
    }
}

impl Drop for UpdateAttempt {
    fn drop(&mut self) {
        drop(self.lease.take());
        if !self.handed_off {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn lease(path: &Path, create: bool) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .create_new(create)
        .open(path.join(LEASE))
}

fn is_attempt(name: &str) -> bool {
    name.rsplit_once('-').is_some_and(|(tag, nonce)| {
        valid_update_tag(tag) && nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

fn is_old(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age >= INCOMPLETE_AGE)
}

fn handoff_active(path: &Path) -> bool {
    let marker = path.join(HANDOFF);
    let text = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let identity = text
        .split_once(' ')
        .and_then(|(pid, created)| Some((pid.parse::<u32>().ok()?, created.parse::<u64>().ok()?)));
    let Some((pid, created)) = identity else {
        return !is_old(&marker);
    };
    let process = unsafe { OpenProcess(SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER as i32);
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    (unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }) != WAIT_OBJECT_0
        && creation_time(process.as_raw_handle()).map_or(true, |time| time == created)
}

fn creation_time(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<u64> {
    let (mut created, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    if unsafe { GetProcessTimes(process, &mut created, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}
