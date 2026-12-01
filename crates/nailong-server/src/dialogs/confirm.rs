//! 二次确认，和「从几项里选一个」。

use crate::app::App;
use crate::ui::*;

type Action = Box<dyn FnOnce(&mut App, usize)>;

pub struct Confirm {
    title: String,
    detail: String,
    button: String,
    options: Vec<String>,
    picked: usize,
    action: Option<Action>,
}

impl Confirm {
    pub fn new(
        title: &str,
        detail: &str,
        button: &str,
        action: impl FnOnce(&mut App) + 'static,
    ) -> Self {
        Self::choose(title, detail, button, Vec::new(), move |app, _| action(app))
    }

    pub fn choose(
        title: &str,
        detail: &str,
        button: &str,
        options: Vec<String>,
        action: impl FnOnce(&mut App, usize) + 'static,
    ) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            button: button.into(),
            options,
            picked: 0,
            action: Some(Box::new(action)),
        }
    }
}

impl App {
    pub fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &mut self.confirm else {
            return;
        };
        let mut go = false;
        let mut close = false;
        let ((), dismissed) = dialog(ctx, "confirm", 420.0, |ui| {
            dialog_title(ui, &confirm.title, "");
            ui.add_space(8.0);
            note(ui, &confirm.detail);
            if !confirm.options.is_empty() {
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .id_salt("confirm_options")
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for (i, option) in confirm.options.iter().enumerate() {
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 32.0),
                                egui::Sense::click(),
                            );
                            let on = confirm.picked == i;
                            list_row_fill(ui, rect, on, &response);
                            let c = egui::pos2(rect.left() + 16.0, rect.center().y);
                            let ring = if on { t::accent() } else { t::control() };
                            ui.painter()
                                .circle_stroke(c, 6.0, egui::Stroke::new(1.4, ring));
                            if on {
                                ui.painter().circle_filled(c, 3.2, t::accent());
                            }
                            ui.painter().text(
                                egui::pos2(rect.left() + 34.0, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                option,
                                egui::FontId::proportional(13.5),
                                t::ink(),
                            );
                            if response.clicked() {
                                confirm.picked = i;
                            }
                        }
                    });
            }
            ui.add_space(18.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let width = 40.0 + confirm.button.chars().count() as f32 * 15.0;
                go = motion::primary_sized(ui, &confirm.button, true, width.max(84.0), 34.0, 13.0);
                close = motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked();
            });
        });
        if go {
            let mut confirm = self.confirm.take();
            if let Some(c) = &mut confirm
                && let Some(action) = c.action.take()
            {
                action(self, c.picked);
            }
        } else if close || dismissed {
            self.confirm = None;
        }
    }

    pub fn rename_dialog(&mut self, ctx: &egui::Context) {
        let Some(name) = &mut self.rename else {
            return;
        };
        let mut save = false;
        let mut close = false;
        let ((), dismissed) = dialog(ctx, "rename", 380.0, |ui| {
            dialog_title(ui, "改名", "只改列表里的名字，文件夹不动");
            ui.add_space(12.0);
            let field = text_field(ui, name, "名字", 380.0);
            save = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = !name.trim().is_empty();
                save |= motion::primary_sized(ui, "保存", ok, 84.0, 34.0, 13.0);
                close = motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked();
            });
        });
        if save && !name.trim().is_empty() {
            let name = name.trim().to_string();
            self.rename = None;
            if let Some(mut server) = self.server().cloned() {
                server.name = name;
                self.save_server(server);
            }
        } else if close || dismissed {
            self.rename = None;
        }
    }
}
