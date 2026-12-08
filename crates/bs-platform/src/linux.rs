mod capture;
pub(crate) mod hotkey;
mod portal;
pub(crate) mod selection;
mod x11;
pub use capture::cursor_position;
use std::collections::HashMap;
use std::ffi::{c_int, c_long};

use secret_service::{EncryptionType, blocking::SecretService};
use zeroize::Zeroizing;

use crate::{
    PlatformError,
    blob::{VaultKey, random_key, read_key},
};

#[path = "linux/tray.rs"]
mod tray;
pub(crate) use tray::start_tray;

#[derive(Debug, Default)]
pub struct PlatformBundle;

// Linux libc's _SC_PAGESIZE selector.
const SC_PAGESIZE: c_int = 30;

unsafe extern "C" {
    fn sysconf(name: c_int) -> c_long;
}

pub fn current_process_rss_bytes() -> Option<u64> {
    process_rss_bytes(std::process::id())
}

pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let resident_pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    // sysconf takes a selector with no pointer arguments. A negative result is an error.
    let page_size = u64::try_from(unsafe { sysconf(SC_PAGESIZE) }).ok()?;
    resident_pages.checked_mul(page_size)
}

pub(crate) fn vault_key(scope: &str, create: bool) -> Result<VaultKey, PlatformError> {
    fn unavailable(_: secret_service::Error) -> PlatformError {
        PlatformError::Unavailable("Linux Secret Service 不可用，请启动系统密钥环服务")
    }

    let service = SecretService::connect(EncryptionType::Dh).map_err(unavailable)?;
    let attributes = HashMap::from([
        ("application", "BabelSnap"),
        ("purpose", "model-credentials-v2"),
        ("data-root", scope),
    ]);
    let items = service
        .search_items(attributes.clone())
        .map_err(unavailable)?;
    let mut items = items.unlocked.into_iter().chain(items.locked);
    match (items.next(), items.next()) {
        (Some(item), None) => {
            item.ensure_unlocked().map_err(unavailable)?;
            read_key(Zeroizing::new(item.get_secret().map_err(unavailable)?))
        }
        (None, None) if create => {
            let collection = match service.get_default_collection() {
                Err(secret_service::Error::NoResult) => {
                    match service.get_collection_by_alias("babelsnap-v2") {
                        Err(secret_service::Error::NoResult) => {
                            service.create_collection("BabelSnap", "babelsnap-v2")
                        }
                        result => result,
                    }
                }
                result => result,
            }
            .map_err(unavailable)?;
            collection.ensure_unlocked().map_err(unavailable)?;
            let key = random_key()?;
            collection
                .create_item(
                    "BabelSnap model credentials",
                    attributes,
                    key.as_ref(),
                    false,
                    "application/octet-stream",
                )
                .map_err(unavailable)?;
            Ok(key)
        }
        _ => Err(PlatformError::SecretProtectionFailed),
    }
}
