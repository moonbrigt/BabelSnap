use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use zbus::{
    MatchRule, MessageStream,
    blocking::{Connection, Proxy, connection::Builder, fdo::DBusProxy},
    export::futures_core::Stream,
    names::BusName,
    zvariant::{OwnedObjectPath, Structure, Value},
};

use crate::{PlatformError, TrayCommand, TrayConfig, TrayHandle};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM_IFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const MENU_IFACE: &str = "com.canonical.dbusmenu";

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;
type Properties = HashMap<String, Value<'static>>;
type Layout = (i32, Properties, Vec<Value<'static>>);
type GroupProperties = Vec<(i32, Properties)>;

struct Shared {
    tooltip: Mutex<String>,
    english: AtomicBool,
    revision: AtomicU32,
    active: AtomicBool,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
}

struct Item {
    icon: Pixmaps,
    shared: Arc<Shared>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "babelsnap"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "BabelSnap"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property, name = "WindowId")]
    fn window_id(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> &Pixmaps {
        &self.icon
    }

    #[zbus(property, name = "ToolTip")]
    fn tooltip(&self) -> (String, Pixmaps, String, String) {
        let text = self
            .shared
            .tooltip
            .lock()
            .expect("tray tooltip lock poisoned")
            .clone();
        (String::new(), Vec::new(), text, String::new())
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("valid menu path")
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    fn activate(&self, _x: i32, _y: i32) {
        (self.shared.on_command)(TrayCommand::OpenWindow);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        (self.shared.on_command)(TrayCommand::OpenWindow);
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        // The tray host renders the menu exported at MenuBar.
    }

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

struct Menu(Arc<Shared>);

impl Menu {
    fn properties(&self, id: i32, names: &[&str]) -> Properties {
        let mut properties = Properties::new();
        if id == 0 {
            properties.insert("children-display".into(), "submenu".into());
        } else if let Some(command) = command(id) {
            let english = self.0.english.load(Ordering::Relaxed);
            properties.insert("label".into(), command.label(english).into());
            properties.insert("enabled".into(), true.into());
            properties.insert("visible".into(), true.into());
        }
        if !names.is_empty() {
            properties.retain(|name, _| names.contains(&name.as_str()));
        }
        properties
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<&str>,
    ) -> (u32, Layout) {
        let children = if parent_id == 0 && recursion_depth != 0 {
            TrayCommand::ALL
                .into_iter()
                .map(|command| {
                    let id = command as i32;
                    Structure::from((
                        id,
                        self.properties(id, &property_names),
                        Vec::<Value<'static>>::new(),
                    ))
                    .into()
                })
                .collect()
        } else {
            Vec::new()
        };
        (
            self.0.revision.load(Ordering::Acquire),
            (
                parent_id,
                self.properties(parent_id, &property_names),
                children,
            ),
        )
    }

    fn get_group_properties(&self, ids: Vec<i32>, property_names: Vec<&str>) -> GroupProperties {
        let ids = if ids.is_empty() {
            [0].into_iter()
                .chain(TrayCommand::ALL.map(|command| command as i32))
                .collect()
        } else {
            ids
        };
        ids.into_iter()
            .filter(|&id| id == 0 || command(id).is_some())
            .map(|id| (id, self.properties(id, &property_names)))
            .collect()
    }

    fn get_property(&self, id: i32, name: &str) -> zbus::fdo::Result<Value<'static>> {
        self.properties(id, &[name])
            .remove(name)
            .ok_or_else(|| zbus::fdo::Error::InvalidArgs("Unknown menu property".into()))
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if let Some(command) = command(id)
            && event_id == "clicked"
        {
            (self.0.on_command)(command);
        }
    }

    fn event_group(&self, events: Vec<(i32, &str, Value<'_>, u32)>) -> Vec<i32> {
        let mut unknown = Vec::new();
        for (id, event_id, data, timestamp) in events {
            if id == 0 || command(id).is_some() {
                self.event(id, event_id, data, timestamp);
            } else {
                unknown.push(id);
            }
        }
        unknown
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    #[zbus(out_args("updates_needed", "id_errors"))]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (
            Vec::new(),
            ids.into_iter()
                .filter(|&id| id != 0 && command(id).is_none())
                .collect(),
        )
    }
}

fn command(id: i32) -> Option<TrayCommand> {
    TrayCommand::ALL
        .into_iter()
        .find(|command| *command as i32 == id)
}

struct Tray {
    connection: Option<zbus::Connection>,
    shared: Arc<Shared>,
}

impl TrayHandle for Tray {
    fn set_tooltip(&self, text: &str) -> Result<(), PlatformError> {
        *self
            .shared
            .tooltip
            .lock()
            .expect("tray tooltip lock poisoned") = text.into();
        self.signal(ITEM_PATH, ITEM_IFACE, "NewToolTip", ());
        Ok(())
    }

    fn set_language(&self, english: bool) -> Result<(), PlatformError> {
        if self.shared.english.swap(english, Ordering::Relaxed) != english {
            let revision = self
                .shared
                .revision
                .fetch_add(1, Ordering::Release)
                .wrapping_add(1);
            self.signal(MENU_PATH, MENU_IFACE, "LayoutUpdated", (revision, 0_i32));
        }
        Ok(())
    }

    fn is_supported(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }
}

impl Tray {
    fn signal<B>(&self, path: &'static str, interface: &'static str, member: &'static str, body: B)
    where
        B: zbus::export::serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        if let Some(connection) = &self.connection {
            let handle = connection.clone();
            connection
                .executor()
                .spawn(
                    async move {
                        let _ = handle
                            .emit_signal(None::<&str>, path, interface, member, &body)
                            .await;
                    },
                    member,
                )
                .detach();
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.shared.active.store(false, Ordering::Release);
        if let Some(connection) = self.connection.take() {
            let _ = Connection::from(connection).close();
        }
    }
}

pub(crate) fn start_tray(
    config: TrayConfig,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
) -> Result<Option<Box<dyn TrayHandle>>, PlatformError> {
    let shared = Arc::new(Shared {
        tooltip: Mutex::new(config.tooltip),
        english: AtomicBool::new(config.english),
        revision: AtomicU32::new(1),
        active: AtomicBool::new(false),
        on_command,
    });
    let width = i32::try_from(config.icon_width).ok();
    let height = i32::try_from(config.icon_height).ok();
    let len = (config.icon_width as usize)
        .checked_mul(config.icon_height as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    let icon = match (width, height) {
        (Some(width), Some(height))
            if width > 0 && height > 0 && len == Some(config.icon_rgba.len()) =>
        {
            let mut bytes = config.icon_rgba;
            // SNI pixmaps are ARGB32 in network byte order.
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1);
            }
            vec![(width, height, bytes)]
        }
        _ => return Err(PlatformError::Unavailable("Invalid Linux tray icon")),
    };
    let builder = match Builder::session() {
        Ok(builder) => builder,
        Err(_) => return Ok(None),
    };
    let connection = builder
        .method_timeout(Duration::from_millis(500))
        .serve_at(
            ITEM_PATH,
            Item {
                icon,
                shared: shared.clone(),
            },
        )
        .map_err(dbus_error)?
        .serve_at(MENU_PATH, Menu(shared.clone()))
        .map_err(dbus_error)?
        .build();
    let Ok(connection) = connection else {
        return Ok(None);
    };
    let bus = DBusProxy::new(&connection).map_err(dbus_error)?;
    let name = BusName::try_from(WATCHER).expect("valid watcher bus name");
    if !bus.name_has_owner(name).unwrap_or(false) {
        return Ok(None);
    }
    let watcher =
        Proxy::new(&connection, WATCHER, "/StatusNotifierWatcher", WATCHER).map_err(dbus_error)?;
    // Install the match before registration so the watcher cannot disappear unnoticed.
    let rule = MatchRule::builder()
        .sender("org.freedesktop.DBus")
        .map_err(dbus_error)?
        .interface("org.freedesktop.DBus")
        .map_err(dbus_error)?
        .member("NameOwnerChanged")
        .map_err(dbus_error)?
        .add_arg(WATCHER)
        .map_err(dbus_error)?
        .build();
    let changes = zbus::blocking::MessageIterator::for_match_rule(rule, &connection, Some(4))
        .map_err(dbus_error)?;
    if watcher
        .call::<_, _, ()>("RegisterStatusNotifierItem", &(ITEM_PATH,))
        .is_err()
    {
        return Ok(None);
    }
    drop(watcher);
    drop(bus);
    shared.active.store(true, Ordering::Release);
    let connection = connection.into_inner();
    let watchers = shared.clone();
    let mut changes: MessageStream = changes.into_inner();
    connection
        .executor()
        .spawn(
            async move {
                // The connection is exclusively ours. Losing its watcher invalidates the tray
                // and reopens any hidden window so the user can still reach it.
                let _ =
                    std::future::poll_fn(|cx| std::pin::Pin::new(&mut changes).poll_next(cx)).await;
                if watchers.active.swap(false, Ordering::AcqRel) {
                    (watchers.on_command)(TrayCommand::OpenWindow);
                }
            },
            "babelsnap-watcher",
        )
        .detach();
    Ok(Some(Box::new(Tray {
        connection: Some(connection),
        shared,
    })))
}

fn dbus_error(_: impl std::error::Error) -> PlatformError {
    PlatformError::Unavailable("Linux status notifier is unavailable")
}
