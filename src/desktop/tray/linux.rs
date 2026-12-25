use std::collections::HashMap;

use futures_util::StreamExt;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use zbus::{
    Connection, fdo,
    names::UniqueName,
    zvariant::{ObjectPath, OwnedValue, Str, Type},
};

use super::*;

const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait Watcher {
    fn register_status_notifier_item(&self, service: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> zbus::Result<bool>;

    #[zbus(signal)]
    fn status_notifier_host_unregistered(&self) -> zbus::Result<()>;
}

struct Item {
    notify: Notify,
    pixmaps: Vec<(i32, i32, Vec<u8>)>,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> &str {
        "vulcan-token-router"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn title(&self) -> &str {
        TITLE
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_pixmap(&self) -> &[(i32, i32, Vec<u8>)] {
        &self.pixmaps
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    fn activate(&self, _x: i32, _y: i32) {
        self.notify.send(Event::Show);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

// Keep the menu flat and immutable. Older AppIndicators rebuild their widgets on
// every type/children-display notification, even when the value has not changed.
// The two leaf items are standard by default; only their labels need to be sent.
const MENU_ITEMS: [(i32, &str, Event); 2] = [(1, SHOW, Event::Show), (2, QUIT, Event::Quit)];
const MENU_IDS: [i32; 3] = [0, MENU_ITEMS[0].0, MENU_ITEMS[1].0];
type Properties = HashMap<String, OwnedValue>;

#[derive(Type, serde::Serialize, zbus::zvariant::OwnedValue)]
struct Layout {
    id: i32,
    properties: Properties,
    children: Vec<OwnedValue>,
}

struct Menu(Notify);

fn properties(id: i32, names: &[String]) -> Option<Properties> {
    let (name, value) = if id == 0 {
        ("children-display", "submenu")
    } else {
        let (_, label, _) = MENU_ITEMS.iter().find(|(item_id, _, _)| *item_id == id)?;
        ("label", *label)
    };
    Some(filtered_property(name, value, names))
}

fn filtered_property(name: &str, value: &'static str, names: &[String]) -> Properties {
    if names.is_empty() || names.iter().any(|requested| requested == name) {
        Properties::from([(name.into(), Str::from_static(value).into())])
    } else {
        Properties::new()
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let properties = properties(parent_id, &property_names).ok_or_else(unknown_id)?;
        let mut children = Vec::new();
        if parent_id == 0 && recursion_depth != 0 {
            for (id, label, _) in MENU_ITEMS {
                children.push(
                    OwnedValue::try_from(Layout {
                        id,
                        properties: filtered_property("label", label, &property_names),
                        children: Vec::new(),
                    })
                    .map_err(|error| fdo::Error::Failed(error.to_string()))?,
                );
            }
        }
        Ok((
            1,
            Layout {
                id: parent_id,
                properties,
                children,
            },
        ))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        let ids = if ids.is_empty() { &MENU_IDS[..] } else { &ids };
        ids.iter()
            .filter_map(|&id| properties(id, &property_names).map(|props| (id, props)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> fdo::Result<OwnedValue> {
        properties(id, &[])
            .ok_or_else(unknown_id)?
            .remove(&name)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("Unknown property: {name}")))
    }

    fn about_to_show(&self, id: i32) -> fdo::Result<bool> {
        if MENU_IDS.contains(&id) {
            Ok(false)
        } else {
            Err(unknown_id())
        }
    }

    #[zbus(out_args("updates_needed", "id_errors"))]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (
            Vec::new(),
            ids.into_iter()
                .filter(|id| !MENU_IDS.contains(id))
                .collect(),
        )
    }

    fn event(
        &self,
        id: i32,
        event_id: &str,
        _data: OwnedValue,
        _timestamp: u32,
    ) -> fdo::Result<()> {
        if !MENU_IDS.contains(&id) {
            return Err(unknown_id());
        }
        if event_id == "clicked"
            && let Some((_, _, event)) = MENU_ITEMS.iter().find(|(item_id, _, _)| *item_id == id)
        {
            self.0.send(*event);
        }
        Ok(())
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter_map(|(id, event, data, timestamp)| {
                self.event(id, &event, data, timestamp).err().map(|_| id)
            })
            .collect()
    }
}

fn unknown_id() -> fdo::Error {
    fdo::Error::InvalidArgs("Unknown menu item".into())
}

#[derive(Debug)]
struct NoHost;
impl std::fmt::Display for NoHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("No StatusNotifierHost registered")
    }
}
impl std::error::Error for NoHost {}

pub(super) fn connection_hint(error: &anyhow::Error) -> &'static str {
    if error.is::<NoHost>()
        || matches!(
            error.downcast_ref::<fdo::Error>(),
            Some(fdo::Error::NameHasNoOwner(_))
        )
    {
        if std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("GNOME"))
        }) {
            "未找到可用的系统托盘。请在 GNOME 扩展中启用 AppIndicator（Ubuntu AppIndicators）。"
        } else {
            "未找到可用的系统托盘。请启用桌面面板的 StatusNotifierItem 托盘。"
        }
    } else {
        "无法通过当前会话的 D-Bus 连接系统托盘。"
    }
}

