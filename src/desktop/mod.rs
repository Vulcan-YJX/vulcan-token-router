mod api;
mod fonts;
mod pages;
mod preferences;
mod snippets;
mod takeover;
mod tray;
mod usage_widgets;

use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::Result;
use eframe::egui::{self, Color32, Context, RichText, Ui, Vec2};

use crate::{config::Client, platform, pricing::Pricing};
use api::{Dashboard, Done, Filter, Operation, Usage};
use preferences::Preferences;

pub(super) const ACCENT: Color32 = Color32::from_rgb(222, 164, 151);
pub(super) const ACTION: Color32 = Color32::from_rgb(249, 137, 66);
pub(super) const MUTED: Color32 = Color32::from_rgb(187, 167, 162);
pub(super) const WARN: Color32 = Color32::from_rgb(255, 146, 145);
const USAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const BG: Color32 = Color32::from_rgb(19, 16, 17);
const NAV: Color32 = Color32::from_rgb(12, 10, 11);
const CARD: Color32 = Color32::from_rgb(30, 24, 26);
const EDGE: Color32 = Color32::from_rgb(67, 47, 50);
const INK: Color32 = Color32::from_rgb(247, 233, 228);

// The custom panels use a fixed dark palette. Native widgets and floating
// surfaces must use that same palette even when the OS reports light mode.
fn install_theme(ctx: &Context) {
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    let mut v = egui::Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = CARD;
    v.extreme_bg_color = NAV;
    v.faint_bg_color = CARD;
    v.selection.bg_fill = Color32::from_rgb(83, 48, 42);
    v.selection.stroke = egui::Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACTION;
    v.window_stroke = egui::Stroke::new(1.0, EDGE);
    v.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, EDGE);
    for (widgets, fill, stroke) in [
        (&mut v.widgets.inactive, Color32::from_rgb(38, 29, 32), EDGE),
        (
            &mut v.widgets.hovered,
            Color32::from_rgb(56, 38, 39),
            ACCENT,
        ),
        (&mut v.widgets.active, Color32::from_rgb(71, 43, 36), ACTION),
        (&mut v.widgets.open, Color32::from_rgb(50, 34, 36), ACCENT),
    ] {
        widgets.bg_fill = fill;
        widgets.weak_bg_fill = fill;
        widgets.bg_stroke = egui::Stroke::new(1.0, stroke);
        widgets.fg_stroke.color = if stroke == ACTION { ACTION } else { INK };
        widgets.corner_radius = 7.into();
    }
    v.override_text_color = Some(INK);
    style.visuals = v;
    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.set_theme(egui::Theme::Dark);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Usage,
    Upstreams,
    Routes,
    Clients,
    Background,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Usage => "用量账本",
            Self::Upstreams => "上游供应商",
            Self::Routes => "模型路由",
            Self::Clients => "客户端接入",
            Self::Background => "后台设置",
        }
    }
    fn nav_caption(self) -> &'static str {
        match self {
            Self::Usage => "请求、费用与计价规则",
            Self::Upstreams => "接口与默认模型",
            Self::Routes => "模型卡片",
            Self::Clients => "扩展与自动接入",
            Self::Background => "服务、托盘与自启",
        }
    }
    fn description(self) -> &'static str {
        match self {
            Self::Usage => "查看本机转发请求、Token 用量和费用估算。",
            Self::Upstreams => "配置上游接口和凭据，并发现可用模型。",
            Self::Routes => "点击卡头勾选模型，调整输出上限和推理强度后点击应用。",
            Self::Clients => "用开关管理本机客户端配置，不必复制地址或密钥。",
            Self::Background => "管理本机转发服务、窗口关闭行为和当前用户的登录自启动。",
        }
    }
}

