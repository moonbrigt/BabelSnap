use super::x11::Result;
use crate::{HotkeyCallback, HotkeySpec, PlatformError};
use futures_lite::{StreamExt, future};
use std::{
    collections::HashMap,
    os::unix::net::UnixStream,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
const SERVICE: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const UNAVAILABLE: PlatformError =
    PlatformError::Unavailable("桌面未提供可用的全局快捷键 Portal，请检查桌面快捷键服务");
const BAD_RESPONSE: PlatformError =
    PlatformError::Unavailable("桌面 Portal 请求失败或返回了无效结果");
type Options<'a> = HashMap<&'a str, Value<'a>>;
type Results = HashMap<String, OwnedValue>;
static NEXT: AtomicU64 = AtomicU64::new(1);
fn token() -> String {
    format!("babelsnap_{}", NEXT.fetch_add(1, Ordering::Relaxed))
}
fn object_path(bus: &Connection, kind: &str, token: &str) -> String {
    let sender = bus
        .unique_name()
        .expect("session bus has unique name")
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    format!("{PATH}/{kind}/{sender}/{token}")
}
fn request(
    bus: &Connection,
    call: impl FnOnce(&str) -> zbus::Result<OwnedObjectPath>,
) -> Result<Results> {
    let token = token();
    let path = object_path(bus, "request", &token);
    let proxy = Proxy::new(
        bus,
        SERVICE,
        path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .map_err(|_| BAD_RESPONSE)?;
    let mut signals =
        future::block_on(proxy.inner().receive_signal("Response")).map_err(|_| BAD_RESPONSE)?;
    let returned = call(&token).map_err(|_| BAD_RESPONSE)?;
    if returned.as_str() != path {
        return Err(BAD_RESPONSE);
    }
    let message = future::block_on(future::race(async { signals.next().await }, async {
        async_io::Timer::after(Duration::from_secs(90)).await;
        None
    }));
    let Some(message) = message else {
        let _ = proxy.call::<_, _, ()>("Close", &());
        return Err(PlatformError::Unavailable("等待桌面 Portal 授权超时"));
    };
    let (code, results): (u32, Results) = message.body().deserialize().map_err(|_| BAD_RESPONSE)?;
    response(code, results)
}
fn response(code: u32, results: Results) -> Result<Results> {
    match code {
        0 => Ok(results),
        1 => Err(PlatformError::Unavailable("已取消桌面授权")),
        _ => Err(BAD_RESPONSE),
    }
}

pub(super) fn screenshot_uri() -> Result<String> {
    let err = || PlatformError::Unavailable("Wayland 截图 Portal 不可用，请检查桌面截图服务");
    let bus = Connection::session().map_err(|_| err())?;
    let proxy =
        Proxy::new(&bus, SERVICE, PATH, "org.freedesktop.portal.Screenshot").map_err(|_| err())?;
    let mut result = request(&bus, |t| {
        proxy.call(
            "Screenshot",
            &(
                "",
                Options::from([
                    ("handle_token", Value::from(t)),
                    ("interactive", Value::from(false)),
                ]),
            ),
        )
    })?;
    result
        .remove("uri")
        .and_then(|v| String::try_from(v).ok())
        .ok_or(BAD_RESPONSE)
}

pub(crate) struct Shortcut {
    wake: UnixStream,
    thread: Option<thread::JoinHandle<()>>,
}
impl Shortcut {
    pub(super) fn bind(id: u32, spec: &HotkeySpec, callback: HotkeyCallback) -> Result<Self> {
        let bus = Connection::session().map_err(|_| UNAVAILABLE)?;
        let proxy = Proxy::new(&bus, SERVICE, PATH, SHORTCUTS).map_err(|_| UNAVAILABLE)?;
        proxy
            .get_property::<u32>("version")
            .map_err(|_| UNAVAILABLE)?;
        let session_token = token();
        let expected = object_path(&bus, "session", &session_token);
        let mut reply = request(&bus, |t| {
            proxy.call(
                "CreateSession",
                &(Options::from([
                    ("handle_token", Value::from(t)),
                    ("session_handle_token", Value::from(session_token.as_str())),
                ]),),
            )
        })?;
        let path = reply
            .remove("session_handle")
            .and_then(|v| String::try_from(v).ok())
            .filter(|s| s == &expected)
            .ok_or(BAD_RESPONSE)?;
        let path = OwnedObjectPath::try_from(path).map_err(|_| BAD_RESPONSE)?;
        let name = format!("babelsnap_{id}");
        let mut trigger = String::new();
        let m = spec.modifiers;
        for (set, k) in [
            (m.ctrl, "CTRL+"),
            (m.alt, "ALT+"),
            (m.shift, "SHIFT+"),
            (m.win, "LOGO+"),
        ] {
            if set {
                trigger.push_str(k);
            }
        }
        let key = match spec.key_name.as_str() {
            "PrintScreen" => "Print",
            "PageUp" => "Page_Up",
            "PageDown" => "Page_Down",
            "Space" => "space",
            k => k,
        };
        trigger.push_str(key);
        let shortcuts = [(
            name.as_str(),
            Options::from([
                (
                    "description",
                    Value::from(if id == 1 {
                        "BabelSnap 截图"
                    } else {
                        "BabelSnap 划词翻译"
                    }),
                ),
                ("preferred_trigger", Value::from(trigger.as_str())),
            ]),
        )];
        let mut signals =
            future::block_on(proxy.inner().receive_signal("Activated")).map_err(|_| UNAVAILABLE)?;
        let mut reply = request(&bus, |t| {
            proxy.call(
                "BindShortcuts",
                &(
                    &path,
                    shortcuts.as_slice(),
                    "",
                    Options::from([("handle_token", Value::from(t))]),
                ),
            )
        })?;
        type BoundShortcuts = Vec<(String, HashMap<String, OwnedValue>)>;
        if !reply
            .remove("shortcuts")
            .and_then(|v| BoundShortcuts::try_from(v).ok())
            .is_some_and(|keys| keys.iter().any(|(key, _)| key == &name))
        {
            return Err(UNAVAILABLE);
        }
        let (wake, reader) = UnixStream::pair()?;
        let reader = async_io::Async::new(reader)?;
        let thread = thread::Builder::new()
            .name("portal-shortcut".into())
            .spawn(move || {
                future::block_on(future::race(
                    async {
                        let _ = reader.readable().await;
                    },
                    async {
                        while let Some(msg) = signals.next().await {
                            if let Ok((session, key, _, _)) =
                                msg.body()
                                    .deserialize::<(OwnedObjectPath, String, u64, Results)>()
                                && session == path
                                && key == name
                            {
                                callback(id);
                            }
                        }
                    },
                ));
                if let Ok(session) = Proxy::new(
                    &bus,
                    SERVICE,
                    path.as_str(),
                    "org.freedesktop.portal.Session",
                ) {
                    let _ = session.call::<_, _, ()>("Close", &());
                }
            })?;
        Ok(Self {
            wake,
            thread: Some(thread),
        })
    }
}
impl Drop for Shortcut {
    fn drop(&mut self) {
        let _ = self.wake.shutdown(std::net::Shutdown::Both);
        if let Some(t) = self.thread.take()
            && t.thread().id() != thread::current().id()
        {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portal_response_drops_untrusted_error_details() {
        for code in [1, 2, u32::MAX] {
            let details = Results::from([(
                "uri".into(),
                OwnedValue::from(zbus::zvariant::Str::from("private-path")),
            )]);
            let error = response(code, details).unwrap_err();
            assert!(!error.to_string().contains("private-path"));
        }
        assert!(response(0, Results::new()).is_ok());
    }
}
