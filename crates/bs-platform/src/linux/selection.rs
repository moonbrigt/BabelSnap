use super::x11::{self, Desktop, Result, SELECTION_TIMEOUT, xerr};
use crate::{
    PlatformError, SelectionCallback, SelectionSample, SelectionTarget, clamp_to_work_area,
};
use bs_core::{
    HoldModifier, IntPoint, IntRect, SelectionSettings, SelectionTriggerMode,
    selection::{ForegroundAppInfo, SelectionInput},
};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
    os::fd::AsRawFd,
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use x11rb::connection::Connection;
use x11rb::protocol::{
    Event,
    xfixes::{self, ConnectionExt as _},
    xproto::*,
};

const MAX_TEXT: usize = 1024 * 1024;
fn property(x: &Desktop, w: Window, name: &str, kind: AtomEnum) -> Option<GetPropertyReply> {
    x.conn
        .get_property(false, w, x.atom(name).ok()?, kind, 0, 16384)
        .ok()?
        .reply()
        .ok()
}
fn numbers(x: &Desktop, w: Window, name: &str, kind: AtomEnum) -> Option<Vec<u32>> {
    Some(property(x, w, name, kind)?.value32()?.collect())
}
fn number(x: &Desktop, w: Window, name: &str, kind: AtomEnum) -> Option<u32> {
    numbers(x, w, name, kind)?.first().copied()
}
fn string(x: &Desktop, w: Window, name: &str) -> Option<String> {
    let bytes = property(x, w, name, AtomEnum::ANY)?.value;
    let value = String::from_utf8_lossy(&bytes)
        .trim_matches('\0')
        .to_owned();
    (!value.is_empty()).then_some(value)
}
fn target(x: &Desktop, w: Window) -> Option<SelectionTarget> {
    let pid = number(x, w, "_NET_WM_PID", AtomEnum::CARDINAL)?;
    (pid > 0 && pid != std::process::id()).then_some(SelectionTarget {
        window: w as _,
        pid,
    })
}
fn belongs_to(x: &Desktop, owner: Window, t: SelectionTarget) -> bool {
    if owner == 0 {
        return false;
    }
    if let Some(pid) = number(x, owner, "_NET_WM_PID", AtomEnum::CARDINAL) {
        return pid == t.pid;
    }
    // Toolkit selection owners are often hidden helper windows of the same X client.
    let client_mask = !x.conn.setup().resource_id_mask;
    owner & client_mask == t.window as u32 & client_mask
}
fn active(x: &Desktop) -> Option<SelectionTarget> {
    target(
        x,
        number(x, x.root(), "_NET_ACTIVE_WINDOW", AtomEnum::WINDOW)?,
    )
}
fn info(x: &Desktop, t: SelectionTarget) -> Option<ForegroundAppInfo> {
    let w = t.window.try_into().ok()?;
    if target(x, w)? != t {
        return None;
    }
    let class = string(x, w, "WM_CLASS").and_then(|s| s.split('\0').next_back().map(str::to_owned));
    let process_name = fs::read_to_string(format!("/proc/{}/comm", t.pid))
        .ok()
        .map(|s| s.trim_end().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| class.clone())?;
    let window_title = string(x, w, "_NET_WM_NAME")
        .or_else(|| string(x, w, "WM_NAME"))
        .unwrap_or_default();
    Some(ForegroundAppInfo {
        pid: t.pid,
        display_name: class.unwrap_or_else(|| process_name.clone()),
        window_title,
        process_name,
    })
}
// X11 window 0 means no target. Reserve an out-of-band value for explicit portal activation.
const WAYLAND_TARGET: SelectionTarget = SelectionTarget { window: -1, pid: 0 };
pub fn app_info(t: SelectionTarget) -> Option<ForegroundAppInfo> {
    if t == WAYLAND_TARGET && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return Some(ForegroundAppInfo {
            process_name: "Wayland 剪贴板".into(),
            ..Default::default()
        });
    }
    info(&Desktop::connect().ok()?, t)
}
fn sample(
    target: SelectionTarget,
    input: SelectionInput,
    point: IntPoint,
    time: u32,
) -> SelectionSample {
    SelectionSample {
        target,
        input,
        point,
        time: Instant::now(),
        clipboard_sequence: time,
    }
}
pub fn foreground_sample() -> Option<SelectionSample> {
    match Desktop::connect() {
        Ok(x) => {
            let p = x.pointer().ok()?;
            Some(sample(
                active(&x)?,
                SelectionInput::Hotkey,
                IntPoint::new(p.root_x.into(), p.root_y.into()),
                0,
            ))
        }
        Err(_) if std::env::var_os("WAYLAND_DISPLAY").is_some() => Some(sample(
            WAYLAND_TARGET,
            SelectionInput::Hotkey,
            IntPoint::default(),
            0,
        )),
        _ => None,
    }
}
pub fn list_running_visible_apps() -> Result<Vec<ForegroundAppInfo>> {
    let x = Desktop::connect()?;
    let windows = numbers(&x, x.root(), "_NET_CLIENT_LIST", AtomEnum::WINDOW)
        .ok_or(PlatformError::Unavailable("当前窗口管理器未提供应用列表"))?;
    let hidden = x.atom("_NET_WM_STATE_HIDDEN")?;
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for w in windows {
        if x.conn
            .get_window_attributes(w)
            .map_err(xerr)?
            .reply()
            .ok()
            .is_none_or(|attrs| attrs.map_state != MapState::VIEWABLE)
            || numbers(&x, w, "_NET_WM_STATE", AtomEnum::ATOM).is_some_and(|s| s.contains(&hidden))
        {
            continue;
        }
        if let Some(app) = target(&x, w).and_then(|t| info(&x, t))
            && seen.insert(app.process_name.clone())
        {
            apps.push(app);
        }
    }
    apps.sort_by(|a, b| a.display_name.cmp(&b.display_name));
    Ok(apps)
}
pub fn popup_work_area(anchor: IntPoint) -> Option<IntRect> {
    use x11rb::protocol::randr::ConnectionExt;
    let x = Desktop::connect().ok()?;
    let root = x.root();
    let bounds = x.bounds().ok()?;
    let monitor = x
        .conn
        .randr_get_monitors(root, true)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|reply| {
            reply
                .monitors
                .into_iter()
                .map(|m| IntRect::new(m.x.into(), m.y.into(), m.width.into(), m.height.into()))
                .find(|r| r.contains(anchor))
        })
        .unwrap_or(bounds);
    let desktop =
        number(&x, root, "_NET_CURRENT_DESKTOP", AtomEnum::CARDINAL).unwrap_or(0) as usize;
    let work = numbers(&x, root, "_NET_WORKAREA", AtomEnum::CARDINAL).and_then(|v| {
        v.as_chunks::<4>()
            .0
            .get(desktop)
            .map(|a| IntRect::new(a[0] as i32, a[1] as i32, a[2] as i32, a[3] as i32))
    });
    Some(work.and_then(|r| r.intersect(monitor)).unwrap_or(monitor))
}
pub fn clamp_popup_to_work_area(x: i32, y: i32, width: u32, height: u32) -> IntPoint {
    let p = IntPoint::new(x, y);
    popup_work_area(p).map_or(p, |r| clamp_to_work_area(p, width, height, r))
}