struct Desktop {
    port: u16,
    dir: PathBuf,
    runtime: tokio::runtime::Runtime,
    preferences: Preferences,
    tray: tray::Tray,
    pending: Option<mpsc::Receiver<Result<Done>>>,
    dashboard: Option<Dashboard>,
    pricing: Option<Pricing>,
    usage: Option<(Usage, Filter)>,
    next_usage_refresh: Instant,
    filter: Filter,
    use_report_detail: Option<usize>,
    page: Page,
    show_pricing: bool,
    upstream_editor: Option<pages::UpstreamDraft>,
    confirm: Option<pages::Confirm>,
    selected_models: api::ModelSelection,
    default_model: Option<api::ModelKey>,
    model_reasoning: Vec<api::ModelReasoning>,
    launch_pending: Option<preferences::LaunchProfile>,
    applied_launch: bool,
    model_card_search: String,
    selected_clients: std::collections::HashSet<Client>,
    show_client_details: bool,
    client: Client,
    client_status: Option<(Client, Result<takeover::Status>)>,
    note: Option<(bool, String)>,
}
impl Desktop {
    fn new(
        ctx: &Context,
        port: u16,
        dir: PathBuf,
        runtime: tokio::runtime::Runtime,
        preferences: Result<Preferences>,
    ) -> Self {
        let (preferences, preference_note) = match preferences {
            Ok(prefs) => (prefs, None),
            Err(e) => (Preferences::default(), Some((true, format!("{e:#}")))),
        };
        fonts::install(ctx);
        install_theme(ctx);
        let launch = preferences.launch.clone();
        let applied_launch = has_applied_clients(&dir);
        let mut app = Self {
            port,
            dir,
            runtime,
            preferences,
            tray: tray::Tray::new(ctx),
            pending: None,
            dashboard: None,
            pricing: None,
            usage: None,
            next_usage_refresh: Instant::now() + USAGE_REFRESH_INTERVAL,
            filter: Filter::default(),
            use_report_detail: None,
            page: Page::Usage,
            show_pricing: false,
            upstream_editor: None,
            confirm: None,
            selected_models: launch.models,
            default_model: launch.default_model,
            model_reasoning: launch.reasoning,
            launch_pending: None,
            applied_launch,
            model_card_search: String::new(),
            selected_clients: launch
                .clients
                .iter()
                .map(|(client, _)| *client)
                .filter(|c| *c != Client::Generic)
                .collect(),
            show_client_details: false,
            client: Client::Vscode,
            client_status: None,
            note: None,
        };
        app.run(ctx, Operation::Start(app.filter.clone()));
        app.note = preference_note;
        app
    }
    fn run(&mut self, ctx: &Context, op: Operation) {
        if self.pending.is_some() {
            return;
        }
        if let Operation::StartClients(profile) = &op {
            self.launch_pending = Some(profile.clone());
        }
        if matches!(&op, Operation::Usage(_) | Operation::Start(_)) {
            self.next_usage_refresh = Instant::now() + USAGE_REFRESH_INTERVAL;
        }
        self.note = None;
        let (tx, rx) = mpsc::channel();
        let (ctx, dir, port) = (ctx.clone(), self.dir.clone(), self.port);
        self.runtime.spawn(async move {
            let _ = tx.send(api::perform(op, port, dir).await);
            ctx.request_repaint();
        });
        self.pending = Some(rx);
    }
    fn refresh_usage_if_due(&mut self, ctx: &Context) {
        if self.page != Page::Usage
            || self.show_pricing
            || self.pending.is_some()
            || self.confirm.is_some()
        {
            return;
        }
        let Some((_, applied)) = &self.usage else {
            return;
        };
        let remaining = self
            .next_usage_refresh
            .saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // Refresh the displayed query, not unapplied edits in the filter controls.
            self.run(ctx, Operation::Usage(applied.clone()));
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(remaining);
        }
    }
    fn receive(&mut self) {
        let Some(rx) = self.pending.as_ref() else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("后台操作异常终止")),
        };
        self.pending = None;
        let launch = self.launch_pending.take();
        match result {
            Ok(Done::ClientState(client, status, note)) => {
                self.applied_launch = has_applied_clients(&self.dir);
                self.client_status = Some((client, status));
                self.note = note.map(|r| match r {
                    Ok(message) => (false, message.into()),
                    Err(error) => (true, format!("{error:#}")),
                });
            }
            Ok(Done::ClientsStarted(dashboard, failed, report)) => {
                self.dashboard = Some(dashboard);
                self.client_status = None;
                self.applied_launch = has_applied_clients(&self.dir);
                self.note = Some((failed, report));
                if !failed && let Some(launch) = launch {
                    self.preferences.launch = launch;
                    if let Err(error) = self.preferences.save(&self.dir) {
                        let (_, report) = self.note.take().unwrap_or_default();
                        self.note =
                            Some((true, format!("{report}\n无法保存自启动方案：{error:#}")));
                    }
                }
            }
            Ok(Done::Started(state, filter)) => {
                let (dashboard, pricing, usage) = *state;
                self.dashboard = Some(dashboard);
                self.pricing = Some(pricing);
                self.usage = Some((usage, filter));
            }
            Ok(Done::Dashboard(state, note)) => {
                self.dashboard = Some(state);
                self.upstream_editor = None;
                self.note = note.map(|message| (false, message));
            }
            Ok(Done::Usage(usage, filter)) => {
                self.usage = Some((usage, filter));
                self.use_report_detail = None;
            }
            Ok(Done::Pricing(pricing, reloaded)) => {
                if reloaded && pricing.error.is_none() {
                    self.note = Some((false, format!("已加载 {} 条计价规则", pricing.rules.len())));
                }
                self.pricing = Some(pricing);
            }
            Ok(Done::PricesSynced(dashboard, (_, model), result)) => {
                let prefix = if let Some(dashboard) = dashboard {
                    self.dashboard = Some(dashboard);
                    self.upstream_editor = None;
                    "上游设置已保存。"
                } else {
                    ""
                };
                self.note = Some(match result {
                    Ok(sync) => {
                        self.pricing = Some(sync.pricing);
                        if !sync.queried {
                            (
                                false,
                                format!("{prefix}默认模型 {model} 已有有效报价，无需查询上游。"),
                            )
                        } else if sync.priced {
                            (
                                false,
                                format!(
                                    "{prefix}已查询上游模型列表并导入 {} 条计价规则。",
                                    sync.added
                                ),
                            )
                        } else {
                            (
                                true,
                                format!(
                                    "{prefix}已导入 {} 条计价规则；默认模型 {model} 仍无有效报价，请检查或手动补充 pricing.json。",
                                    sync.added
                                ),
                            )
                        }
                    }
                    Err(error) => (
                        true,
                        format!(
                            "{prefix}同步 {model} 的价格失败：{error:#}。可重试或手动补充 pricing.json。"
                        ),
                    ),
                });
            }
            Ok(Done::Stopped) => {
                self.dashboard = None;
                self.pricing = None;
                self.usage = None;
                self.note = Some((false, "后台已停止。可在此重新启动。".into()));
            }
            Err(e) => self.note = Some((true, format!("{e:#}"))),
        }
        if let Some(dashboard) = &self.dashboard {
            self.selected_models.retain(|(id, model)| {
                dashboard
                    .settings
                    .actual(id)
                    .is_some_and(|u| u.models.contains(model))
            });
            if self
                .default_model
                .as_ref()
                .is_some_and(|key| !self.selected_models.contains(key))
            {
                self.default_model = None;
            }
        }
    }
    fn select_page(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            if page == Page::Clients {
                self.client_status = None;
            }
            if !self.note.as_ref().is_some_and(|(is_error, _)| *is_error) {
                self.note = None;
            }
        }
    }
}
impl eframe::App for Desktop {
    fn update(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.tray
            .update(ctx, self.preferences.close_to_tray, &self.runtime, frame);
        self.receive();
        egui::SidePanel::left("navigation")
            .exact_width(204.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(NAV)
                    .stroke(egui::Stroke::new(1.0, EDGE))
                    .inner_margin(16),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(5.0);
                ui.label(RichText::new("VULCAN").size(27.0).strong().color(ACCENT));
                ui.label(
                    RichText::new(concat!("TOKEN ROUTER  v", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .monospace()
                        .color(MUTED),
                );
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(9.0);
                ui.label(RichText::new("工作台").size(11.0).color(MUTED));
                for (i, page) in [
                    Page::Upstreams,
                    Page::Routes,
                    Page::Clients,
                    Page::Background,
                    Page::Usage,
                ]
                .into_iter()
                .enumerate()
                {
                    if nav_item(ui, i, page, self.page == page).clicked() {
                        self.select_page(page);
                    }
                }
                ui.add_space((ui.available_height() - 60.0).max(6.0));
                let (status, color) = if self.dashboard.is_some() {
                    ("本机后台运行中", ACTION)
                } else if self.pending.is_some() {
                    ("正在连接后台", ACCENT)
                } else {
                    ("后台未连接", WARN)
                };
                egui::Frame::new()
                    .fill(CARD)
                    .stroke(egui::Stroke::new(1.0, EDGE))
                    .inner_margin(10)
                    .corner_radius(8)
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let (dot, _) =
                                ui.allocate_exact_size(egui::vec2(8.0, 12.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.0, color);
                            ui.label(RichText::new(status).size(12.0).color(INK));
                        });
                        ui.label(
                            RichText::new(format!("127.0.0.1:{}", self.port))
                                .size(11.0)
                                .monospace()
                                .color(MUTED),
                        );
                    });
            });
        let mut op = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BG).inner_margin(24))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.page.title()).size(28.0).strong().color(ACCENT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.pending.is_some() {
                            ui.spinner();
                            ui.label(RichText::new("处理中").color(MUTED));
                        }
                    });
                });
                ui.label(RichText::new(self.page.description()).color(MUTED));
                if let Some((error, note)) = &self.note {
                    ui.label(RichText::new(note).color(if *error { WARN } else { ACCENT }));
                }
                ui.add_space(8.0);
                if self.page == Page::Usage && self.dashboard.is_some() {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.show_pricing, false, "用量统计");
                        ui.selectable_value(&mut self.show_pricing, true, "计价规则");
                    });
                    ui.separator();
                }
                egui::ScrollArea::vertical()
                    .id_salt((self.page.title(), self.page == Page::Usage && self.show_pricing))
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_enabled_ui(self.pending.is_none(), |ui| {
                            if self.dashboard.is_some() || matches!(self.page, Page::Clients | Page::Background) {
                                op = match self.page {
                                    Page::Usage if self.show_pricing => self.pricing_page(ui),
                                    Page::Usage => self.usage_page(ui),
                                    Page::Upstreams => self.upstreams_page(ui),
                                    Page::Routes => self.routes_page(ui),
                                    Page::Clients => self.clients_page(ui),
                                    Page::Background => self.background_page(ui),
                                };
                            } else if self.pending.is_none() {
                                card(ui, |ui| {
                                    ui.heading("未连接后台");
                                    ui.label("检查端口和数据目录后，可再次启动或连接后台服务。");
                                    if ui.button("启动 / 连接后台").clicked() {
                                        op = Some(Operation::Start(Filter::default()));
                                    }
                                    if ui.button("打开数据目录").clicked() {
                                        self.open_dir();
                                    }
                                    if ui.button("停止已有后台").clicked() {
                                        self.confirm = Some(pages::Confirm {
                                            title: "停止后台？".into(),
                                            description: "仅停止使用当前端口和数据目录的 Vulcan 后台。",
                                            action: Operation::Stop,
                                        });
                                    }
                                });
                            }
                        });
                    });
            });
        if let Some(confirm) = self.confirm.take() {
            let dialog = egui::Modal::new(egui::Id::new("confirmation")).show(ctx, |ui| {
                ui.set_max_width(420.0);
                ui.heading(&confirm.title);
                ui.label(confirm.description);
                ui.horizontal(|ui| {
                    let yes = ui.button(RichText::new("确认").color(WARN)).clicked();
                    let cancel = ui.button("取消").clicked();
                    (yes, cancel)
                })
                .inner
            });
            if dialog.inner.0 {
                op = Some(confirm.action);
            } else if !dialog.inner.1 && !dialog.should_close() {
                self.confirm = Some(confirm);
            }
        }
        if let Some(op) = op {
            self.run(ctx, op);
        } else {
            self.refresh_usage_if_due(ctx);
        }
    }
}
impl Desktop {
    fn open_dir(&mut self) {
        if let Err(err) = platform::open_data_dir(&self.dir) {
            self.note = Some((true, format!("{err:#}")));
        }
    }
}

