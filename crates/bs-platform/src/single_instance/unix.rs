use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::Shutdown,
    os::fd::AsRawFd,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt},
        net::{SocketAddr, UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use super::{
    ACQUIRE_TIMEOUT, READ_TIMEOUT, SingleInstanceGuard, SingleInstanceOutcome, WAKE, scope,
    timeout_error,
};

pub(super) struct Endpoint {
    stop: UnixStream,
    socket: PathBuf,
    // Keep the lock inode in place across launches. The kernel releases the lock on exit.
    _lock: File,
}

impl Endpoint {
    pub(super) fn stop(&self) {
        let _ = self.stop.shutdown(Shutdown::Both);
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

pub(super) fn acquire(
    root: &Path,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<SingleInstanceOutcome> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(root.join(".instance.lock"))?;
    let local = root.join(".instance.sock");
    let mut socket = if SocketAddr::from_pathname(&local).is_ok() {
        local.clone()
    } else {
        fallback_socket(root)?
    };
    let deadline = Instant::now() + ACQUIRE_TIMEOUT;
    loop {
        match lock.try_lock() {
            Ok(()) => {
                if notify(&socket)? {
                    return Ok(SingleInstanceOutcome::SecondaryNotified);
                }
                match bind(&socket) {
                    Ok(listener) => return listen(listener, lock, socket, on_wake),
                    Err(error) if socket == local && error.kind() == io::ErrorKind::Unsupported => {
                        // DrvFS and other filesystems may support locks but lack Unix socket nodes.
                        socket = fallback_socket(root)?;
                        if notify(&socket)? {
                            return Ok(SingleInstanceOutcome::SecondaryNotified);
                        }
                        return listen(bind(&socket)?, lock, socket, on_wake);
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(TryLockError::WouldBlock) => {
                if notify(&socket)? {
                    return Ok(SingleInstanceOutcome::SecondaryNotified);
                }
                if socket == local && notify(&fallback_socket(root)?)? {
                    return Ok(SingleInstanceOutcome::SecondaryNotified);
                }
            }
            Err(TryLockError::Error(error)) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(timeout_error());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn fallback_socket(root: &Path) -> io::Result<PathBuf> {
    // SAFETY: geteuid has no arguments or preconditions.
    let uid = unsafe { libc::geteuid() };
    let directory = PathBuf::from(format!("/tmp/babelsnap-v2-{uid}"));
    match DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = directory.symlink_metadata()?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "instance socket directory is not private",
        ));
    }
    Ok(directory.join(format!("{}.sock", scope(root))))
}

fn notify(socket: &Path) -> io::Result<bool> {
    match UnixStream::connect(socket) {
        Ok(mut stream) => {
            stream.set_write_timeout(Some(READ_TIMEOUT))?;
            stream.write_all(WAKE)?;
            Ok(true)
        }
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn bind(socket: &Path) -> io::Result<UnixListener> {
    // The data-root lock serializes stale socket removal and all binds.
    match socket.symlink_metadata() {
        Ok(metadata) if metadata.file_type().is_socket() => fs::remove_file(socket)?,
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "instance path is not a Unix socket",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    UnixListener::bind(socket)
}

fn listen(
    listener: UnixListener,
    lock: File,
    socket: PathBuf,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<SingleInstanceOutcome> {
    let (stop, stopping) = UnixStream::pair().inspect_err(|_| {
        let _ = fs::remove_file(&socket);
    })?;
    let endpoint = Endpoint {
        stop,
        socket,
        _lock: lock,
    };
    listener.set_nonblocking(true)?;
    let listener = thread::Builder::new()
        .name("babelsnap-instance".into())
        .spawn(move || {
            let mut sockets = [
                libc::pollfd {
                    fd: stopping.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: listener.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            loop {
                // SAFETY: the descriptors are live for the loop and both entries are writable.
                if unsafe { libc::poll(sockets.as_mut_ptr(), sockets.len() as libc::nfds_t, -1) }
                    < 0
                {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if sockets[0].revents != 0 || sockets[1].revents & libc::POLLIN == 0 {
                    break;
                }
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let mut message = [0; WAKE.len()];
                if stream.set_read_timeout(Some(READ_TIMEOUT)).is_ok()
                    && stream.read_exact(&mut message).is_ok()
                    && &message == WAKE
                {
                    on_wake();
                }
            }
        })?;
    Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
        endpoint,
        listener: Some(listener),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_a_stale_socket_but_preserves_other_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(".instance.sock");
        fs::write(&path, b"keep me").unwrap();
        assert!(acquire(root.path(), Arc::new(|| {})).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep me");
        fs::remove_file(&path).unwrap();
        drop(UnixListener::bind(&path).unwrap());
        let result = acquire(root.path(), Arc::new(|| {})).unwrap();
        assert!(matches!(result, SingleInstanceOutcome::Primary(_)));
        drop(result);
        assert!(!path.exists());
    }
}
