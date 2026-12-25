use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, FixedOffset, Utc};
use eframe::egui::{self, ComboBox, RichText, TextEdit, Ui};

use super::{
    ACCENT, ACTION, Desktop, INK, MUTED, NAV, Page, WARN,
    api::{ByModel, Operation, UsageRow},
    card,
    snippets::{WIRES, client_name, wire_name},
    takeover::{Health, Status},
};
use crate::{
    config::{Client, Route, Settings, Upstream, Wire},
    pricing,
};

pub(super) struct Confirm {
    pub title: String,
    pub description: &'static str,
    pub action: Operation,
}
pub(super) struct UpstreamDraft {
    id: String,
    name: String,
    base_url: String,
    key: String,
    clear_key: bool,
    protocols: [bool; 3],
    request_chat_usage: bool,
    default_model: String,
    model_search: String,
}
impl UpstreamDraft {
    fn new(source: Option<&Upstream>) -> Self {
        if let Some(u) = source {
            Self {
                id: u.id.clone(),
                name: u.name.clone(),
                base_url: u.base_url.clone(),
                key: String::new(),
                clear_key: false,
                protocols: WIRES.map(|w| u.protocols.contains(&w)),
                request_chat_usage: u.request_chat_usage,
                default_model: u.default_model.clone().unwrap_or_default(),
                model_search: String::new(),
            }
        } else {
            Self {
                id: uuid::Uuid::new_v4().to_string(),
                name: String::new(),
                base_url: String::new(),
                key: String::new(),
                clear_key: false,
                protocols: [true, false, false],
                request_chat_usage: false,
                default_model: String::new(),
                model_search: String::new(),
            }
        }
    }
}
const MODEL_CARD_GAP: f32 = 10.0;

fn model_grid(available: f32) -> (usize, f32) {
    let available = available.max(0.0);
    let columns = (((available + MODEL_CARD_GAP) / (200.0 + MODEL_CARD_GAP)) as usize).clamp(1, 4);
    let width = (available - (columns - 1) as f32 * MODEL_CARD_GAP) / columns as f32;
    (columns, width)
}

const MODEL_CHECK_SIZE: f32 = 18.0;

fn model_card_inset(width: f32) -> f32 {
    (width * 0.06).clamp(4.0, 14.0)
}

fn model_card_text(
    ui: &Ui,
    width: f32,
    model: &str,
    selected: bool,
) -> std::sync::Arc<egui::Galley> {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let color = if selected { ACCENT } else { INK };
    let mut job = egui::text::LayoutJob::simple_singleline(model.to_owned(), font, color);
    job.wrap.max_width = (width - 2.0 * model_card_inset(width) - MODEL_CHECK_SIZE - 8.0).max(0.0);
    job.wrap.max_rows = 2;
    job.wrap.break_anywhere = true;
    ui.painter().layout_job(job)
}

fn model_card(
    ui: &mut Ui,
    size: egui::Vec2,
    model: &str,
    selected: bool,
    galley: std::sync::Arc<egui::Galley>,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), selected, model)
    });
    let painter = ui.painter();
    let focused = response.hovered() || response.has_focus();
    painter.rect(
        rect,
        8.0,
        super::CARD.gamma_multiply(if selected {
            1.35
        } else if focused {
            1.18
        } else {
            1.0
        }),
        egui::Stroke::new(
            1.0,
            if selected {
                ACTION
            } else if focused {
                ACCENT
            } else {
                super::EDGE
            },
        ),
        egui::StrokeKind::Inside,
    );

    let inset = model_card_inset(rect.width());
    let box_size = MODEL_CHECK_SIZE;
    if rect.width() >= 2.0 * inset + box_size {
        let check = egui::Rect::from_center_size(
            egui::pos2(rect.right() - inset - box_size / 2.0, rect.center().y),
            egui::Vec2::splat(box_size),
        );
        painter.rect(
            check,
            4.0,
            if selected { ACTION } else { super::CARD },
            egui::Stroke::new(1.0, if selected { ACTION } else { MUTED }),
            egui::StrokeKind::Inside,
        );
        if selected {
            let origin = check.min;
            painter.add(egui::Shape::line(
                vec![
                    origin + egui::vec2(4.5, 9.0),
                    origin + egui::vec2(7.5, 12.0),
                    origin + egui::vec2(13.5, 6.0),
                ],
                egui::Stroke::new(2.0, super::CARD),
            ));
        }

        let text_left = rect.left() + inset;
        let text_rect = egui::Rect::from_min_max(
            egui::pos2(text_left, rect.top()),
            egui::pos2(check.left() - 8.0, rect.bottom()),
        );
        if text_rect.width() > 0.0 {
            painter.with_clip_rect(text_rect).galley(
                egui::pos2(text_left, rect.center().y - galley.size().y / 2.0),
                galley,
                if selected { ACCENT } else { INK },
            );
        }
    }
    response
}

fn discovered_models<'a>(models: &'a [String], search: &str) -> Vec<&'a str> {
    let search = search.trim().to_lowercase();
    models
        .iter()
        .map(String::as_str)
        .filter(|m| search.is_empty() || m.to_lowercase().contains(&search))
        .collect()
}

fn routed_models<'a>(cfg: &'a Settings, template: &Route) -> HashSet<&'a str> {
    cfg.routes
        .iter()
        .filter(|r| {
            r.client == template.client
                && r.upstream == template.upstream
                && r.wire == template.wire
        })
        .map(|r| r.model.as_str())
        .collect()
}