fn nav_item(ui: &mut Ui, index: usize, page: Page, active: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 43.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            active,
            page.title(),
        )
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let background = if active {
            Color32::from_rgb(53, 33, 33)
        } else if response.hovered() || response.has_focus() {
            CARD
        } else {
            NAV
        };
        painter.rect(
            rect,
            7.0,
            background,
            if response.has_focus() {
                egui::Stroke::new(1.0, ACCENT)
            } else {
                egui::Stroke::NONE
            },
            egui::StrokeKind::Inside,
        );
        if active {
            painter.rect_filled(
                egui::Rect::from_min_size(
                    rect.left_top() + egui::vec2(0.0, 8.0),
                    egui::vec2(3.0, rect.height() - 16.0),
                ),
                2.0,
                ACTION,
            );
        }
        painter.text(
            rect.left_top() + egui::vec2(11.0, 9.0),
            egui::Align2::LEFT_TOP,
            format!("{:02}", index + 1),
            egui::FontId::monospace(11.0),
            if active { ACTION } else { MUTED },
        );
        painter.text(
            rect.left_top() + egui::vec2(35.0, 6.0),
            egui::Align2::LEFT_TOP,
            page.title(),
            egui::FontId::proportional(15.0),
            if active { ACCENT } else { INK },
        );
        painter.text(
            rect.left_top() + egui::vec2(35.0, 25.0),
            egui::Align2::LEFT_TOP,
            page.nav_caption(),
            egui::FontId::proportional(10.5),
            MUTED,
        );
    }
    response
}

