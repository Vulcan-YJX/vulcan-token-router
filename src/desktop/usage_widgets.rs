use chrono::{Datelike, NaiveDate, Weekday};
use eframe::egui::{
    self, Align2, Button, FontId, Popup, PopupCloseBehavior, Pos2, Rect, RichText, Sense, Stroke,
    Ui, Vec2,
};

use super::{ACCENT, ACTION, EDGE, MUTED, api::RequestTrend};

/// Calendar states (viewed month) live in egui memory; the filter itself stores selected dates.
pub(super) fn date_picker(ui: &mut Ui, id: &str, date: &mut NaiveDate, today: NaiveDate) -> bool {
    let button = ui.button(format!("{date}     ")).on_hover_text("打开日历");
    let center = Pos2::new(button.rect.right() - 14.0, button.rect.center().y);
    ui.painter().add(egui::Shape::convex_polygon(
        vec![
            center + Vec2::new(-4.0, -2.0),
            center + Vec2::new(4.0, -2.0),
            center + Vec2::new(0.0, 3.0),
        ],
        ui.style().interact(&button).fg_stroke.color,
        Stroke::NONE,
    ));
    let popup = Popup::from_toggle_button_response(&button)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    let popup_id = popup.get_id();
    let month_id = ui.make_persistent_id(id);
    let selected_month = date.with_day(1).expect("first of month");
    if button.clicked() {
        ui.data_mut(|d| d.insert_temp(month_id, selected_month));
    }
    if !button.clicked() && !popup.is_open() {
        return false;
    }
    let mut month = ui.data(|d| d.get_temp(month_id)).unwrap_or(selected_month);
    let mut selected = None;
    popup.show(|ui| {
        ui.horizontal(|ui| {
            if ui
                .add_enabled(month.year() > 1 || month.month() > 1, Button::new("<"))
                .on_hover_text("上个月")
                .clicked()
            {
                month = month
                    .pred_opt()
                    .and_then(|d| d.with_day(1))
                    .unwrap_or(month);
            }
            let mut year = month.year();
            ui.add(
                egui::DragValue::new(&mut year)
                    .range(1..=9999)
                    .suffix(" 年"),
            );
            month = month.with_year(year).unwrap_or(month);
            ui.label(RichText::new(format!("{:02} 月", month.month())).color(ACCENT));
            if ui
                .add_enabled(month.year() < 9999 || month.month() < 12, Button::new(">"))
                .on_hover_text("下个月")
                .clicked()
            {
                month = month.with_month(month.month() + 1).unwrap_or_else(|| {
                    NaiveDate::from_ymd_opt(month.year() + 1, 1, 1).expect("next year")
                });
            }
        });
        egui::Grid::new("calendar-days")
            .num_columns(7)
            .min_col_width(30.0)
            .spacing(Vec2::new(2.0, 2.0))
            .show(ui, |ui| {
                for weekday in ["一", "二", "三", "四", "五", "六", "日"] {
                    ui.add_sized(
                        [30.0, 18.0],
                        egui::Label::new(RichText::new(weekday).color(MUTED))
                            .halign(egui::Align::Center),
                    );
                }
                ui.end_row();
                let first_col = month.weekday().days_since(Weekday::Mon);
                for cell in 0u32..42 {
                    if let Some(day) = cell
                        .checked_sub(first_col)
                        .and_then(|d| month.with_day(d + 1))
                    {
                        let mut button = Button::selectable(day == *date, day.day().to_string())
                            .min_size(Vec2::new(30.0, 26.0));
                        if day == *date {
                            button = button.fill(ACTION.gamma_multiply(0.45));
                        } else if day == today {
                            button = button.stroke(Stroke::new(1.0, ACTION));
                        }
                        if ui.add(button).on_hover_text(day.to_string()).clicked() {
                            selected = Some(day);
                        }
                    } else {
                        ui.allocate_space(Vec2::new(30.0, 26.0));
                    }
                    if cell % 7 == 6 {
                        ui.end_row();
                    }
                }
            });
    });
    ui.data_mut(|d| d.insert_temp(month_id, month));
    if let Some(day) = selected {
        Popup::close_id(ui.ctx(), popup_id);
        let changed = *date != day;
        *date = day;
        return changed;
    }
    false
}

pub(super) fn request_chart(ui: &mut Ui, trend: &RequestTrend) {
    let buckets = &trend.buckets;
    if buckets.is_empty() {
        return;
    }
    let peak = buckets.iter().map(|b| b.requests).max().unwrap_or(0);
    let tick = peak.div_ceil(4).max(1);
    let top = tick.saturating_mul(4);
    let font = FontId::proportional(11.0);
    let gutter = ui.fonts_mut(|f| {
        f.layout_no_wrap(top.to_string(), font.clone(), MUTED)
            .size()
            .x
            + 12.0
    });
    let (id, frame) = ui.allocate_space(Vec2::new(ui.available_width(), 182.0));
    let plot = Rect::from_min_max(
        Pos2::new(frame.left() + gutter, frame.top() + 10.0),
        Pos2::new(frame.right() - 7.0, frame.bottom() - 23.0),
    );
    if plot.width() < 30.0 || !ui.is_rect_visible(frame) {
        return;
    }
    let paint = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
    for i in 0u64..=4 {
        let y = plot.bottom() - plot.height() * (i as f32 / 4.0);
        paint.hline(plot.x_range(), y, Stroke::new(1.0, EDGE));
        paint.text(
            Pos2::new(plot.left() - 7.0, y),
            Align2::RIGHT_CENTER,
            i.saturating_mul(tick).to_string(),
            font.clone(),
            MUTED,
        );
    }
    let slot = plot.width() / buckets.len() as f32;
    let label_every = (64.0 / slot).ceil() as usize;
    let bar_width = (slot * 0.7).min(48.0);
    for (i, b) in buckets.iter().enumerate() {
        let left = plot.left() + i as f32 * slot;
        let x = left + slot * 0.5;
        let response = ui
            .interact(
                Rect::from_min_max(
                    Pos2::new(left, plot.top()),
                    Pos2::new(left + slot, plot.bottom()),
                ),
                id.with(i),
                Sense::hover(),
            )
            .on_hover_text(if b.start == b.end {
                format!("{} · {} 次请求", b.start, b.requests)
            } else {
                format!("{} 至 {} · {} 次请求", b.start, b.end, b.requests)
            });
        if b.requests > 0 {
            let height = (plot.height() * (b.requests as f64 / top as f64) as f32).max(1.0);
            paint.rect_filled(
                Rect::from_min_max(
                    Pos2::new(x - bar_width * 0.5, plot.bottom() - height),
                    Pos2::new(x + bar_width * 0.5, plot.bottom()),
                ),
                3.0,
                if response.hovered() { ACCENT } else { ACTION },
            );
        } else if response.hovered() {
            paint.hline(
                x - bar_width * 0.5..=x + bar_width * 0.5,
                plot.bottom(),
                Stroke::new(2.0, ACCENT),
            );
        }
        if i % label_every == 0 && (i == 0 || buckets.len() - 1 - i >= label_every / 2)
            || i == buckets.len() - 1 && buckets.len() > label_every / 2
        {
            paint.text(
                Pos2::new(
                    x.clamp(plot.left() + 14.0, plot.right() - 14.0),
                    plot.bottom() + 6.0,
                ),
                Align2::CENTER_TOP,
                b.start.format("%m-%d").to_string(),
                font.clone(),
                MUTED,
            );
        }
    }
}