pub(super) fn batch_routes(
    cfg: &Settings,
    template: &Route,
    upstream: &Upstream,
    selected: &HashSet<String>,
) -> Vec<Route> {
    let mut models = routed_models(cfg, template);
    let mut aliases: HashSet<_> = cfg
        .routes
        .iter()
        .filter(|r| r.client == template.client)
        .map(|r| r.alias.to_ascii_lowercase())
        .collect();
    let mut routes = Vec::new();
    for m in &upstream.models {
        if !selected.contains(m) || !models.insert(m) {
            continue;
        }
        let mut stem = String::new();
        for c in m.chars() {
            if c.is_ascii_alphanumeric() {
                stem.push(c.to_ascii_lowercase());
            } else if !stem.is_empty() && !stem.ends_with('-') {
                stem.push('-');
            }
        }
        let stem = stem.trim_end_matches('-');
        let stem = if stem.is_empty() { "model" } else { stem };
        // Avoid Claude Code's built-in model names (such as opus and sonnet).
        let stem = if template.client == Client::ClaudeCode {
            format!("vulcan-{stem}")
        } else {
            stem.to_owned()
        };
        let mut index = 1;
        let alias = loop {
            let suffix = if index == 1 {
                String::new()
            } else {
                format!("-{index}")
            };
            let cut = stem.len().min(96 - suffix.len());
            let candidate = format!("{}{suffix}", stem[..cut].trim_end_matches('-'));
            if aliases.insert(candidate.clone()) {
                break candidate;
            }
            index += 1;
        };
        let name = m.trim();
        routes.push(Route {
            alias,
            model: m.clone(),
            display_name: name[..name.floor_char_boundary(100)].trim_end().into(),
            ..template.clone()
        });
    }
    routes
}

fn subtitle(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(18.0).strong().color(ACCENT));
}
fn field(ui: &mut Ui, label: &str, text: &mut String, hint: &str, limit: usize, password: bool) {
    ui.label(label);
    ui.add(
        TextEdit::singleline(text)
            .hint_text(hint)
            .char_limit(limit)
            .password(password)
            .desired_width(410.0),
    );
}
fn outline(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(MUTED));
}
fn action_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).strong().color(NAV)).fill(ACTION)
}
fn primary(ui: &mut Ui, text: &str) -> bool {
    ui.add(action_button(text)).clicked()
}

fn toggle(ui: &mut Ui, label: &str, on: bool, enabled: bool) -> bool {
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(46.0, 26.0), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, on, label)
        });
        let response =
            response.on_hover_text(format!("{}：{}", label, if on { "开启" } else { "关闭" }));
        if ui.is_rect_visible(rect) {
            let t = ui.ctx().animate_bool(response.id, on);
            let rail = if on {
                ACTION
            } else {
                ui.visuals().widgets.inactive.bg_fill
            };
            let edge = if response.hovered() || response.has_focus() {
                ACCENT
            } else {
                ui.visuals().widgets.inactive.bg_stroke.color
            };
            ui.painter().rect(
                rect,
                13.0,
                rail,
                egui::Stroke::new(1.0, edge),
                egui::StrokeKind::Inside,
            );
            let x = egui::lerp(rect.left() + 13.0..=rect.right() - 13.0, t);
            ui.painter().circle_filled(
                egui::pos2(x, rect.center().y),
                8.0,
                if on { NAV } else { INK },
            );
        }
        response.clicked()
    })
    .inner
}