fn card<R>(ui: &mut Ui, inner: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, EDGE))
        .corner_radius(10)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            inner(ui)
        })
        .inner
}

fn has_applied_clients(dir: &std::path::Path) -> bool {
    Client::ALL
        .into_iter()
        .filter(|c| *c != Client::Generic)
        .any(|client| {
            matches!(
                takeover::status(dir, client),
                Ok(takeover::Status::Managed {
                    health: takeover::Health::Applied,
                    ..
                })
            )
        })
}

pub async fn run_login_profile(port: u16, dir: PathBuf) -> Result<()> {
    let profile = Preferences::load(&dir)?.launch;
    if profile.clients.is_empty() || profile.models.is_empty() {
        return Ok(());
    }
    if let Done::ClientsStarted(_, true, report) =
        api::perform(Operation::StartClients(profile), port, dir).await?
    {
        anyhow::bail!("登录自启动接入未全部完成：\n{report}");
    }
    Ok(())
}

pub fn run(port: u16, dir: PathBuf, runtime: tokio::runtime::Runtime) -> Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/vulcan.png"))?;
    let preferences = Preferences::load(&dir);
    let options = eframe::NativeOptions {
        #[cfg(target_os = "linux")]
        event_loop_builder: if preferences.as_ref().is_ok_and(|p| p.close_to_tray)
            && std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        {
            // Winit cannot hide a native Wayland window. Use XWayland if available.
            Some(Box::new(|builder| {
                use winit::platform::x11::EventLoopBuilderExtX11;
                builder.with_x11();
            }))
        } else {
            None
        },
        viewport: egui::ViewportBuilder::default()
            .with_icon(icon)
            .with_inner_size([1140.0, 750.0])
            .with_min_inner_size([820.0, 565.0]),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Vulcan Token Router",
        options,
        Box::new(move |cc| {
            Ok(Box::new(Desktop::new(
                &cc.egui_ctx,
                port,
                dir,
                runtime,
                preferences,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("无法打开桌面窗口：{e}"))
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    #[test]
    fn desktop_palette_survives_system_appearance_changes() {
        let ctx = Context::default();
        install_theme(&ctx);
        for system_theme in [egui::Theme::Light, egui::Theme::Dark, egui::Theme::Light] {
            let _ = ctx.run(
                egui::RawInput {
                    system_theme: Some(system_theme),
                    ..Default::default()
                },
                |ctx| {
                    assert_eq!(ctx.theme(), egui::Theme::Dark);
                    let style = ctx.style();
                    let v = &style.visuals;
                    assert_eq!(v.panel_fill, BG);
                    assert_eq!(v.window_fill, CARD);
                    assert_eq!(v.extreme_bg_color, NAV);
                    assert_eq!(v.override_text_color, Some(INK));
                    assert_eq!(v.widgets.inactive.bg_fill, Color32::from_rgb(38, 29, 32));
                    assert_eq!(v.widgets.inactive.weak_bg_fill, v.widgets.inactive.bg_fill);
                    assert_eq!(v.widgets.inactive.fg_stroke.color, INK);
                },
            );
        }
    }
}
