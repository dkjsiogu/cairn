//! 设置：外观、缩放、下载源、目录。

use crate::app::App;
use crate::ui::*;

const ZOOMS: [f32; 6] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5];

impl App {
    pub fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut theme = None;
        let mut save = false;
        let mut close = false;
        let mut check = false;
        let ((), dismissed) = dialog(ctx, "settings", 520.0, |ui| {
            dialog_title(
                ui,
                "设置",
                &format!("Cairn 服务器版 {}", env!("CARGO_PKG_VERSION")),
            );
            ui.add_space(14.0);
            settings_card(ui, |ui| {
                section(ui, "外观");
                ui.horizontal(|ui| {
                    for pref in t::Preference::ALL {
                        let on = self.prefs.theme() == pref;
                        if chip(ui, pref.label(), on).clicked() && !on {
                            theme = Some(pref);
                        }
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("缩放").size(13.0).color(t::sub()));
                    for zoom in ZOOMS {
                        let on = (self.prefs.zoom - zoom).abs() < 0.01;
                        if chip(ui, &format!("{:.0}%", zoom * 100.0), on).clicked() {
                            ui.ctx().set_zoom_factor(zoom);
                            save = true;
                        }
                    }
                });
                ui.add_space(8.0);
                if toggle_row(ui, "减少动效", "", self.prefs.reduce_motion) {
                    self.prefs.reduce_motion = !self.prefs.reduce_motion;
                    save = true;
                }
            });
            ui.add_space(12.0);
            settings_card(ui, |ui| {
                section(ui, "下载源");
                ui.horizontal(|ui| {
                    for (key, label) in [("official", "官方优先"), ("bmcl", "镜像优先")] {
                        let on = self.prefs.source == key;
                        if chip(ui, label, on).clicked() && !on {
                            self.prefs.source = key.into();
                            save = true;
                        }
                    }
                });
                ui.add_space(4.0);
                dim(
                    ui,
                    "官方连不上会自动换 BMCLAPI 镜像，文件都按官方校验值核对",
                );
            });
            ui.add_space(12.0);
            settings_card(ui, |ui| {
                section(ui, "目录");
                if path_row(ui, "数据", self.data.dir()) {
                    open_folder(self.data.dir());
                }
                dim(ui, "快照、配置的旧版本、下载的 Java 都在这里");
            });
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                close = motion::primary_sized(ui, "好", true, 84.0, 34.0, 13.0);
                check = action_link(ui, "检查更新").clicked();
                if action_link(ui, "GitHub").clicked() {
                    ui.ctx()
                        .open_url(egui::OpenUrl::new_tab("https://github.com/dkjsiogu/cairn"));
                }
            });
        });
        if let Some(pref) = theme {
            self.switch_theme(pref);
        }
        if check {
            self.check_update();
        }
        if save {
            self.prefs.save(&self.data);
        }
        if close || dismissed {
            self.settings_open = false;
        }
    }

    /// 只提示，不自己换：Linux 由 apt 升级，Windows 去发布页下。
    fn check_update(&mut self) {
        use nailong_core::{http::Http, update};
        let source = self.prefs.source.clone();
        self.notice("正在检查…");
        self.run(
            move || update::latest(&Http::new(&source)?),
            |app, result| match result {
                Ok(release) if update::is_newer(&release.version, update::current()) => {
                    let page = update::release_page(&release.version);
                    app.settings_open = false;
                    app.ask(
                        &format!("有新版本 {}", release.version),
                        "正在开的服务器不受影响，更新后下次开服用新版。",
                        "打开发布页",
                        move |app| app.ctx.open_url(egui::OpenUrl::new_tab(page)),
                    );
                }
                Ok(_) => app.notice("已经是最新的"),
                Err(e) => app.error = Some(e.to_string()),
            },
        );
    }
}
