use std::{io, path::Path, sync::Arc, thread, time::Duration};

use sha2::{Digest, Sha256};

use crate::PlatformError;

#[cfg(unix)]
#[path = "single_instance/unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "single_instance/windows.rs"]
mod imp;

const WAKE: &[u8; 5] = b"WAKE\n";
const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);
const READ_TIMEOUT: Duration = Duration::from_millis(200);

pub enum SingleInstanceOutcome {
    Primary(SingleInstanceGuard),
    SecondaryNotified,
}

pub struct SingleInstanceGuard {
    endpoint: imp::Endpoint,
    listener: Option<thread::JoinHandle<()>>,
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        self.endpoint.stop();
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

pub fn acquire_single_instance(
    data_root: &Path,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) -> Result<SingleInstanceOutcome, PlatformError> {
    std::fs::create_dir_all(data_root)?;
    Ok(imp::acquire(&data_root.canonicalize()?, on_wake)?)
}

fn scope(root: &Path) -> String {
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn timeout_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "BabelSnap instance did not accept a wake request",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_root_wakes_primary_other_roots_are_independent_and_drop_releases_scope() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let (woke, receipt) = std::sync::mpsc::channel();
        let wake = Arc::new(move || woke.send(()).unwrap());
        let SingleInstanceOutcome::Primary(primary) =
            acquire_single_instance(root.path(), wake.clone()).unwrap()
        else {
            panic!("fresh directory should acquire the primary instance");
        };
        assert!(matches!(
            acquire_single_instance(&root.path().join("."), Arc::new(|| {})).unwrap(),
            SingleInstanceOutcome::SecondaryNotified
        ));
        receipt.recv_timeout(Duration::from_millis(999)).unwrap();
        assert!(matches!(
            acquire_single_instance(other.path(), Arc::new(|| {})).unwrap(),
            SingleInstanceOutcome::Primary(_)
        ));
        drop(primary);
        assert!(matches!(
            acquire_single_instance(root.path(), wake).unwrap(),
            SingleInstanceOutcome::Primary(_)
        ));
    }
}