pub(crate) struct Listener {
    _worker: x11::Worker,
    pub mouse: bool,
    pub keyboard: bool,
}
impl Listener {
    pub(crate) fn start(settings: &SelectionSettings, callback: SelectionCallback) -> Result<Self> {
        use SelectionTriggerMode::*;
        let x = Desktop::connect().map_err(|_| {
            PlatformError::Unavailable("Wayland 禁止被动监听划词，请使用「划选后按快捷键」模式")
        })?;
        let err = || {
            PlatformError::Unavailable("当前 X11 桌面未提供 XFixes，请使用「划选后按快捷键」模式")
        };
        x.conn
            .xfixes_query_version(5, 0)
            .map_err(|_| err())?
            .reply()
            .map_err(|_| err())?;
        let copy = settings.mode == DoubleCtrlC;
        let selection = if copy {
            x.atom("CLIPBOARD")?
        } else {
            AtomEnum::PRIMARY.into()
        };
        let modifier = match settings.hold_modifier {
            HoldModifier::Ctrl => KeyButMask::CONTROL,
            HoldModifier::Alt => KeyButMask::MOD1,
            HoldModifier::Shift => KeyButMask::SHIFT,
        };
        let window = x.receiver()?;
        x.conn
            .xfixes_select_selection_input(
                window,
                selection,
                xfixes::SelectionEventMask::SET_SELECTION_OWNER,
            )
            .map_err(xerr)?
            .check()
            .map_err(xerr)?;
        let worker = x11::Worker::start(
            "x11-selection",
            x,
            move |x, event| {
                let Event::XfixesSelectionNotify(e) = event else {
                    return;
                };
                if e.selection != selection || e.owner == 0 {
                    return;
                }
                let Some(t) = active(x) else {
                    return;
                };
                if !belongs_to(x, e.owner, t) {
                    return;
                }
                let Ok(p) = x.pointer() else {
                    return;
                };
                if copy && !p.mask.contains(KeyButMask::CONTROL) {
                    return;
                }
                let input = if copy {
                    SelectionInput::Copy
                } else {
                    SelectionInput::Selected {
                        held: p.mask.contains(modifier),
                    }
                };
                callback(sample(
                    t,
                    input,
                    IntPoint::new(p.root_x.into(), p.root_y.into()),
                    e.selection_timestamp,
                ));
            },
            move |x| {
                if let Ok(cookie) = x.conn.destroy_window(window) {
                    let _ = cookie.check();
                }
            },
        )?;
        Ok(Self {
            _worker: worker,
            mouse: !copy,
            keyboard: copy || settings.mode == HoldModifierDrag,
        })
    }
}