pub(super) struct Native(tokio::task::JoinHandle<()>);

impl Native {
    pub(super) fn is_alive(&self) -> bool {
        !self.0.is_finished()
    }
}

impl Drop for Native {
    fn drop(&mut self) {
        // Cancel even during registration if the preference is turned off or the window exits.
        self.0.abort();
    }
}

pub(super) fn start(notify: Notify, rt: &tokio::runtime::Runtime, frame: &eframe::Frame) -> Status {
    if matches!(
        frame.window_handle().map(|h| h.as_raw()),
        Ok(RawWindowHandle::Wayland(_))
    ) {
        return Status::Failed(
            if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty()) {
                "原生 Wayland 窗口无法隐藏到托盘。重新打开桌面应用后，将使用 XWayland 启用此功能。"
            } else {
                "原生 Wayland 窗口无法隐藏到托盘。请在支持 X11 / XWayland 的桌面会话中使用。"
            }
            .into(),
        );
    }
    start_session(notify, rt, Connection::session())
}

fn start_session(
    notify: Notify,
    rt: &tokio::runtime::Runtime,
    connect: impl Future<Output = zbus::Result<Connection>> + Send + 'static,
) -> Status {
    let (tx, result) = mpsc::channel();
    let task = rt.spawn(async move {
        let result = tokio::time::timeout(CONNECT_TIMEOUT, register(connect, notify.clone()))
            .await
            .unwrap_or_else(|_| Err(anyhow!("连接系统托盘超时。")));
        match result {
            Ok(disconnected) => {
                if tx.send(Ok(())).is_ok() {
                    notify.ctx.request_repaint();
                    disconnected.await;
                    notify.send(Event::Lost);
                }
            }
            Err(error) => {
                if tx.send(Err(error)).is_ok() {
                    notify.ctx.request_repaint();
                }
            }
        }
    });
    Status::Starting {
        result,
        native: Native(task),
    }
}

async fn register(
    connect: impl Future<Output = zbus::Result<Connection>>,
    notify: Notify,
) -> Result<impl Future<Output = ()>> {
    let conn = connect.await?;
    let dbus = fdo::DBusProxy::new(&conn).await?;
    let mut name_changes = dbus
        .receive_name_owner_changed_with_args(&[(0, WATCHER_NAME)])
        .await?;
    let owner = dbus.get_name_owner(WATCHER_NAME.try_into()?).await?;
    let watcher = WatcherProxy::builder(&conn)
        .destination(owner.clone())?
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let mut host_lost = watcher.receive_status_notifier_host_unregistered().await?;
    // Do not export an item the shell may discover until there is a real host.
    if !watcher.is_status_notifier_host_registered().await? {
        return Err(NoHost.into());
    }

    let mut image = icon()?;
    for pixel in image.rgba.chunks_exact_mut(4) {
        pixel.rotate_right(1); // SNI pixmaps use ARGB bytes, not RGBA.
    }
    conn.object_server()
        .at(MENU_PATH, Menu(notify.clone()))
        .await?;
    conn.object_server()
        .at(
            ITEM_PATH,
            Item {
                notify,
                pixmaps: vec![(image.width as i32, image.height as i32, image.rgba)],
            },
        )
        .await?;

    // Register by object path on our unique connection. Avoid publishing a transient
    // well-known name or re-registering from inside a watcher callback on a restart.
    watcher.register_status_notifier_item(ITEM_PATH).await?;
    if dbus.get_name_owner(WATCHER_NAME.try_into()?).await? != owner {
        return Err(NoHost.into());
    }

    Ok(async move {
        tokio::select! {
            _ = wait_for_owner_loss(&owner, &mut name_changes) => {},
            _ = host_lost.next() => {},
        }
        drop(conn);
    })
}

#[cfg(test)]
#[path = "linux/tests.rs"]
mod tests;

async fn wait_for_owner_loss(owner: &UniqueName<'_>, changes: &mut fdo::NameOwnerChangedStream) {
    while let Some(change) = changes.next().await {
        if change
            .args()
            .is_ok_and(|args| args.old_owner().as_ref() == Some(owner))
        {
            break;
        }
    }
}