impl Desktop {
    pub(super) fn upstreams_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        let data = self.dashboard.as_ref()?;
        let cfg = &data.settings;
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if primary(ui, "添加上游") {
                self.upstream_editor = Some(UpstreamDraft::new(None));
            }
            if ui.button("刷新配置").clicked() {
                action = Some(Operation::Dashboard);
            }
        });
        if let Some(d) = &mut self.upstream_editor {
            let original = cfg.actual(&d.id);
            let mut cancel = false;
            card(ui, |ui| {
                subtitle(
                    ui,
                    if original.is_some() {
                        "编辑上游"
                    } else {
                        "添加上游"
                    },
                );
                field(ui, "上游名称", &mut d.name, "例如：我的供应商", 100, false);
                field(
                    ui,
                    "Base URL",
                    &mut d.base_url,
                    "https://gateway.example/v1",
                    2048,
                    false,
                );
                field(ui, "API Key", &mut d.key, "留空保留原值", 4096, true);
                if original.is_some_and(|u| data.keyed.contains(&u.id)) {
                    ui.checkbox(&mut d.clear_key, "清除已保存的密钥");
                }
                ui.label("上游实际提供的协议");
                ui.horizontal_wrapped(|ui| {
                    for (i, w) in WIRES.into_iter().enumerate() {
                        if ui.checkbox(&mut d.protocols[i], wire_name(w)).changed()
                            && d.protocols[i]
                        {
                            if w == Wire::Messages {
                                d.protocols[0] = false;
                                d.protocols[1] = false;
                            } else {
                                d.protocols[2] = false;
                            }
                        }
                    }
                });
                ui.add_enabled_ui(d.protocols[0], |ui| {
                    ui.checkbox(
                        &mut d.request_chat_usage,
                        "为 Chat 流式请求注入用量选项（仅上游支持时开启）",
                    );
                });
                outline(
                    ui,
                    "Base URL 是接口前缀，不含具体接口名；Messages 请单独建立上游。",
                );
                ui.separator();
                if data.upstream_default_models {
                    field(
                        ui,
                        "默认模型（可选）",
                        &mut d.default_model,
                        "留空表示不指定，可手动填写模型 ID",
                        256,
                        false,
                    );
                    if let Some(u) = original.filter(|u| {
                        u.base_url == d.base_url.trim()
                            && WIRES.map(|w| u.protocols.contains(&w)) == d.protocols
                            && !u.models.is_empty()
                    }) {
                        ComboBox::from_id_salt("upstream-default-model")
                            .selected_text("从已发现模型中选择")
                            .height(250.0)
                            .show_ui(ui, |ui| {
                                ui.add(
                                    TextEdit::singleline(&mut d.model_search)
                                        .hint_text("搜索模型 ID"),
                                );
                                let query = d.model_search.to_lowercase();
                                for model in u
                                    .models
                                    .iter()
                                    .filter(|m| m.to_lowercase().contains(&query))
                                    .take(150)
                                {
                                    ui.selectable_value(&mut d.default_model, model.clone(), model);
                                }
                            });
                    }
                    if !d.default_model.is_empty() && ui.button("清除默认模型").clicked() {
                        d.default_model.clear();
                    }
                    outline(
                        ui,
                        "新建路由时优先填入此模型，不改动已有路由或已启用的客户端。",
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "旧后台不支持上游默认模型。请在后台设置停止旧进程，再启动新版。",
                        )
                        .color(WARN),
                    );
                }
                ui.horizontal(|ui| {
                    if primary(ui, "保存上游") {
                        let mut next = cfg.clone();
                        let base_url = d.base_url.trim().to_owned();
                        let protocols: Vec<_> = WIRES
                            .into_iter()
                            .enumerate()
                            .filter_map(|(i, w)| d.protocols[i].then_some(w))
                            .collect();
                        let models = original
                            .filter(|u| u.base_url == base_url && u.protocols == protocols)
                            .map(|u| u.models.clone())
                            .unwrap_or_default();
                        let api_key = if d.clear_key {
                            Some(String::new())
                        } else if d.key.trim().is_empty() {
                            None
                        } else {
                            Some(d.key.trim().to_owned())
                        };
                        let u = Upstream {
                            id: d.id.clone(),
                            name: d.name.trim().to_owned(),
                            base_url,
                            api_key,
                            models,
                            default_model: (!d.default_model.trim().is_empty())
                                .then(|| d.default_model.trim().to_owned()),
                            request_chat_usage: d.protocols[0] && d.request_chat_usage,
                            protocols,
                        };
                        if let Some(previous) = next.upstreams.iter_mut().find(|p| p.id == u.id) {
                            *previous = u;
                        } else {
                            next.upstreams.push(u);
                        }
                        action = Some(Operation::Save(next));
                    }
                    cancel = ui.button("取消").clicked();
                });
            });
            if cancel {
                self.upstream_editor = None;
            }
            return action;
        }
        if cfg.upstreams.is_empty() {
            card(ui, |ui| {
                subtitle(ui, "暂无上游");
                outline(ui, "添加 API 供应商或本机推理服务，然后获取可用模型。");
            });
        }
        for u in &cfg.upstreams {
            ui.push_id(&u.id, |ui| {
                card(ui, |ui| {
                    subtitle(ui, &u.name);
                    ui.label(RichText::new(&u.base_url).monospace());
                    outline(
                        ui,
                        &format!(
                            "{}  ·  {}  ·  {} 个模型",
                            u.protocols
                                .iter()
                                .map(|&w| wire_name(w))
                                .collect::<Vec<_>>()
                                .join(" / "),
                            if data.keyed.contains(&u.id) {
                                "已配置密钥"
                            } else {
                                "无密钥"
                            },
                            u.models.len()
                        ),
                    );
                    if let Some(model) = &u.default_model {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("默认模型").color(ACCENT));
                            ui.monospace(model);
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        if primary(ui, "获取模型") {
                            action = Some(Operation::Fetch(cfg.clone(), u.id.clone()));
                        }
                        if ui.button("编辑").clicked() {
                            self.upstream_editor = Some(UpstreamDraft::new(Some(u)));
                        }
                        if ui.button("复制上游 ID").clicked() {
                            ui.ctx().copy_text(u.id.clone());
                            self.note = Some((false, "已复制上游 ID".into()));
                        }
                        if ui.button(RichText::new("删除").color(WARN)).clicked() {
                            let mut next = cfg.clone();
                            next.upstreams.retain(|p| p.id != u.id);
                            next.routes.retain(|p| p.upstream != u.id);
                            self.confirm = Some(Confirm {
                                title: format!("删除上游 {}？", u.name),
                                description: "关联路由也会删除。pricing.json 和历史账本不会改动。",
                                action: Operation::Save(next),
                            });
                        }
                    });
                    egui::CollapsingHeader::new(format!("上游 ID：{}", u.id)).show(ui, |ui| {
                        if u.models.is_empty() {
                            outline(ui, "尚无已发现模型。可在路由中手动填写模型 ID。");
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("discovered")
                            .max_height(245.0)
                            .show_rows(ui, 21.0, u.models.len(), |ui, range| {
                                for index in range {
                                    ui.label(RichText::new(&u.models[index]).monospace());
                                }
                            });
                    });
                })
            });
        }
        action
    }

    pub(super) fn routes_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        let cfg = &self.dashboard.as_ref()?.settings;
        if cfg.upstreams.iter().all(|u| u.models.is_empty()) {
            card(ui, |ui| {
                outline(ui, "暂无模型。请先配置上游供应商并获取模型。");
                if primary(ui, "前往上游供应商") {
                    self.select_page(Page::Upstreams);
                }
            });
            return None;
        }
        self.selected_models
            .retain(|(id, model)| cfg.actual(id).is_some_and(|u| u.models.contains(model)));
        ui.horizontal_wrapped(|ui| {
            subtitle(ui, "模型卡片");
            ui.label(format!("已选择 {} 个模型", self.selected_models.len()));
            if ui.button("清空选择").clicked() {
                self.selected_models.clear();
            }
        });
        ui.add(TextEdit::singleline(&mut self.model_card_search).hint_text("搜索模型 ID"));
        outline(
            ui,
            "点击卡片多选，再到「客户端接入」勾选客户端并一键启动。每个客户端只接入协议兼容的已选模型。",
        );
        let (columns, width) = model_grid(ui.available_width());
        let mut has_matches = false;
        for upstream in cfg.upstreams.iter().filter(|u| !u.models.is_empty()) {
            let models = discovered_models(&upstream.models, &self.model_card_search);
            if models.is_empty() {
                continue;
            }
            has_matches = true;
            ui.add_space(10.0);
            let protocols = upstream
                .protocols
                .iter()
                .copied()
                .map(wire_name)
                .collect::<Vec<_>>()
                .join(" / ");
            subtitle(ui, &format!("{} · {} 个模型", upstream.name, models.len()));
            ui.label(RichText::new(&protocols).color(MUTED));
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(MODEL_CARD_GAP, MODEL_CARD_GAP);
                for row in models.chunks(columns) {
                    let cards: Vec<_> = row
                        .iter()
                        .map(|&model| {
                            let key = (upstream.id.clone(), model.to_owned());
                            let selected = self.selected_models.contains(&key);
                            (
                                model,
                                key,
                                selected,
                                model_card_text(ui, width, model, selected),
                            )
                        })
                        .collect();
                    let height = cards
                        .iter()
                        .map(|(_, _, _, text)| text.size().y + 20.0)
                        .fold(48.0_f32, f32::max);
                    ui.horizontal(|ui| {
                        for (model, key, selected, text) in cards {
                            ui.push_id((&upstream.id, model), |ui| {
                                if model_card(ui, egui::vec2(width, height), model, selected, text)
                                    .on_hover_text(format!("{model}\n{protocols}"))
                                    .clicked()
                                {
                                    if selected {
                                        self.selected_models.remove(&key);
                                    } else {
                                        self.selected_models.insert(key);
                                    }
                                }
                            });
                        }
                    });
                }
            });
        }
        if !has_matches {
            outline(ui, "没有匹配的模型，请更换搜索词。");
        }
        None
    }

    pub(super) fn clients_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        let enabled = !self.selected_clients.is_empty() && !self.selected_models.is_empty();
        let changed = self.selected_models != self.preferences.launch.models
            || self.selected_clients.len() != self.preferences.launch.clients.len()
            || self
                .preferences
                .launch
                .clients
                .iter()
                .any(|(client, _)| !self.selected_clients.contains(client));
        let label = match (self.applied_launch, changed) {
            (true, true) => "重新启动",
            (true, false) => "已启动",
            _ => "一键启动",
        };
        let mut start = false;
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            let (rect, response) = ui.allocate_exact_size(
                egui::Vec2::splat(ui.available_width().min(132.0)),
                egui::Sense::click(),
            );
            let fill = if !enabled || !ui.is_enabled() {
                NAV
            } else if response.hovered() {
                ACCENT
            } else {
                ACTION
            };
            ui.painter().circle(
                rect.center(),
                (rect.width() / 2.0 - 2.0).max(0.0),
                fill,
                egui::Stroke::new(1.0, ACTION),
            );
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(22.0),
                if enabled && ui.is_enabled() {
                    INK
                } else {
                    MUTED
                },
            );
            start = enabled && response.clicked();
            ui.label(format!("已选择 {} 个客户端", self.selected_clients.len()));
        });
        ui.add_space(12.0);
        if self.selected_models.is_empty() {
            outline(ui, "请先在「模型路由」勾选要接入的模型。");
        } else {
            outline(
                ui,
                &format!(
                    "将接入「模型路由」中勾选的 {} 个模型（按客户端协议匹配）。",
                    self.selected_models.len()
                ),
            );
        }
        outline(
            ui,
            "启动后只更新所选客户端，配置路径和默认模型由程序自动确定。变更后请重载或重启客户端。",
        );
        let (columns, width) = model_grid(ui.available_width());
        let clients: Vec<_> = Client::ALL
            .into_iter()
            .filter(|c| *c != Client::Generic)
            .collect();
        for row in clients.chunks(columns) {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = MODEL_CARD_GAP;
                for &client in row {
                    ui.push_id(client.slug(), |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(width, 0.0),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                ui.set_width(width);
                                card(ui, |ui| {
                                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                                    let mut selected = self.selected_clients.contains(&client);
                                    if ui.checkbox(&mut selected, client_name(client)).changed() {
                                        if selected {
                                            self.selected_clients.insert(client);
                                        } else {
                                            self.selected_clients.remove(&client);
                                        }
                                    }
                                    if ui.button("接入状态").clicked() {
                                        self.show_client_details =
                                            self.client != client || !self.show_client_details;
                                        self.client = client;
                                        self.client_status = None;
                                    }
                                });
                            },
                        );
                    });
                }
            });
        }
        if start {
            return Some(Operation::StartClients(
                clients
                    .into_iter()
                    .filter(|c| self.selected_clients.contains(c))
                    .map(|c| (c, None))
                    .collect(),
                self.selected_models.clone(),
            ));
        }
        if !self.show_client_details {
            return None;
        }
        let client = self.client;
        let Some((_, status)) = self.client_status.as_ref().filter(|(c, _)| *c == client) else {
            return Some(Operation::ClientStatus(client));
        };
        ui.add_space(12.0);
        card(ui, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            subtitle(ui, client_name(client));
            let status = match status {
                Ok(status) => status,
                Err(err) => {
                    ui.label(RichText::new(format!("无法读取接入状态：{err:#}")).color(WARN));
                    return ui
                        .button("重试")
                        .clicked()
                        .then_some(Operation::ClientStatus(client));
                }
            };
            match status {
                Status::Off => outline(
                    ui,
                    "尚未接入。请在「模型路由」勾选模型，选择此客户端后点击「一键启动」。",
                ),
                Status::Managed { health, .. } => {
                    outline(
                        ui,
                        match health {
                            Health::Applied => {
                                "已写入客户端配置。取消勾选不会撤销此前的接入；如需撤销，请恢复原配置。"
                            }
                            Health::Partial => "接入配置尚未完整应用，请先恢复原配置。",
                            Health::Conflict => {
                                "客户端配置已被外部修改。请先停止其他配置工具，解决冲突后再试；程序不会强制覆盖。"
                            }
                        },
                    );
                }
            }
            ui.horizontal_wrapped(|ui| {
                if !matches!(status, Status::Off) && ui.button("恢复原配置").clicked() {
                    return Some(Operation::RestoreClient(client));
                }
                if client == Client::Codex
                    && matches!(
                        status,
                        Status::Managed {
                            health: Health::Conflict,
                            ..
                        }
                    )
                    && ui.button("保留外部改动并关闭").clicked()
                {
                    return Some(Operation::ResolveCodexConflict);
                }
                ui.button("刷新状态")
                    .clicked()
                    .then_some(Operation::ClientStatus(client))
            })
            .inner
        })
    }

    pub(super) fn pricing_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        let mut action = None;
        let mut opening = false;
        let cfg = &self.dashboard.as_ref()?.settings;
        let path = self.dir.join(pricing::FILE);
        card(ui, |ui| {
            subtitle(ui, "计价配置文件");
            ui.label(RichText::new(path.display().to_string()).monospace());
            ui.label("用文本编辑器修改这个 JSON 文件，保存后点击「重新加载」。价格使用字符串，单位为每百万 Token。");
            ui.horizontal_wrapped(|ui| {
                if primary(ui, "重新加载 pricing.json") {
                    action = Some(Operation::Pricing(true));
                }
                if ui.button("打开所在目录").clicked() {
                    opening = true;
                }
                if ui.button("复制文件路径").clicked() {
                    ui.ctx().copy_text(path.to_string_lossy().into_owned());
                    self.note = Some((false, "已复制文件路径".into()));
                }
                if ui.button("复制 JSON 示例").clicked() {
                    ui.ctx()
                        .copy_text(include_str!("../../examples/pricing.example.json").into());
                    self.note = Some((false, "已复制 JSON 示例，请替换上游 ID 和模型 ID".into()));
                }
            });
            outline(
                ui,
                "修改单价只影响新请求，不重算历史。配置无效时，已运行的后台保留上次加载成功的规则。",
            );
        });
        if let Some(pricing) = &self.pricing {
            if let Some(error) = &pricing.error {
                ui.label(RichText::new(format!("未能加载文件：{error}")).color(WARN));
            }
            subtitle(ui, &format!("当前生效的配置 · {} 条", pricing.rules.len()));
            if pricing.rules.is_empty() {
                outline(ui, "暂无已加载的计价规则；未定价不等于零费用。");
            }
            for (index, rule) in pricing.rules.iter().enumerate() {
                ui.push_id(index, |ui| {
                    card(ui, |ui| {
                        subtitle(ui, &format!("{}  /  {}", rule.label, rule.model));
                        ui.label(format!(
                            "{} · 普通输入 {} · 输出 {} · 缓存读 {} · 缓存写 {}",
                            rule.currency,
                            rule.input,
                            rule.output,
                            rule.cache_read,
                            rule.cache_write
                        ));
                        let window = rule
                            .daily
                            .as_ref()
                            .map(|d| {
                                format!("{}–{}（{}）", d.start, d.end, utc_offset(d.offset_minutes))
                            })
                            .unwrap_or_else(|| "全天".into());
                        outline(
                            ui,
                            &format!(
                                "{window} · 优先级 {} · 上游 ID：{}",
                                rule.priority, rule.upstream
                            ),
                        );
                        if rule.from.is_some() || rule.until.is_some() {
                            let format = |date: Option<DateTime<Utc>>| {
                                date.map_or("不限".into(), |d| d.to_rfc3339())
                            };
                            outline(
                                ui,
                                &format!(
                                    "有效期：{} 至 {}（不含）",
                                    format(rule.from),
                                    format(rule.until)
                                ),
                            );
                        }
                        if cfg.actual(&rule.upstream).is_none() {
                            ui.label(
                                RichText::new("未配置这个上游 ID，规则目前不会命中。").color(WARN),
                            );
                        }
                    })
                });
            }
        }
        if opening {
            self.open_dir();
        }
        action
    }

    pub(super) fn background_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        let mut action = None;
        let mut opening = false;
        card(ui, |ui| {
            let label = "关闭时最小化到托盘";
            let enabled = self.preferences.close_to_tray;
            let clicked = ui
                .horizontal(|ui| {
                    subtitle(ui, label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        toggle(ui, label, enabled, true)
                    })
                    .inner
                })
                .inner;
            outline(
                ui,
                "关闭窗口后，可用托盘菜单打开窗口或退出桌面；两种操作均不停止后台转发。",
            );
            if clicked {
                let next = super::Preferences {
                    close_to_tray: !enabled,
                    ..self.preferences.clone()
                };
                match next.save(&self.dir) {
                    Ok(()) => {
                        self.preferences = next;
                        self.note = None;
                        ui.ctx().request_repaint();
                    }
                    Err(error) => self.note = Some((true, format!("{error:#}"))),
                }
            }
            if let Some((message, warning)) = self.tray.message() {
                ui.label(RichText::new(message).color(if warning { WARN } else { MUTED }));
            } else if enabled && self.tray.available() {
                ui.label(RichText::new("托盘已就绪").color(ACTION));
            }
        });
        card(ui, |ui| {
            subtitle(ui, "后台运行");
            ui.label(format!(
                "服务只监听 127.0.0.1:{}。关闭桌面窗口不会停止转发。",
                self.port
            ));
            ui.horizontal_wrapped(|ui| {
                if ui.button("打开数据目录").clicked() {
                    opening = true;
                }
                if self.dashboard.is_none() && ui.button("启动 / 连接后台").clicked() {
                    action = Some(Operation::Start(self.filter.clone()));
                }
                let label = if self.dashboard.is_some() { "停止后台" } else { "停止已有后台" };
                if ui.button(RichText::new(label).color(WARN)).clicked() {
                    self.confirm = Some(Confirm {
                        title: "停止后台？".into(),
                        description: "只停止此端口和数据目录对应的后台。客户端的新请求将失败，未完成的调用可能中断。",
                        action: Operation::Stop,
                    });
                }
            });
        });
        card(ui, |ui| {
            let label = "登录自启动";
            let autostart = self.dashboard.as_ref().and_then(|data| data.autostart);
            let clicked = ui
                .horizontal(|ui| {
                    subtitle(ui, label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        toggle(ui, label, autostart.unwrap_or(false), autostart.is_some())
                    })
                    .inner
                })
                .inner;
            if let Some(enabled) = autostart {
                if clicked {
                    action = Some(Operation::Autostart(!enabled));
                }
                if enabled && ui.button("重新注册自启动路径").clicked() {
                    action = Some(Operation::Autostart(true));
                }
            } else {
                let message = self.dashboard.as_ref().map_or(
                    "连接后台后可修改自启动设置",
                    |data| {
                        data.autostart_error
                            .as_deref()
                            .unwrap_or("当前环境不支持自启动")
                    },
                );
                ui.label(RichText::new(message).color(WARN));
            }
            outline(
                ui,
                "登录时启动后台并应用最近一次成功启动的客户端和模型，不打开窗口。请将程序放在固定位置，移动后重新注册自启动路径。",
            );
        });
        if opening {
            self.open_dir();
        }
        action
    }

    pub(super) fn usage_page(&mut self, ui: &mut Ui) -> Option<Operation> {
        use super::usage_widgets::{date_picker, request_chart};
        use chrono::{Datelike, Days};

        let mut action = None;
        card(ui, |ui| {
            let today = Utc::now()
                .with_timezone(
                    &FixedOffset::east_opt(self.filter.offset * 60).expect("valid UTC offset"),
                )
                .date_naive();
            ui.horizontal_wrapped(|ui| {
                ui.label("开始日期（含）");
                if date_picker(ui, "usage-start", &mut self.filter.start, today) {
                    self.filter.end = self.filter.end.max(self.filter.start);
                }
                ui.label("结束日期（含）");
                if date_picker(ui, "usage-end", &mut self.filter.end, today) {
                    self.filter.start = self.filter.start.min(self.filter.end);
                }
                ui.label("UTC 偏移（分钟）");
                ui.add(egui::DragValue::new(&mut self.filter.offset).range(-840..=840));
            });
            ui.horizontal_wrapped(|ui| {
                for (label, start) in [
                    ("今天", today),
                    (
                        "最近 7 天",
                        today.checked_sub_days(Days::new(6)).unwrap_or(today),
                    ),
                    ("本月", today.with_day(1).unwrap_or(today)),
                ] {
                    if ui.button(label).clicked() {
                        self.filter.start = start;
                        self.filter.end = today;
                    }
                }
                ui.separator();
                let current = Client::ALL
                    .into_iter()
                    .find(|c| c.slug() == self.filter.client)
                    .map_or("全部客户端", client_name);
                ComboBox::from_id_salt("usage-client")
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.filter.client, String::new(), "全部客户端");
                        for c in Client::ALL {
                            ui.selectable_value(
                                &mut self.filter.client,
                                c.slug().into(),
                                client_name(c),
                            );
                        }
                    });
                if primary(ui, "筛选 / 刷新账本") {
                    self.filter.page = 0;
                    action = Some(Operation::Usage(self.filter.clone()));
                }
            });
        });
        outline(
            ui,
            "每 60 秒自动刷新已应用的筛选；仅读取本机账本，不消耗 Token。",
        );
        let Some((data, applied)) = &self.usage else {
            return action;
        };
        card(ui, |ui| {
            subtitle(ui, "请求量趋势");
            let mut draft = self.filter.clone();
            draft.page = applied.page;
            if &draft != applied {
                outline(ui, "筛选条件已变更；点击「筛选 / 刷新账本」应用。");
            }
            if let Some(trend) = &data.request_trend {
                let interval = if trend.bucket_days == 1 {
                    "按日统计".into()
                } else {
                    format!("每 {} 天汇总", trend.bucket_days)
                };
                let client = Client::ALL
                    .into_iter()
                    .find(|c| c.slug() == applied.client)
                    .map_or("全部客户端", client_name);
                outline(
                    ui,
                    &format!(
                        "{} 至 {} · {} · {} · {}",
                        applied.start,
                        applied.end,
                        utc_offset(applied.offset),
                        client,
                        interval
                    ),
                );
                if data.totals.requests == 0 {
                    outline(ui, "所选范围内没有转发请求。");
                }
                request_chart(ui, trend);
            } else {
                outline(
                    ui,
                    "当前后台版本不支持柱状图。请在「后台设置」停止旧后台后，启动新版后台。",
                );
            }
        });
        let totals = Traffic::from_rows(&data.by_currency);
        card(ui, |ui| {
            ui.columns(4, |cols| {
                for (col, (label, value)) in cols.iter_mut().zip([
                    ("转发请求", data.totals.requests.to_string()),
                    ("总 Token", format!("{:.0}", totals.tokens())),
                    ("总费用（估算）", totals.spend()),
                    (
                        "缺用量 / 未定价",
                        format!("{} / {}", data.totals.missing, data.totals.unpriced),
                    ),
                ]) {
                    outline(col, label);
                    col.label(RichText::new(value).size(21.0).color(ACCENT).strong());
                }
            });
            outline(ui, &totals.breakdown());
            if data.totals.overflow > 0 {
                ui.label(
                    RichText::new(format!("{} 条记录金额超出表示范围", data.totals.overflow))
                        .color(WARN),
                );
            }
        });
        if !data.by_model.is_empty() {
            let mut models = BTreeMap::<&str, Traffic<'_>>::new();
            for row in &data.by_model {
                models
                    .entry(row.model.as_deref().unwrap_or("—"))
                    .or_default()
                    .add(row);
            }
            card(ui, |ui| {
                egui::CollapsingHeader::new("按模型统计流量与费用")
                    .default_open(true)
                    .show(ui, |ui| {
                        for (model, traffic) in models {
                            ui.label(
                                RichText::new(format!(
                                    "{model}  ·  {} 次  ·  {:.0} Token  ·  费用 {}",
                                    traffic.requests,
                                    traffic.tokens(),
                                    traffic.spend()
                                ))
                                .strong(),
                            );
                            outline(ui, &traffic.breakdown());
                            ui.separator();
                        }
                    });
            });
        }
        card(ui, |ui| {
            subtitle(ui, "请求明细");
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "{} 至 {} · {} · 第 {} 页",
                    applied.start,
                    applied.end,
                    utc_offset(applied.offset),
                    applied.page + 1
                ));
                for (label, page) in [
                    ("上一页", applied.page.checked_sub(1)),
                    (
                        "下一页",
                        ((u64::from(applied.page) + 1) * 100 < data.totals.requests)
                            .then_some(applied.page + 1),
                    ),
                ] {
                    if ui
                        .add_enabled(page.is_some(), egui::Button::new(label))
                        .clicked()
                        && let Some(page) = page
                    {
                        let mut filter = applied.clone();
                        filter.page = page;
                        action = Some(Operation::Usage(filter));
                    }
                }
            });
            const DETAIL_HEIGHT: f32 = 320.0;
            egui::ScrollArea::vertical()
                .id_salt(("usage-request-details", applied.page))
                .max_height(DETAIL_HEIGHT)
                .min_scrolled_height(DETAIL_HEIGHT)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if data.rows.is_empty() {
                        outline(ui, "所选日期范围暂无记录。经过本机路由的请求会显示在这里。");
                    }
                    for (i, row) in data.rows.iter().enumerate() {
                        let time = DateTime::<Utc>::from_timestamp_millis(row.started)
                            .and_then(|t| {
                                FixedOffset::east_opt(applied.offset * 60).map(|z| {
                                    t.with_timezone(&z).format("%m-%d %H:%M:%S").to_string()
                                })
                            })
                            .unwrap_or_default();
                        let client = Client::ALL
                            .into_iter()
                            .find(|c| c.slug() == row.client)
                            .map(client_name)
                            .unwrap_or(&row.client);
                        let summary = format!(
                            "{time}   {client}   {}   {}",
                            row.alias,
                            amount(row.cost_pico.as_deref(), row.currency.as_deref())
                        );
                        if ui
                            .selectable_label(self.use_report_detail == Some(i), summary)
                            .clicked()
                        {
                            self.use_report_detail = if self.use_report_detail == Some(i) {
                                None
                            } else {
                                Some(i)
                            };
                        }
                        if self.use_report_detail == Some(i) {
                            row_detail(ui, row);
                        }
                    }
                });
        });
        outline(
            ui,
            "仅保存用量元数据，不保存提示词或响应正文。实际费用以上游账单为准。",
        );
        action
    }
}

