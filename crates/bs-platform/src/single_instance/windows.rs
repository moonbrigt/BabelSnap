use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING,
        ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
        SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WriteFile,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerProcessId,
            PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE,
        },
        Threading::{
            CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects,
            WaitForSingleObject,
        },
    },
    UI::WindowsAndMessaging::AllowSetForegroundWindow,
};

use super::{
    ACQUIRE_TIMEOUT, READ_TIMEOUT, SingleInstanceGuard, SingleInstanceOutcome, WAKE, scope,
    timeout_error,
};

const ACK: [u8; 1] = [1];

pub(super) struct Endpoint {
    stop: Arc<OwnedHandle>,
}

impl Endpoint {
    pub(super) fn stop(&self) {
        // SAFETY: stop owns a live manual-reset event.
        unsafe { SetEvent(self.stop.as_raw_handle()) };
    }
}

pub(super) fn acquire(
    root: &Path,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<SingleInstanceOutcome> {
    let name = format!(r"\\.\pipe\BabelSnap-v2-{}", scope(root));
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let deadline = Instant::now() + ACQUIRE_TIMEOUT;
    loop {
        // SAFETY: wide is NUL-terminated. The first-instance flag keeps ownership atomic.
        let pipe = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                512,
                512,
                0,
                null(),
            )
        };
        if pipe != INVALID_HANDLE_VALUE {
            // SAFETY: CreateNamedPipeW returned an owned handle.
            return listen(unsafe { OwnedHandle::from_raw_handle(pipe) }, on_wake);
        }
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_ACCESS_DENIED | ERROR_PIPE_BUSY)
        ) {
            return Err(error);
        }

        match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .security_qos_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(client) => {
                allow_primary_foreground(&client);
                match notify(&client, deadline) {
                    Ok(()) => return Ok(SingleInstanceOutcome::SecondaryNotified),
                    Err(error)
                        if matches!(
                            error.raw_os_error().map(|code| code as u32),
                            Some(ERROR_PIPE_NOT_CONNECTED | ERROR_BROKEN_PIPE | ERROR_NO_DATA)
                        ) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_PIPE_BUSY | ERROR_FILE_NOT_FOUND)
                ) => {}
            Err(error) => return Err(error),
        }
        if Instant::now() >= deadline {
            return Err(timeout_error());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn notify(client: &File, deadline: Instant) -> io::Result<()> {
    let stop = event()?;
    let completed = event()?;
    let stop = stop.as_raw_handle();
    let completed = completed.as_raw_handle();
    let pipe = client.as_raw_handle();
    let remaining = || {
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis() as u32
    };
    let mut reply = [0];
    // SAFETY: all handles and the two buffers live across each completed or drained operation.
    unsafe {
        let written = pipe_io(pipe, stop, completed, remaining(), |overlap, count| {
            WriteFile(pipe, WAKE.as_ptr(), WAKE.len() as u32, count, overlap)
        })?;
        if written != WAKE.len() as u32 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        let read = pipe_io(pipe, stop, completed, remaining(), |overlap, count| {
            ReadFile(pipe, reply.as_mut_ptr(), 1, count, overlap)
        })?;
        if read != 1 || reply != ACK {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

fn allow_primary_foreground(client: &File) {
    let mut pid = 0;
    // SAFETY: client owns an open pipe handle and pid is valid output storage.
    unsafe {
        if GetNamedPipeServerProcessId(client.as_raw_handle(), &mut pid) != 0 && pid != 0 {
            AllowSetForegroundWindow(pid);
        }
    }
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: an unnamed manual-reset event requires no borrowed input.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateEventW returned an owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}

fn listen(
    pipe: OwnedHandle,
    on_wake: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<SingleInstanceOutcome> {
    let stop = Arc::new(event()?);
    let completed = event()?;
    let endpoint = Endpoint { stop: stop.clone() };
    let listener = thread::Builder::new()
        .name("babelsnap-instance".into())
        .spawn(move || {
            let pipe = pipe.as_raw_handle();
            let stop = stop.as_raw_handle();
            let completed = completed.as_raw_handle();
            // SAFETY: the owned handles outlive this loop. Every pending operation is
            // completed or cancelled and drained before its OVERLAPPED/buffer goes away.
            unsafe {
                while WaitForSingleObject(stop, 0) != WAIT_OBJECT_0 {
                    match pipe_io(pipe, stop, completed, INFINITE, |overlap, _| {
                        ConnectNamedPipe(pipe, overlap)
                    }) {
                        Ok(_) => {}
                        Err(error) if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => {
                        }
                        // A client can connect and close before ConnectNamedPipe runs.
                        Err(error) if error.raw_os_error() == Some(ERROR_NO_DATA as i32) => {
                            DisconnectNamedPipe(pipe);
                            continue;
                        }
                        Err(_) => break,
                    }
                    let mut message = [0; WAKE.len()];
                    let read = pipe_io(
                        pipe,
                        stop,
                        completed,
                        READ_TIMEOUT.as_millis() as u32,
                        |overlap, count| {
                            ReadFile(
                                pipe,
                                message.as_mut_ptr(),
                                message.len() as u32,
                                count,
                                overlap,
                            )
                        },
                    );
                    if read.ok() == Some(WAKE.len() as u32)
                        && &message == WAKE
                        && WaitForSingleObject(stop, 0) != WAIT_OBJECT_0
                    {
                        on_wake();
                        let wait = READ_TIMEOUT.as_millis() as u32;
                        if pipe_io(pipe, stop, completed, wait, |overlap, count| {
                            WriteFile(pipe, ACK.as_ptr(), 1, count, overlap)
                        })
                        .is_ok()
                        {
                            // Wait for the client to read the reply and close its handle.
                            let _ = pipe_io(pipe, stop, completed, wait, |overlap, count| {
                                ReadFile(pipe, message.as_mut_ptr(), 1, count, overlap)
                            });
                        }
                    }
                    DisconnectNamedPipe(pipe);
                }
            }
        })?;
    Ok(SingleInstanceOutcome::Primary(SingleInstanceGuard {
        endpoint,
        listener: Some(listener),
    }))
}

unsafe fn pipe_io(
    pipe: HANDLE,
    stop: HANDLE,
    completed: HANDLE,
    timeout: u32,
    start: impl FnOnce(*mut OVERLAPPED, *mut u32) -> i32,
) -> io::Result<u32> {
    let mut overlap = OVERLAPPED {
        hEvent: completed,
        ..Default::default()
    };
    let mut bytes = 0;
    // SAFETY: the caller supplies live handles and keeps the operation's buffer valid.
    unsafe { ResetEvent(completed) };
    if start(&mut overlap, &mut bytes) != 0 {
        return Ok(bytes);
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
        return Err(error);
    }
    let handles = [stop, completed];
    // SAFETY: both handles and the pending OVERLAPPED remain live until completion.
    unsafe {
        if WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, timeout)
            != WAIT_OBJECT_0 + 1
        {
            CancelIoEx(pipe, &overlap);
            GetOverlappedResult(pipe, &overlap, &mut bytes, 1);
            return Err(timeout_error());
        }
        if GetOverlappedResult(pipe, &overlap, &mut bytes, 0) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(bytes)
}
