//! 几个页面都用的小组件。

pub use eframe::egui;
pub use nailong_kit::fonts::{bold_family, display_family, light_family};
pub use nailong_kit::theme as t;
pub use nailong_kit::widgets::*;
pub use nailong_kit::{motion, transition};

/// 页面的标题行：左边标题和说明，右边放按钮（从右往左排）。
pub fn header(ui: &mut egui::Ui, title: &str, subtitle: &str, right: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(
                egui::RichText::new(title)
                    .size(26.0)
                    .family(display_family())
                    .color(t::ink()),
            );
            if !subtitle.is_empty() {
                ui.label(egui::RichText::new(subtitle).size(13.0).color(t::sub()));
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
    ui.add_space(14.0);
}

/// 卡片里的小标题。
pub fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(
        egui::RichText::new(text)
            .size(14.0)
            .family(bold_family())
            .color(t::ink()),
    );
    ui.add_space(6.0);
}

pub fn note(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(t::sub())).wrap());
}

pub fn dim(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(t::dim())).truncate());
}

/// 一行设置：左边名字和说明，右边控件。
pub fn setting(
    ui: &mut egui::Ui,
    label: &str,
    help: &str,
    changed: bool,
    control: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        let width = (ui.available_width() - 320.0).max(160.0);
        ui.allocate_ui_with_layout(
            egui::vec2(width, 36.0),
            egui::Layout::top_down(egui::Align::LEFT),
            |ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.set_min_width(width);
                if help.is_empty() {
                    ui.add_space(8.0);
                }
                let color = if changed { t::accent() } else { t::ink() };
                ui.add(
                    egui::Label::new(egui::RichText::new(label).size(13.5).color(color)).truncate(),
                );
                if !help.is_empty() {
                    ui.add(
                        egui::Label::new(egui::RichText::new(help).size(12.0).color(t::dim()))
                            .truncate(),
                    );
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), control);
    });
}

/// 页面的空状态。
pub fn empty(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.add_space((ui.available_height() * 0.28).clamp(24.0, 160.0));
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(title)
                .size(16.0)
                .family(bold_family())
                .color(t::ink()),
        );
        ui.add_space(4.0);
        ui.label(egui::RichText::new(detail).size(13.0).color(t::sub()));
    });
}

/// 滚动区域：内容占满宽度。
pub fn scroll(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // 给滚动条让出位置。
            ui.set_width(ui.available_width() - 10.0);
            add(ui);
            ui.add_space(16.0);
        });
}

/// 能点的数字块。
pub fn tile(
    ui: &mut egui::Ui,
    width: f32,
    label: &str,
    value: &str,
    detail: &str,
    tone: egui::Color32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 84.0), egui::Sense::click());
    let hover = motion::hover_amount(ui, response.id.with("tile"), response.hovered());
    ui.painter().rect(
        rect,
        motion::R_CARD,
        motion::mix(t::surface(), t::wash(), 0.6 * hover),
        egui::Stroke::new(1.0, motion::mix(t::hairline(), t::control(), hover)),
        egui::StrokeKind::Inside,
    );
    motion::rim_top(ui.painter(), rect, motion::R_CARD);
    let left = rect.left() + 14.0;
    let clip = ui.painter().with_clip_rect(rect.shrink(8.0));
    clip.text(
        egui::pos2(left, rect.top() + 18.0),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        t::sub(),
    );
    clip.text(
        egui::pos2(left, rect.top() + 42.0),
        egui::Align2::LEFT_CENTER,
        value,
        egui::FontId::new(20.0, bold_family()),
        tone,
    );
    clip.text(
        egui::pos2(left, rect.top() + 66.0),
        egui::Align2::LEFT_CENTER,
        detail,
        egui::FontId::proportional(12.0),
        t::dim(),
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 下拉选择：`(值, 名字)`。
pub fn pick(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    options: &[(&str, &str)],
    width: f32,
) -> bool {
    let shown = options
        .iter()
        .find(|(key, _)| *key == value.as_str())
        .map_or(value.as_str(), |(_, label)| label)
        .to_string();
    let mut changed = false;
    egui::ComboBox::from_id_salt(id)
        .selected_text(egui::RichText::new(short_text(&shown, 22)).size(13.0))
        .width(width)
        .show_ui(ui, |ui| {
            for (key, label) in options {
                if ui
                    .selectable_label(*key == value.as_str(), *label)
                    .clicked()
                    && *key != value.as_str()
                {
                    *value = key.to_string();
                    changed = true;
                }
            }
        });
    changed
}

/// 加减步进的数字框。
pub fn number(
    ui: &mut egui::Ui,
    value: &mut i64,
    range: std::ops::RangeInclusive<i64>,
    suffix: &str,
) -> bool {
    ui.add(
        egui::DragValue::new(value)
            .range(range)
            .suffix(suffix)
            .speed(0.2),
    )
    .changed()
}

/// 秒数 → `3 小时 12 分`。
pub fn duration(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} 秒"),
        60..=3599 => format!("{} 分", secs / 60),
        3600..=86399 => format!("{} 小时 {} 分", secs / 3600, secs % 3600 / 60),
        _ => format!("{} 天 {} 小时", secs / 86400, secs % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn durations_read_well() {
        assert_eq!(super::duration(59), "59 秒");
        assert_eq!(super::duration(3700), "1 小时 1 分");
        assert_eq!(super::duration(90000), "1 天 1 小时");
    }
}
