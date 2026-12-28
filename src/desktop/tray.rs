use std::sync::mpsc;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use eframe::egui::{self, Context, ViewportCommand};

const TITLE: &str = "Vulcan Token Router";
const SHOW: &str = "打开窗口";
const QUIT: &str = "退出桌面（保留转发）";
#[cfg(target_os = "linux")]
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(target_os = "linux")]
const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy)]
enum Event {
    Show,
    Quit,
    #[cfg(target_os = "linux")]
    Lost,
}

#[derive(Clone)]
struct Notify {
    ctx: Context,
    tx: mpsc::Sender<Event>,
}
impl Notify {
    fn channel(ctx: &Context) -> (Self, mpsc::Receiver<Event>) {
        let (tx, events) = mpsc::channel();
        (
            Self {
                ctx: ctx.clone(),
                tx,
            },
            events,
        )
    }

    fn send(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

#[derive(Default)]
enum Status {
    #[default]
    Off,
    #[cfg(target_os = "linux")]
    Starting {
        result: mpsc::Receiver<Result<()>>,
        native: Native,
    },
    Ready(Native),
    #[cfg(target_os = "linux")]
    Retry {
        at: Instant,
        message: String,
    },
    Failed(String),
}

impl Status {
    fn should_start(&self) -> bool {
        match self {
            Self::Off => true,
            #[cfg(target_os = "linux")]
            Self::Retry { at, .. } => Instant::now() >= *at,
            _ => false,
        }
    }

    #[cfg(target_os = "linux")]
    fn retry(reason: &str, delay: Duration) -> Self {
        Self::Retry {
            at: Instant::now() + delay,
            message: format!("{reason}将自动重连。重连前关闭窗口只会退出桌面，不停止后台转发。"),
        }
    }
}

pub(super) struct Tray {
    status: Status,
    notify: Notify,
    events: mpsc::Receiver<Event>,
    hidden: bool,
    quitting: bool,
    #[cfg(target_os = "linux")]
    last_error: Option<String>,
    #[cfg(target_os = "linux")]
    retry_interval: Duration,
}
impl Tray {
    pub fn new(ctx: &Context) -> Self {
        let (notify, events) = Notify::channel(ctx);
        #[cfg(any(windows, target_os = "macos"))]
        os::bind_events(notify.clone());
        Self {
            status: Status::Off,
            notify,
            events,
            hidden: false,
            quitting: false,
            #[cfg(target_os = "linux")]
            last_error: None,
            #[cfg(target_os = "linux")]
            retry_interval: RETRY_INTERVAL,
        }
    }

    pub fn available(&self) -> bool {
        match &self.status {
            Status::Ready(native) => native.is_alive(),
            _ => false,
        }
    }

    pub fn message(&self) -> Option<(&str, bool)> {
        match &self.status {
            #[cfg(target_os = "linux")]
            Status::Starting { .. } => Some(("正在连接系统托盘…", false)),
            #[cfg(target_os = "linux")]
            Status::Retry { message, .. } => Some((message, true)),
            Status::Failed(error) => Some((error, true)),
            _ => None,
        }
    }

    pub fn update(
        &mut self,
        ctx: &Context,
        enabled: bool,
        rt: &tokio::runtime::Runtime,
        frame: &eframe::Frame,
    ) {
        if !enabled {
            self.status = Status::Off;
            #[cfg(target_os = "linux")]
            {
                self.last_error = None;
                self.retry_interval = RETRY_INTERVAL;
            }
        } else if !self.quitting && self.status.should_start() {
            #[cfg(target_os = "linux")]
            {
                // A late callback from a previous connection must not reset the new tray.
                (self.notify, self.events) = Notify::channel(ctx);
            }
            self.status = os::start(self.notify.clone(), rt, frame);
        }
        #[cfg(target_os = "linux")]
        if let Status::Starting { result, .. } = &self.status {
            match result.try_recv() {
                Ok(Ok(())) => {
                    let Status::Starting { native, .. } = std::mem::take(&mut self.status) else {
                        unreachable!();
                    };
                    self.last_error = None;
                    self.retry_interval = RETRY_INTERVAL;
                    self.status = Status::Ready(native);
                }
                Ok(Err(error)) => {
                    let detail = format!("{error:#}");
                    if self.last_error.as_ref() != Some(&detail) {
                        eprintln!("Vulcan: 托盘启动失败：{detail}");
                        self.last_error = Some(detail);
                    }
                    self.retry(os::connection_hint(&error));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.retry("无法连接系统托盘。");
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        while let Ok(event) = self.events.try_recv() {
            if !enabled || self.quitting {
                continue;
            }
            match event {
                Event::Show => self.show(ctx),
                Event::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
                #[cfg(target_os = "linux")]
                Event::Lost => {
                    self.retry("系统托盘已断开。");
                }
            }
        }
        #[cfg(target_os = "linux")]
        if let Status::Ready(native) = &self.status
            && !native.is_alive()
        {
            self.retry("系统托盘已断开。");
        }
        if self.hidden && !self.available() && !self.quitting {
            self.show(ctx);
        }
        #[cfg(target_os = "linux")]
        if let Status::Retry { at, .. } = &self.status
            && !self.quitting
        {
            ctx.request_repaint_after(at.saturating_duration_since(Instant::now()));
        }
        if enabled
            && self.available()
            && !self.quitting
            && ctx.input(|i| i.viewport().close_requested())
        {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            #[cfg(target_os = "macos")]
            os::mac::hide();
            #[cfg(not(target_os = "macos"))]
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
        }
    }

    #[cfg(target_os = "linux")]
    fn retry(&mut self, reason: &str) {
        self.status = Status::retry(reason, self.retry_interval);
        self.retry_interval = (self.retry_interval * 2).min(MAX_RETRY_INTERVAL);
    }

    fn show(&mut self, ctx: &Context) {
        self.hidden = false;
        #[cfg(target_os = "macos")]
        os::mac::reveal();
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }
}

fn icon() -> Result<egui::IconData> {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/vulcan.png"))
        .map_err(|e| anyhow!("无法加载托盘图标：{e}"))
}

use os::Native;

#[cfg(target_os = "linux")]
#[path = "tray/linux.rs"]
mod os;

#[cfg(any(windows, target_os = "macos"))]
mod os {
    use super::*;
    use tray_icon::{
        Icon, TrayIcon, TrayIconBuilder,
        menu::{Menu, MenuEvent, MenuItem},
    };

    #[cfg(target_os = "macos")]
    pub(super) mod mac {
        use std::cell::RefCell;

        use objc2::{MainThreadMarker, rc::Weak};
        use objc2_app_kit::{NSApplication, NSView, NSWindow};
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        thread_local! {
            static WINDOW: RefCell<Weak<NSWindow>> = RefCell::new(Weak::default());
        }

        pub(super) fn register(frame: &eframe::Frame) -> anyhow::Result<()> {
            let _main = MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("不在主线程"))?;
            let handle = frame.window_handle()?;
            let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                anyhow::bail!("找不到 AppKit 窗口");
            };
            // SAFETY: The frame supplies a live NSView, borrowed on the AppKit main thread.
            let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
            let window = view
                .window()
                .ok_or_else(|| anyhow::anyhow!("找不到主窗口"))?;
            WINDOW.with(|slot| slot.replace(Weak::from_retained(&window)));
            Ok(())
        }

        pub(in crate::desktop) fn hide() {
            if let Some(main) = MainThreadMarker::new() {
                // Keep the window ordered so Dock activation can unhide it.
                NSApplication::sharedApplication(main).hide(None);
            }
        }

        pub(in crate::desktop) fn reveal() {
            // AppKit menu actions run on the main thread. Restore before asking
            // egui to repaint: a hidden/occluded window may not receive redraws.
            let Some(main) = MainThreadMarker::new() else {
                return;
            };
            if let Some(window) = WINDOW.with(|slot| slot.borrow().load()) {
                let app = NSApplication::sharedApplication(main);
                if app.isHidden() {
                    app.unhide(None);
                }
                if window.isMiniaturized() {
                    window.deminiaturize(None);
                }
                window.makeKeyAndOrderFront(None);
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
            }
        }
    }

    const SHOW_ID: &str = "vulcan-tray-show";
    const QUIT_ID: &str = "vulcan-tray-quit";

    pub(super) fn bind_events(notify: Notify) {
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| match event.id().0.as_str() {
            SHOW_ID | QUIT_ID => {
                #[cfg(target_os = "macos")]
                mac::reveal();
                notify.send(if event.id().0 == SHOW_ID {
                    Event::Show
                } else {
                    Event::Quit
                });
            }
            _ => (),
        }));
    }

    pub(super) struct Native {
        _icon: TrayIcon,
    }
    impl Native {
        pub(super) fn is_alive(&self) -> bool {
            true
        }
    }

    pub(super) fn start(_: Notify, _: &tokio::runtime::Runtime, frame: &eframe::Frame) -> Status {
        #[cfg(windows)]
        let _ = frame;
        match (|| {
            #[cfg(target_os = "macos")]
            mac::register(frame)?;
            create()
        })() {
            Ok(native) => Status::Ready(native),
            Err(error) => {
                eprintln!("Vulcan: 托盘启动失败：{error:#}");
                Status::Failed("系统托盘不可用；关闭窗口时将退出桌面。".into())
            }
        }
    }

    fn create() -> Result<Native> {
        let menu = Menu::new();
        menu.append_items(&[
            &MenuItem::with_id(SHOW_ID, SHOW, true, None),
            &MenuItem::with_id(QUIT_ID, QUIT, true, None),
        ])?;
        let image = icon()?;
        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(TITLE)
            .with_icon(Icon::from_rgba(image.rgba, image.width, image.height)?)
            .build()?;
        Ok(Native { _icon: tray })
    }
}