fn convert(
    x: &Desktop,
    selection: Atom,
    target: SelectionTarget,
    time: u32,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let current_owner = || -> Result<Window> {
        Ok(x.conn
            .get_selection_owner(selection)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?
            .owner)
    };
    let owner = current_owner()?;
    if !belongs_to(x, owner, target) {
        return Ok(None);
    }
    let w = x.receiver()?;
    let utf8 = x.atom("UTF8_STRING")?;
    let property = x.atom("_BABELSNAP_TEXT")?;
    let incr = x.atom("INCR")?;
    x.conn
        .convert_selection(w, selection, utf8, property, time)
        .map_err(xerr)?
        .check()
        .map_err(xerr)?;
    let end = Instant::now() + SELECTION_TIMEOUT;
    let mut streaming = false;
    let mut bytes = Vec::new();
    while !cancel() {
        let Some(event) = x.next(None, Some(end))? else {
            return Ok(None);
        };
        match event {
            Event::SelectionNotify(e)
                if e.requestor == w && e.selection == selection && e.target == utf8 =>
            {
                if e.property != property {
                    return Ok(None);
                }
            }
            Event::PropertyNotify(e)
                if streaming
                    && e.window == w
                    && e.atom == property
                    && e.state == Property::NEW_VALUE => {}
            _ => continue,
        }
        let reply = x
            .conn
            .get_property(true, w, property, AtomEnum::ANY, 0, (MAX_TEXT / 4 + 1) as _)
            .map_err(xerr)?
            .reply()
            .map_err(xerr)?;
        if reply.type_ == incr && !streaming {
            streaming = true;
            continue;
        }
        if reply.type_ != utf8
            || reply.format != 8
            || reply.bytes_after != 0
            || bytes.len() + reply.value.len() > MAX_TEXT
        {
            return Ok(None);
        }
        let done = !streaming || reply.value.is_empty();
        bytes.extend(reply.value);
        if done {
            if cancel() || current_owner()? != owner || active(x) != Some(target) {
                return Ok(None);
            }
            return Ok(String::from_utf8(bytes)
                .ok()
                .filter(|text| !text.is_empty()));
        }
    }
    Ok(None)
}
fn wayland_text(primary: bool, cancel: &dyn Fn() -> bool) -> Result<Option<String>> {
    let mut cmd = Command::new("wl-paste");
    cmd.arg("--no-newline").args(["--type", "text"]);
    if primary {
        cmd.arg("--primary");
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| PlatformError::Unavailable("Wayland 剪贴板需要 wl-paste"))?;
    let result = (|| {
        let mut stdout = child.stdout.take().expect("piped stdout");
        let fd = stdout.as_raw_fd();
        // The pipe is private to this child. Nonblocking reads permit cancellation even for stalled owners.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let mut bytes = Vec::new();
        let end = Instant::now() + SELECTION_TIMEOUT;
        let mut buf = [0; 8192];
        while Instant::now() < end && !cancel() && bytes.len() <= MAX_TEXT {
            match stdout.read(&mut buf) {
                Ok(0) => {
                    if let Some(status) = child.try_wait()? {
                        return Ok(status
                            .success()
                            .then(|| String::from_utf8(bytes).ok())
                            .flatten()
                            .filter(|s| !s.is_empty()));
                    }
                }
                Ok(n) => {
                    bytes.extend_from_slice(&buf[..n]);
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e.into()),
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        Ok(None)
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
pub fn acquire_selected_text(
    s: SelectionSample,
    direct: bool,
    cancel: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    if cancel() {
        return Ok(None);
    }
    if s.target == WAYLAND_TARGET {
        if !direct && let Some(text) = wayland_text(true, cancel)? {
            return Ok(Some(text));
        }
        if cancel() {
            return Ok(None);
        }
        return wayland_text(false, cancel);
    }
    let x = Desktop::connect()?;
    if active(&x) != Some(s.target) {
        return Ok(None);
    }
    if !direct
        && let Some(text) = convert(
            &x,
            AtomEnum::PRIMARY.into(),
            s.target,
            s.clipboard_sequence,
            cancel,
        )?
    {
        return Ok(Some(text));
    }
    if cancel() {
        return Ok(None);
    }
    convert(
        &x,
        x.atom("CLIPBOARD")?,
        s.target,
        if direct { s.clipboard_sequence } else { 0 },
        cancel,
    )
}

pub fn write_wayland_clipboard(mime: &str, mut bytes: &[u8]) -> Result<()> {
    let err = || PlatformError::Unavailable("Wayland 剪贴板写入失败，请检查 wl-copy");
    let mut child = Command::new("wl-copy")
        .args(["--type", mime])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| err())?;
    let result = (|| {
        let mut pipe = child.stdin.take().expect("piped stdin");
        if unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(err());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !bytes.is_empty() && Instant::now() < deadline {
            match pipe.write(bytes) {
                Ok(0) => return Err(err()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(8))
                }
                Err(_) => return Err(err()),
            }
        }
        if !bytes.is_empty() {
            return Err(err());
        }
        drop(pipe);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                return status.success().then_some(()).ok_or_else(err);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        Err(err())
    })();
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}
