use crate::PlatformError;
use std::{
    io,
    os::{fd::AsRawFd, unix::net::UnixStream},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::RustConnection,
};

pub(super) type Result<T> = std::result::Result<T, PlatformError>;
pub(super) const X_ERROR: PlatformError = PlatformError::Unavailable("X11 桌面连接或请求失败");
pub(super) fn xerr<E>(_: E) -> PlatformError {
    X_ERROR
}

pub(super) struct Desktop {
    pub conn: RustConnection,
    screen: usize,
}
impl Desktop {
    pub fn connect() -> Result<Self> {
        let (conn, screen) = RustConnection::connect(None).map_err(xerr)?;
        Ok(Self { conn, screen })
    }
    pub fn screen(&self) -> &Screen {
        &self.conn.setup().roots[self.screen]
    }
    pub fn root(&self) -> Window {
        self.screen().root
    }
    pub fn atom(&self, name: &str) -> Result<Atom> {
        Ok(self
            .conn
            .intern_atom(false, name.as_bytes())
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .atom)
    }
    pub fn pointer(&self) -> Result<QueryPointerReply> {
        self.conn
            .query_pointer(self.root())
            .map_err(xerr)?
            .reply()
            .map_err(xerr)
    }
    pub fn receiver(&self) -> Result<Window> {
        let window = self.conn.generate_id().map_err(xerr)?;
        self.conn
            .create_window(
                0,
                window,
                self.root(),
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        Ok(window)
    }
    pub fn bounds(&self) -> Result<bs_core::IntRect> {
        let geom = self
            .conn
            .get_geometry(self.root())
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        Ok(bs_core::IntRect::new(
            0,
            0,
            geom.width.into(),
            geom.height.into(),
        ))
    }
    /// Wait for X11 or a worker shutdown, including events already buffered by x11rb.
    pub fn next(
        &self,
        wake: Option<&UnixStream>,
        deadline: Option<Instant>,
    ) -> Result<Option<Event>> {
        loop {
            if deadline.is_some_and(|end| Instant::now() >= end) {
                return Ok(None);
            }
            let event = self.conn.poll_for_event().map_err(xerr)?;
            let mut fds = [
                libc::pollfd {
                    fd: self.conn.stream().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake.map_or(-1, AsRawFd::as_raw_fd),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let timeout = match (event.is_some(), deadline) {
                (true, _) => 0,
                (_, Some(end)) => {
                    let left = end.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok(None);
                    }
                    left.as_millis().max(1).min(i32::MAX as u128) as i32
                }
                _ => -1,
            };
            // poll borrows only the two descriptors for the duration of this call.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(X_ERROR);
            }
            if fds[1].revents != 0 {
                return Ok(None);
            }
            if event.is_some() || n == 0 {
                return Ok(event);
            }
            if fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err(X_ERROR);
            }
        }
    }
}

/// Each worker owns a dedicated X connection. Disconnect releases its grabs, windows and event masks.
pub(crate) struct Worker {
    wake: UnixStream,
    thread: Option<thread::JoinHandle<()>>,
}
impl Worker {
    pub(super) fn start(
        name: &str,
        desktop: Desktop,
        mut dispatch: impl FnMut(&Desktop, Event) + Send + 'static,
        release: impl FnOnce(&Desktop) + Send + 'static,
    ) -> Result<Self> {
        desktop.conn.flush().map_err(xerr)?;
        let (wake, reader) = UnixStream::pair()?;
        let thread = thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(Some(event)) = desktop.next(Some(&reader), None) {
                dispatch(&desktop, event);
            }
            release(&desktop);
        })?;
        Ok(Self {
            wake,
            thread: Some(thread),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.wake.shutdown(std::net::Shutdown::Both);
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

pub(super) const SELECTION_TIMEOUT: Duration = Duration::from_millis(800);
