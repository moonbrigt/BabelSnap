//! Shared Windows Save As picker. All borrowed buffers outlive the modal call.
use std::{
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{Foundation::HWND, UI::Controls::Dialogs::*};

pub(crate) fn choose(
    owner: HWND,
    directory: &Path,
    name: &str,
    filter: &str,
    extension: &str,
) -> Result<Option<PathBuf>, u32> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let directory: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
    let mut path = vec![0u16; 32768];
    let name = wide(name);
    path[..name.len()].copy_from_slice(&name);
    let filter = wide(filter);
    let extension = wide(extension);
    let mut dialog = OPENFILENAMEW {
        hwndOwner: owner,
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as _,
        lpstrFilter: filter.as_ptr(),
        lpstrDefExt: extension.as_ptr(),
        lpstrInitialDir: directory.as_ptr(),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return match unsafe { CommDlgExtendedError() } {
            0 => Ok(None),
            code => Err(code),
        };
    }
    let len = path.iter().position(|&v| v == 0).unwrap_or(path.len());
    Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(
        &path[..len],
    ))))
}
