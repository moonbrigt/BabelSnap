#![cfg(target_os = "linux")]
use bs_platform::{PlatformBlobProtector, TrayCommand, TrayConfig, start_tray};
use std::{
    sync::{Arc, mpsc},
    time::Duration,
};
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    message::Header,
};

#[test]
#[ignore = "requires a private unlocked Secret Service keyring"]
fn isolated_secret_service_blob_roundtrip() {
    let root = tempfile::tempdir().unwrap();
    let p = PlatformBlobProtector::for_data_root(root.path());
    let blob = p.protect(b"synthetic service fixture").unwrap();
    assert_ne!(blob, b"synthetic service fixture");
    assert_eq!(
        PlatformBlobProtector::for_data_root(root.path())
            .unprotect(&blob)
            .unwrap(),
        b"synthetic service fixture"
    );
}
struct Watcher(mpsc::Sender<String>);
#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, path: &str, #[zbus(header)] header: Header<'_>) {
        assert_eq!(path, "/StatusNotifierItem");
        self.0.send(header.sender().unwrap().to_string()).unwrap();
    }
}
#[test]
#[ignore = "requires a private dbus-run-session"]
fn isolated_status_notifier_icon_menu_and_shutdown() {
    let (registered, names) = mpsc::channel();
    let watcher = Builder::session()
        .unwrap()
        .name("org.kde.StatusNotifierWatcher")
        .unwrap()
        .serve_at("/StatusNotifierWatcher", Watcher(registered))
        .unwrap()
        .build()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let tray = start_tray(
        TrayConfig {
            tooltip: "BS".into(),
            icon_width: 1,
            icon_height: 1,
            icon_rgba: vec![1, 2, 3, 255],
            icon_ico: vec![],
            english: false,
        },
        Arc::new(move |cmd| tx.send(cmd).unwrap()),
    )
    .unwrap()
    .unwrap();
    let name = names.recv_timeout(Duration::from_secs(2)).unwrap();
    let bus = Connection::session().unwrap();
    let item = Proxy::new(
        &bus,
        name.as_str(),
        "/StatusNotifierItem",
        "org.kde.StatusNotifierItem",
    )
    .unwrap();
    let icon: Vec<(i32, i32, Vec<u8>)> = item.get_property("IconPixmap").unwrap();
    assert_eq!(icon, [(1, 1, vec![255, 1, 2, 3])]);
    let menu = Proxy::new(&bus, name.as_str(), "/MenuBar", "com.canonical.dbusmenu").unwrap();
    let label = || {
        let v: zbus::zvariant::OwnedValue = menu.call("GetProperty", &(1_i32, "label")).unwrap();
        String::try_from(v).unwrap()
    };
    assert_eq!(label(), "打开主窗口");
    tray.set_language(true).unwrap();
    assert_eq!(label(), "Open main window");
    item.call::<_, _, ()>("Activate", &(0_i32, 0_i32)).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(1)).unwrap(),
        TrayCommand::OpenWindow
    );
    drop(tray);
    let dbus = zbus::blocking::fdo::DBusProxy::new(&bus).unwrap();
    assert!(
        !dbus
            .name_has_owner(name.as_str().try_into().unwrap())
            .unwrap()
    );
    drop(watcher);
}

use std::collections::HashMap;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
type Props = HashMap<String, OwnedValue>;
const DESKTOP: &str = "/org/freedesktop/portal/desktop";
fn object(header: &Header<'_>, kind: &str, token: &OwnedValue) -> OwnedObjectPath {
    let client = header
        .sender()
        .unwrap()
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let token = <&str>::try_from(token).unwrap();
    format!("{DESKTOP}/{kind}/{client}/{token}")
        .try_into()
        .unwrap()
}
async fn response(
    conn: &zbus::Connection,
    header: &Header<'_>,
    options: &Props,
    results: HashMap<&str, Value<'_>>,
) -> OwnedObjectPath {
    let path = object(header, "request", &options["handle_token"]);
    conn.emit_signal(
        header.sender().map(|name| name.as_str()),
        &path,
        "org.freedesktop.portal.Request",
        "Response",
        &(0u32, results),
    )
    .await
    .unwrap();
    path
}
struct Screenshot(String);
#[zbus::interface(name = "org.freedesktop.portal.Screenshot")]
impl Screenshot {
    async fn screenshot(
        &self,
        _parent: &str,
        options: Props,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        response(
            conn,
            &header,
            &options,
            HashMap::from([("uri", self.0.as_str().into())]),
        )
        .await
    }
}
struct Shortcuts(mpsc::Sender<OwnedObjectPath>);
#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Shortcuts {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }
    async fn create_session(
        &self,
        options: Props,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        let session = object(&header, "session", &options["session_handle_token"]);
        response(
            conn,
            &header,
            &options,
            HashMap::from([("session_handle", session.as_str().into())]),
        )
        .await
    }
    async fn bind_shortcuts(
        &self,
        session: OwnedObjectPath,
        keys: Vec<(String, Props)>,
        _parent: &str,
        options: Props,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> OwnedObjectPath {
        self.0.send(session).unwrap();
        let keys: Vec<_> = keys
            .iter()
            .map(|(name, _)| {
                (
                    name.as_str(),
                    HashMap::<&str, Value>::from([("trigger_description", "test shortcut".into())]),
                )
            })
            .collect();
        response(
            conn,
            &header,
            &options,
            HashMap::from([("shortcuts", keys.into())]),
        )
        .await
    }
}

#[test]
#[ignore = "requires private dbus-run-session with DISPLAY unset"]
fn isolated_portal_screenshot_and_shortcut_signals() {
    use bs_platform::{GlobalHotkeyHost, PlatformBundle, ScreenCapturer};
    assert!(std::env::var_os("DISPLAY").is_none());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("screen shot.png");
    let mut encoder = png::Encoder::new(std::fs::File::create(&path).unwrap(), 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[9, 10, 11, 0])
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let bus = Builder::session()
        .unwrap()
        .name("org.freedesktop.portal.Desktop")
        .unwrap()
        .serve_at(
            DESKTOP,
            Screenshot(format!("file://{}", path.display()).replace(' ', "%20")),
        )
        .unwrap()
        .serve_at(DESKTOP, Shortcuts(tx))
        .unwrap()
        .build()
        .unwrap();
    let frame = PlatformBundle.capture_virtual_desktop_rgba().unwrap();
    assert_eq!(frame.rgba, [9, 10, 11, 255]);
    assert!(path.is_file());
    let mut shortcuts = GlobalHotkeyHost::default();
    let (tx, events) = mpsc::channel();
    shortcuts
        .register(2, "Ctrl+Alt+Q", Arc::new(move |id| tx.send(id).unwrap()))
        .unwrap();
    let session = rx.recv_timeout(Duration::from_secs(2)).unwrap();
    bus.emit_signal(
        None::<&str>,
        DESKTOP,
        "org.freedesktop.portal.GlobalShortcuts",
        "Activated",
        &(session, "babelsnap_2", 42_u64, Props::new()),
    )
    .unwrap();
    assert_eq!(events.recv_timeout(Duration::from_secs(2)).unwrap(), 2);
    shortcuts.unregister_all();
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}
