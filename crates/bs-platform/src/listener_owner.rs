#[cfg(target_os = "linux")]
pub fn owns_loopback_listener(port: u16, pid: u32) -> bool {
    use std::fs;
    let Ok(listeners) = fs::read_to_string(format!("/proc/{pid}/net/tcp")) else {
        return false;
    };
    let address = format!("0100007F:{port:04X}");
    let inode = listeners.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        (fields.len() > 9 && fields[1] == address && fields[3] == "0A").then(|| fields[9])
    });
    let Some(inode) = inode else { return false };
    let socket = format!("socket:[{inode}]");
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|mut entries| {
        entries.any(|entry| {
            entry
                .ok()
                .and_then(|entry| fs::read_link(entry.path()).ok())
                .is_some_and(|target| target.as_os_str() == socket.as_str())
        })
    })
}

#[cfg(windows)]
pub fn owns_loopback_listener(port: u16, pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
        NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_LISTENER},
    };
    const IPV4: u32 = 2;
    let mut size = 0;
    // SAFETY: a null buffer requests the required byte count through a valid pointer.
    if unsafe {
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            IPV4,
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    } != ERROR_INSUFFICIENT_BUFFER
    {
        return false;
    }
    for _ in 0..2 {
        let mut table = vec![0_u32; (size as usize).div_ceil(4)];
        // SAFETY: the aligned allocation is at least size bytes, with a separate writable size.
        let result = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                IPV4,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if result == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if result != NO_ERROR {
            return false;
        }
        let Some((&rows, data)) = table.split_first() else {
            return false;
        };
        // MIB_TCPROW_OWNER_PID consists of six DWORDs.
        return data
            .as_chunks::<6>()
            .0
            .iter()
            .take(rows as usize)
            .any(|row| {
                row[1] == u32::from_ne_bytes([127, 0, 0, 1])
                    && row[2] as u16 == port.to_be()
                    && row[5] == pid
            });
    }
    false
}

#[cfg(target_os = "macos")]
pub fn owns_loopback_listener(port: u16, pid: u32) -> bool {
    // macOS ships lsof. Intersect the child PID and the exact IPv4 listener.
    let expected = format!("p{pid}");
    std::process::Command::new("/usr/sbin/lsof")
        .args([
            "-nP",
            "-a",
            "-p",
            &pid.to_string(),
            &format!("-i4TCP@127.0.0.1:{port}"),
            "-sTCP:LISTEN",
            "-Fp",
        ])
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && output
                    .stdout
                    .split(|byte| *byte == b'\n')
                    .any(|line| line == expected.as_bytes())
        })
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn owns_loopback_listener(_port: u16, _pid: u32) -> bool {
    false
}
