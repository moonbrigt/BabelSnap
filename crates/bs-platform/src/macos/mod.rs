mod capture;
pub(crate) mod hotkey;
mod objc;
mod ocr;
pub(crate) mod selection;
mod tray;
pub use capture::cursor_position;
pub(crate) use tray::start_tray;
#[derive(Debug, Default)]
pub struct PlatformBundle;

pub fn current_process_rss_bytes() -> Option<u64> {
    process_rss_bytes(std::process::id())
}

pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    let output = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    crate::macos_common::rss(&output.stdout)
}
use security_framework::passwords::get_generic_password;
use zeroize::Zeroizing;

use crate::{
    PlatformError,
    blob::{VaultKey, random_key, read_key},
};

pub(crate) fn vault_key(scope: &str, create: bool) -> Result<VaultKey, PlatformError> {
    const SERVICE: &str = "BabelSnap/model-credentials/v2";
    const ITEM_NOT_FOUND: i32 = -25300;
    const UNAVAILABLE: PlatformError = PlatformError::Unavailable("macOS Keychain 不可用");

    match get_generic_password(SERVICE, scope) {
        Ok(bytes) => read_key(Zeroizing::new(bytes)),
        Err(error) if error.code() == ITEM_NOT_FOUND && create => {
            let key = random_key()?;
            match add_key(SERVICE, scope, key.as_ref()) {
                0 => Ok(key),
                // Another writer won first creation. Read its key; replacing it
                // would make all existing encrypted credentials unreadable.
                -25299 => read_key(Zeroizing::new(
                    get_generic_password(SERVICE, scope).map_err(|_| UNAVAILABLE)?,
                )),
                _ => Err(UNAVAILABLE),
            }
        }
        Err(error) if error.code() == ITEM_NOT_FOUND => Err(PlatformError::SecretProtectionFailed),
        Err(_) => Err(UNAVAILABLE),
    }
}

fn add_key(service: &str, account: &str, key: &[u8]) -> i32 {
    use objc::*;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecClass: Id;
        static kSecClassGenericPassword: Id;
        static kSecAttrService: Id;
        static kSecAttrAccount: Id;
        static kSecValueData: Id;
        fn SecItemAdd(query: Id, result: *mut Id) -> i32;
    }
    let _pool = Pool::new();
    unsafe {
        let query = msg!(class(c"NSMutableDictionary"), c"dictionary"; Id);
        for (attribute, value) in [
            (kSecClass, kSecClassGenericPassword),
            (kSecAttrService, string(service)),
            (kSecAttrAccount, string(account)),
            (kSecValueData, data(key)),
        ] {
            if value.is_null() {
                return -50;
            }
            msg!(query, c"setObject:forKey:", value => Id, attribute => Id; ());
        }
        SecItemAdd(query, std::ptr::null_mut())
    }
}
