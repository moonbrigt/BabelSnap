use std::{
    ffi::{OsStr, OsString, c_void},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{ERROR_ALREADY_EXISTS, LocalFree},
    Security::{
        ACE_HEADER, ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation,
        OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CreateDirectoryW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetVolumePathNameW, READ_CONTROL,
    },
    System::{
        Com::CoTaskMemFree,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
};

use super::plain_metadata;

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

pub(super) fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut text: Vec<_> = value.encode_wide().collect();
    if text.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL"));
    }
    text.push(0);
    Ok(text)
}

/// Resolve the OS profile location independently of CLI data paths and environment overrides.
pub(super) fn local_profile() -> io::Result<PathBuf> {
    let mut raw = null_mut();
    let result = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut raw) };
    if result < 0 {
        unsafe { CoTaskMemFree(raw.cast()) };
        return Err(io::Error::from_raw_os_error(result));
    }
    let profile = PathBuf::from(unsafe { os_string(raw) });
    unsafe { CoTaskMemFree(raw.cast()) };
    for ancestor in profile.ancestors() {
        if !plain_metadata(ancestor)?.is_dir() {
            return Err(io::Error::other("invalid local profile path"));
        }
    }
    let mut volume = vec![0; 32768];
    let path = wide(profile.as_os_str())?;
    // WinBase.h DRIVE_FIXED. Require a local volume, even for a relocated user profile.
    if unsafe { GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) } == 0
        || unsafe { GetDriveTypeW(volume.as_ptr()) } != 3
    {
        return Err(io::Error::other(
            "update cache requires a fixed local volume",
        ));
    }
    Ok(profile)
}

// The pointer must refer to a readable, NUL-terminated Win32 string.
unsafe fn os_string(raw: *const u16) -> OsString {
    let mut len = 0;
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    OsString::from_wide(unsafe { std::slice::from_raw_parts(raw, len) })
}

fn user_sid() -> io::Result<OsString> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // Aligned storage for TOKEN_USER and the inline SID (at most SECURITY_MAX_SID_SIZE bytes).
    let mut storage = [0usize; 32];
    let mut used = 0;
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            std::mem::size_of_val(&storage) as u32,
            &mut used,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    let mut sid = null_mut();
    if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _sid = LocalAllocation(sid.cast());
    Ok(unsafe { os_string(sid) })
}

fn descriptor(sddl: &OsStr) -> io::Result<LocalAllocation> {
    let sddl = wide(sddl)?;
    let mut result = null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut result,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(LocalAllocation(result))
}

pub(super) fn open(path: &Path) -> io::Result<File> {
    let sid = user_sid()?;
    let security = descriptor(OsStr::new(&format!(
        "O:{sid}D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        sid = sid.to_string_lossy(),
    )))?;
    let name = wide(path.as_os_str())?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: security.0,
        bInheritHandle: 0,
    };
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } == 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) {
            return Err(error);
        }
    }

    // Pin the directory and inspect its ACL on this handle. A pre-existing foreign-owned,
    // inherited, or reparse directory must never be used even if it has the expected name.
    let directory = OpenOptions::new()
        .access_mode(READ_CONTROL | windows_sys::Win32::Storage::FileSystem::FILE_LIST_DIRECTORY)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    use std::os::windows::fs::MetadataExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let meta = directory.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("invalid update cache directory"));
    }
    verify_acl(&directory, &security)?;
    Ok(directory)
}

fn verify_acl(directory: &File, expected: &LocalAllocation) -> io::Result<()> {
    let mut owner = null_mut();
    let mut acl = null_mut();
    let mut security = null_mut();
    let error = unsafe {
        GetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut security,
        )
    };
    if error != 0 {
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    let actual = LocalAllocation(security);
    let mut expected_owner = null_mut();
    let mut expected_acl = null_mut();
    let (mut control, mut revision, mut present, mut defaulted) = (0, 0, 0, 0);
    // The descriptors and ACE pointers stay valid until both LocalAllocations are dropped.
    let matches = unsafe {
        GetSecurityDescriptorOwner(expected.0, &mut expected_owner, &mut defaulted) != 0
            && !owner.is_null()
            && EqualSid(owner, expected_owner) != 0
            && GetSecurityDescriptorControl(actual.0, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0
            && GetSecurityDescriptorDacl(
                expected.0,
                &mut present,
                &mut expected_acl,
                &mut defaulted,
            ) != 0
            && identical_aces(acl, expected_acl)
    };
    if !matches {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe update cache ACL",
        ));
    }
    Ok(())
}

unsafe fn identical_aces(actual: *const ACL, expected: *const ACL) -> bool {
    if actual.is_null()
        || expected.is_null()
        || unsafe { (*actual).AceCount != (*expected).AceCount }
    {
        return false;
    }
    (0..u32::from(unsafe { (*expected).AceCount })).all(|index| {
        let (mut a, mut e) = (null_mut(), null_mut());
        unsafe {
            GetAce(actual, index, &mut a) != 0
                && GetAce(expected, index, &mut e) != 0
                && ace_bytes(a) == ace_bytes(e)
        }
    })
}

unsafe fn ace_bytes<'a>(ace: *const c_void) -> &'a [u8] {
    let size = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize };
    unsafe { std::slice::from_raw_parts(ace.cast(), usize::from(size)) }
}

#[cfg(test)]
pub(super) fn set_test_dacl(path: &Path, sddl: &str) {
    use windows_sys::Win32::Security::{PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW};
    let name = wide(path.as_os_str()).unwrap();
    let security = descriptor(OsStr::new(sddl)).unwrap();
    assert_ne!(
        unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                security.0,
            )
        },
        0,
        "{}",
        io::Error::last_os_error(),
    );
}
