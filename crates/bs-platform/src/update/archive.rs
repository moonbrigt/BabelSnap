use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

use bs_core::update::MAX_UPDATE_BYTES;
use sha2::{Digest, Sha256};
use zip::ZipArchive;

use super::ApplyError;

const MAX_ENTRIES: usize = 128;
const EXPANDED_LIMIT: u64 = MAX_UPDATE_BYTES * 2;

pub(super) fn extract(
    package: File,
    stage: &Path,
    executable_name: &str,
) -> Result<String, ApplyError> {
    let mut zip = ZipArchive::new(package).map_err(|_| ApplyError::InvalidArchive)?;
    let files = layout(&mut zip, executable_name)?;
    fs::create_dir(stage).map_err(|_| ApplyError::Staging)?;
    let mut manifest = String::new();
    let mut buffer = [0; 16 * 1024];
    for (index, name, size) in files {
        let mut entry = zip
            .by_index(index)
            .map_err(|_| ApplyError::InvalidArchive)?
            .take(size + 1);
        let mut destination =
            File::create_new(stage.join(&name)).map_err(|_| ApplyError::Staging)?;
        let mut digest = Sha256::new();
        let mut written = 0;
        loop {
            let count = entry
                .read(&mut buffer)
                .map_err(|_| ApplyError::InvalidArchive)?;
            if count == 0 {
                break;
            }
            destination
                .write_all(&buffer[..count])
                .map_err(|_| ApplyError::Staging)?;
            digest.update(&buffer[..count]);
            written += count as u64;
        }
        if written != size {
            return Err(ApplyError::InvalidArchive);
        }
        manifest.push_str(&format!("{:x} {name}\n", digest.finalize()));
    }
    Ok(manifest)
}

// The Windows release contains flat files at the root. Also accept one common wrapper folder.
fn layout(
    zip: &mut ZipArchive<File>,
    executable_name: &str,
) -> Result<Vec<(usize, String, u64)>, ApplyError> {
    let invalid = ApplyError::InvalidArchive;
    if zip.len() > MAX_ENTRIES || !safe_name(executable_name) {
        return Err(invalid);
    }
    let mut found_executable = false;
    let mut names = HashSet::new();
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut wrapper: Option<String> = None;
    let mut dir: Option<String> = None;
    for index in 0..zip.len() {
        let entry = zip
            .by_index(index)
            .map_err(|_| ApplyError::InvalidArchive)?;
        let path = entry
            .name()
            .map_err(|_| ApplyError::InvalidArchive)?
            .replace('\\', "/");
        let directory = path.ends_with('/');
        let file_type = entry.unix_mode().unwrap_or_default() & 0o170000;
        if file_type != 0 && file_type != if directory { 0o040000 } else { 0o100000 } {
            return Err(ApplyError::InvalidArchive);
        }
        let path = path.strip_suffix('/').unwrap_or(&path);
        let (prefix, name) = path.split_once('/').unwrap_or(("", path));
        if !safe_name(name) || (!prefix.is_empty() && !safe_name(prefix)) || path.starts_with('/') {
            return Err(ApplyError::InvalidArchive);
        }
        if directory {
            if !prefix.is_empty() || dir.replace(name.to_ascii_lowercase()).is_some() {
                return Err(ApplyError::InvalidArchive);
            }
            continue;
        }
        let prefix = prefix.to_ascii_lowercase();
        if wrapper.get_or_insert_with(|| prefix.clone()) != &prefix {
            return Err(ApplyError::InvalidArchive);
        }
        let name = if name.eq_ignore_ascii_case("BabelSnap.exe")
            || name.eq_ignore_ascii_case(executable_name)
        {
            found_executable = true;
            executable_name
        } else {
            name
        };
        total = total
            .checked_add(entry.size())
            .ok_or(ApplyError::InvalidArchive)?;
        if total > EXPANDED_LIMIT || !names.insert(name.to_ascii_lowercase()) {
            return Err(ApplyError::InvalidArchive);
        }
        files.push((index, name.to_owned(), entry.size()));
    }
    if !found_executable || dir.is_some_and(|dir| Some(dir) != wrapper) {
        return Err(ApplyError::InvalidArchive);
    }
    Ok(files)
}

fn safe_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 120
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-+".contains(&b))
    {
        return false;
    }
    let device = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        && !(device.len() == 4
            && (device.starts_with("COM") || device.starts_with("LPT"))
            && device.as_bytes()[3].is_ascii_digit())
}