#[derive(Default)]
struct Traffic<'a> {
    requests: u64,
    input: f64,
    output: f64,
    cache_read: f64,
    cache_write: f64,
    costs: BTreeMap<&'a str, Option<u128>>,
}

impl<'a> Traffic<'a> {
    fn from_rows(rows: &'a [ByModel]) -> Self {
        let mut totals = Self::default();
        for row in rows {
            totals.add(row);
        }
        totals
    }

    fn add(&mut self, row: &'a ByModel) {
        self.requests += row.requests;
        self.input += row.input;
        self.output += row.output;
        self.cache_read += row.cache_read;
        self.cache_write += row.cache_write;
        if let (Some(currency), Some(cost)) = (&row.currency, &row.cost_pico) {
            let total = self.costs.entry(currency).or_insert(Some(0));
            *total = total.and_then(|n| n.checked_add(cost.parse().ok()?));
        }
    }

    fn tokens(&self) -> f64 {
        self.input + self.output + self.cache_read + self.cache_write
    }

    fn breakdown(&self) -> String {
        format!(
            "普通输入 {:.0} · 输出 {:.0} · 缓存读 {:.0} · 缓存写 {:.0}",
            self.input, self.output, self.cache_read, self.cache_write
        )
    }

    fn spend(&self) -> String {
        if self.costs.is_empty() {
            return "—".into();
        }
        self.costs
            .iter()
            .map(|(currency, cost)| match cost {
                Some(cost) => amount(Some(&cost.to_string()), Some(currency)),
                None => format!("{currency} 金额超出范围"),
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

fn utc_offset(minutes: i32) -> String {
    let magnitude = minutes.abs();
    format!(
        "UTC{}{:02}:{:02}",
        if minutes < 0 { '-' } else { '+' },
        magnitude / 60,
        magnitude % 60
    )
}
fn amount(pico: Option<&str>, currency: Option<&str>) -> String {
    let Some(number) = pico.and_then(|p| p.parse::<u128>().ok()) else {
        return "—".into();
    };
    let whole = number / 1_000_000_000_000;
    let fraction = format!("{:012}", number % 1_000_000_000_000);
    let trimmed = fraction.trim_end_matches('0');
    let currency = currency.unwrap_or_default();
    if trimmed.is_empty() {
        format!("{currency} {whole}")
    } else {
        format!("{currency} {whole}.{trimmed}")
    }
}
fn row_detail(ui: &mut Ui, row: &UsageRow) {
    ui.indent("request-detail", |ui| {
        let outcome = match row.outcome.as_str() {
            "ok" => "已完成",
            "upstream_error" => "上游错误",
            "interrupted" => "连接中断",
            other => other,
        };
        let num = |n: Option<u64>| n.map_or("—".into(), |n| n.to_string());
        ui.label(format!(
            "{} · {} · {} / {}",
            outcome,
            num(row.status.map(u64::from)),
            row.upstream_name,
            row.model
        ));
        outline(
            ui,
            &format!(
                "{} · 普通输入 {} · 输出 {} · 缓存读 {} · 缓存写 {} · {}",
                row.endpoint,
                num(row.input),
                num(row.output),
                row.cache_read,
                row.cache_write,
                row.rule.as_deref().unwrap_or("未定价")
            ),
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn traffic_totals_keep_currencies_separate_and_include_unpriced_tokens() {
        let rows: Vec<ByModel> = [
            (Some("USD"), Some("1")),
            (Some("USD"), Some("2")),
            (Some("CNY"), Some("4")),
            (None, None),
        ]
        .into_iter()
        .map(|(currency, cost)| {
            serde_json::from_value(json!({
                "model": "m", "requests": 1, "input": 10, "output": 5,
                "cache_read": 3, "cache_write": 2, "currency": currency, "cost_pico": cost
            }))
            .unwrap()
        })
        .collect();
        let totals = Traffic::from_rows(&rows);
        assert_eq!(totals.requests, 4);
        assert_eq!(totals.tokens(), 80.0);
        assert_eq!(totals.spend(), "CNY 0.000000000004 · USD 0.000000000003");
    }

    #[test]
    fn presents_pico_units_without_float_rounding() {
        assert_eq!(amount(Some("1900000000"), Some("CNY")), "CNY 0.0019");
        assert_eq!(amount(Some("1"), Some("USD")), "USD 0.000000000001");
        assert_eq!(amount(Some("0"), Some("CNY")), "CNY 0");
        assert_eq!(amount(None, None), "—");
        assert_eq!(utc_offset(-30), "UTC-00:30");
    }

    #[test]
    fn model_search_matches_case_insensitively_and_trims_whitespace() {
        let models: Vec<_> = (1..=15).map(|i| format!("vendor/model-{i:02}")).collect();
        assert_eq!(discovered_models(&models, "").len(), 15);
        assert_eq!(
            discovered_models(&models, " MODEL-15 "),
            [models[14].as_str()]
        );
    }

    #[test]
    fn model_grid_reflows_without_overflow_at_column_boundaries() {
        for (available, expected) in [(160.0, 1), (409.0, 1), (410.0, 2), (620.0, 3), (1200.0, 4)] {
            let (columns, width) = model_grid(available);
            assert_eq!(columns, expected);
            assert!(
                (columns as f32 * width + (columns - 1) as f32 * MODEL_CARD_GAP - available).abs()
                    < 0.01
            );
        }
    }

    #[test]
    fn batch_routes_append_only_selected_unrouted_models_with_unique_aliases() {
        let long_name = "测试".repeat(26);
        let mut cfg: Settings = serde_json::from_value(json!({"upstreams":[
            {"id":"u","name":"U","base_url":"https://example.test/v1","protocols":["responses"],
              "models":["Vendor/Fast", "vendor+fast", "vendor-fast", long_name, "ignored"]}
        ], "routes":[
            {"client":"codex","alias":"VENDOR-FAST","display_name":"Keep","upstream":"u","model":"Vendor/Fast","wire":"responses"},
            {"client":"vscode","alias":"vendor-fast-2","display_name":"Other","upstream":"u","model":"vendor+fast","wire":"responses"}
        ]})).unwrap();
        let template = Route {
            client: Client::Codex,
            wire: Wire::Responses,
            upstream: "u".into(),
            alias: String::new(),
            display_name: String::new(),
            model: String::new(),
        };
        let upstream = &cfg.upstreams[0];
        let selected = upstream.models[..4].iter().cloned().collect();
        let routes = batch_routes(&cfg, &template, upstream, &selected);
        assert_eq!(routes.len(), 3);
        assert!(
            routes
                .iter()
                .all(|r| r.client == Client::Codex && r.wire == Wire::Responses)
        );
        assert_eq!(
            (&*routes[0].alias, &*routes[0].model),
            ("vendor-fast-2", "vendor+fast")
        );
        assert_eq!(
            (&*routes[1].alias, &*routes[1].model),
            ("vendor-fast-3", "vendor-fast")
        );
        assert_eq!(routes[2].alias, "model");
        assert_eq!(routes[2].display_name.len(), 99);
        cfg.routes.extend(routes);
        assert_eq!(cfg.routes[0].display_name, "Keep");
        cfg.validate().unwrap();
        assert!(batch_routes(&cfg, &template, &cfg.upstreams[0], &selected).is_empty());
    }
}
