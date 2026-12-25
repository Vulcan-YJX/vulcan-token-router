use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use super::*;

const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const TEST_TIMEOUT: Duration = Duration::from_secs(15);

struct PrivateBus(Child);

impl PrivateBus {
    fn spawn() -> Result<(Self, String)> {
        let mut daemon = Self(
            Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let mut address = String::new();
        BufReader::new(daemon.0.stdout.take().unwrap()).read_line(&mut address)?;
        anyhow::ensure!(!address.is_empty(), "Private D-Bus did not start");
        Ok((daemon, address.trim().into()))
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

type Registration = (UniqueName<'static>, String);

struct MockWatcher {
    ready: Arc<AtomicBool>,
    registered: tokio::sync::mpsc::UnboundedSender<Registration>,
    delay_reply: Option<Arc<tokio::sync::Notify>>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl MockWatcher {
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        self.ready.load(Ordering::Relaxed)
    }

    async fn register_status_notifier_item(
        &self,
        service: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        self.registered
            .send((header.sender().unwrap().to_owned(), service.into()))
            .unwrap();
        if let Some(delay_reply) = &self.delay_reply {
            delay_reply.notified().await;
        }
    }
}

async fn connect(address: &str) -> zbus::Result<Connection> {
    zbus::connection::Builder::address(address)?.build().await
}

async fn host(
    address: &str,
    ready: Arc<AtomicBool>,
    delay_reply: Option<Arc<tokio::sync::Notify>>,
) -> Result<(
    Connection,
    tokio::sync::mpsc::UnboundedReceiver<Registration>,
)> {
    let (registered, rx) = tokio::sync::mpsc::unbounded_channel();
    let conn = zbus::connection::Builder::address(address)?
        .name(WATCHER_NAME)?
        .serve_at(
            WATCHER_PATH,
            MockWatcher {
                ready,
                registered,
                delay_reply,
            },
        )?
        .build()
        .await?;
    Ok((conn, rx))
}

async fn wait_for_event(events: &mpsc::Receiver<Event>) -> Result<Event> {
    loop {
        match events.try_recv() {
            Ok(event) => return Ok(event),
            Err(mpsc::TryRecvError::Empty) => tokio::time::sleep(Duration::from_millis(10)).await,
            Err(err) => return Err(err.into()),
        }
    }
}

async fn wait_for_disconnect(dbus: &fdo::DBusProxy<'_>, name: &UniqueName<'_>) -> Result<()> {
    while dbus.name_has_owner(name.clone().into()).await? {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Ok(())
}

#[test]
#[ignore = "requires dbus-daemon and permission to bind a private Unix socket"]
fn registers_only_with_a_ready_host_and_keeps_menu_static() -> Result<()> {
    let (_bus, address) = PrivateBus::spawn()?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        tokio::time::timeout(TEST_TIMEOUT, async {
            let ctx = Context::default();
            let (notify, events) = Notify::channel(&ctx);
            let ready = Arc::new(AtomicBool::new(false));
            let (watcher, mut registrations) = host(&address, ready.clone(), None).await?;
            let error = register(connect(&address), notify.clone())
                .await
                .err()
                .expect("host not ready");
            assert!(error.is::<NoHost>());
            assert!(registrations.try_recv().is_err());
            ready.store(true, Ordering::Relaxed);

            let state = start_session(notify, &rt, {
                let address = address.clone();
                async move { connect(&address).await }
            });
            let (name, path) = registrations.recv().await.expect("registration");
            assert_eq!(path, ITEM_PATH);
            let Status::Starting { result, native } = state else {
                panic!("expected startup")
            };
            loop {
                match result.try_recv() {
                    Ok(result) => {
                        result?;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            assert!(native.is_alive());
            let item = zbus::Proxy::new(&watcher, name.as_ref(), ITEM_PATH, ITEM_INTERFACE).await?;
            let path: ObjectPath<'_> = item.get_property("Menu").await?;
            assert_eq!(path.as_str(), MENU_PATH);
            let pixmaps: Vec<(i32, i32, Vec<u8>)> = item.get_property("IconPixmap").await?;
            assert_eq!(pixmaps.len(), 1);
            let (width, height, pixels) = &pixmaps[0];
            assert_eq!(pixels.len(), (width * height * 4) as usize);
            let menu = zbus::Proxy::new(&watcher, name.as_ref(), path, MENU_INTERFACE).await?;
            // Ubuntu AppIndicators loads the shape first, then queries the remaining
            // properties. No leaf may get a structural property the second time.
            for _ in 0..3 {
                let (revision, (root, properties, children)): (
                    u32,
                    (i32, Properties, Vec<OwnedValue>),
                ) = menu
                    .call(
                        "GetLayout",
                        &(0_i32, -1_i32, vec!["type", "children-display"]),
                    )
                    .await?;
                assert_eq!((revision, root), (1, 0));
                assert_eq!(
                    <&str>::try_from(&properties["children-display"])?,
                    "submenu"
                );
                let children: Vec<_> = children
                    .into_iter()
                    .map(<(i32, Properties, Vec<OwnedValue>)>::try_from)
                    .collect::<std::result::Result<_, _>>()?;
                assert_eq!(
                    children.iter().map(|child| child.0).collect::<Vec<_>>(),
                    [1, 2]
                );
                assert!(
                    children
                        .iter()
                        .all(|(_, props, children)| props.is_empty() && children.is_empty())
                );
                let labels: Vec<(i32, Properties)> = menu
                    .call(
                        "GetGroupProperties",
                        &(vec![1_i32, 2], Vec::<String>::new()),
                    )
                    .await?;
                for ((id, props), (expected_id, label, _)) in labels.iter().zip(MENU_ITEMS) {
                    assert_eq!(*id, expected_id);
                    assert_eq!(props.len(), 1);
                    assert_eq!(<&str>::try_from(&props["label"])?, label);
                }
                assert_eq!(labels.len(), MENU_ITEMS.len());
                assert!(!menu.call::<_, _, bool>("AboutToShow", &(0_i32,)).await?);
            }
            let _: () = menu
                .call("Event", &(1_i32, "clicked", OwnedValue::from(0_i32), 0_u32))
                .await?;
            assert!(matches!(wait_for_event(&events).await?, Event::Show));
            let _: () = menu
                .call("Event", &(2_i32, "clicked", OwnedValue::from(0_i32), 0_u32))
                .await?;
            assert!(matches!(wait_for_event(&events).await?, Event::Quit));
            assert!(registrations.try_recv().is_err());
            assert!(watcher.release_name(WATCHER_NAME).await?);
            assert!(matches!(wait_for_event(&events).await?, Event::Lost));
            wait_for_disconnect(&fdo::DBusProxy::new(&watcher).await?, &name).await?;
            Ok(())
        })
        .await?
    })
}

#[test]
#[ignore = "requires dbus-daemon and permission to bind a private Unix socket"]
fn disabling_during_registration_disconnects_the_item() -> Result<()> {
    let (_bus, address) = PrivateBus::spawn()?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        tokio::time::timeout(TEST_TIMEOUT, async {
            let delay = Arc::new(tokio::sync::Notify::new());
            let (watcher, mut registrations) = host(
                &address,
                Arc::new(AtomicBool::new(true)),
                Some(delay.clone()),
            )
            .await?;
            let (notify, events) = Notify::channel(&Context::default());
            let state = start_session(notify, &rt, async move { connect(&address).await });
            let (name, _) = registrations.recv().await.expect("registration");
            let dbus = fdo::DBusProxy::new(&watcher).await?;
            assert!(dbus.name_has_owner(name.clone().into()).await?);
            drop(state);
            wait_for_disconnect(&dbus, &name).await?;
            delay.notify_one();
            assert!(events.try_recv().is_err());
            Ok(())
        })
        .await?
    })
}
