//! 运行：Java、内存、JVM 参数、崩溃重启、定时重启、地址，以及从列表里去掉。

use crate::app::App;
use crate::ui::*;
use nailong_core::java::{self, JavaRuntime};
use nailong_core::server::detect;
use nailong_core::tuning::{self, Machine};

#[derive(Default)]
pub struct RunState {
    javas: Vec<JavaRuntime>,
    chosen: Option<Result<JavaRuntime, String>>,
    machine: Option<Machine>,
    heap: Option<u32>,
    jvm: String,
    jvm_saved: String,
    loading: bool,
    address: String,
    daily: String,
    epoch: u64,
}

impl App {
    pub fn load_run(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let jvm = std::fs::read_to_string(server.dir.join("user_jvm_args.txt")).unwrap_or_default();
        let r = &mut self.run_page;
        if r.jvm == r.jvm_saved {
            r.jvm = jvm.clone();
        }
        r.jvm_saved = jvm;
        r.heap = detect::heap_mb(&server.dir);
        r.address = server.settings.public_address.clone();
        r.daily = server
            .settings
            .daily_restart
            .map(|m| format!("{:02}:{:02}", m / 60, m % 60))
            .unwrap_or_default();
        if r.loading {
            return;
        }
        r.loading = true;
        r.epoch = r.epoch.wrapping_add(1);
        let epoch = r.epoch;
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let root = self.data.root();
        let runtime = self.runtime().cloned();
        self.run(
            move || {
                let javas = java::find_all(&root);
                let chosen = runtime.map(|rt| {
                    detect::choose_java(&server.dir, &rt, server.settings.java.as_deref(), &javas)
                        .map_err(|e| e.to_string())
                });
                (javas, chosen, Machine::detect())
            },
            move |app, (javas, chosen, machine)| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&server_id)
                    || app.run_page.epoch != epoch
                {
                    return;
                }
                let r = &mut app.run_page;
                r.loading = false;
                r.javas = javas;
                r.chosen = chosen;
                r.machine = Some(machine);
            },
        );
    }

    fn set_heap(&mut self, mb: u32) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        match detect::set_heap(&server.dir, mb) {
            Ok(()) => {
                self.needs_restart("内存上限");
                self.overview.stale = true;
                // 参数框里有没保存的改动时不冲掉。
                self.load_run();
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn save_jvm(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let path = server.dir.join("user_jvm_args.txt");
        match nailong_core::paths::write_atomic(&path, self.run_page.jvm.as_bytes()) {
            Ok(()) => {
                self.run_page.jvm_saved = self.run_page.jvm.clone();
                self.needs_restart("JVM 参数");
                self.overview.stale = true;
                self.load_run();
                self.notice("已保存");
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn run_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let label = self
            .runtime()
            .map(|r| r.label())
            .unwrap_or_else(|| "认不出服务端".into());
        header(ui, "运行", &label, |_| {});
        let mut heap = None;
        let mut save_jvm = false;
        let mut next = server.clone();
        let mut java_pick = None;
        scroll(ui, "run", |ui| {
            settings_card(ui, |ui| {
                section(ui, "内存");
                let total = self
                    .run_page
                    .machine
                    .as_ref()
                    .and_then(|m| m.total_mb)
                    .unwrap_or(16384);
                let max = (total / 1024).max(2) as i64;
                let help = match self.run_page.machine.as_ref().and_then(|m| m.available_mb) {
                    Some(free) => format!(
                        "电脑共 {}，现在空闲 {}；太大会用到交换分区，反而更卡",
                        tuning::gb(total),
                        tuning::gb(free)
                    ),
                    None => String::new(),
                };
                setting(ui, "上限", &help, false, |ui| {
                    let mut gb = self.run_page.heap.map_or(0, |mb| mb.div_ceil(1024)) as i64;
                    let shown = gb == 0;
                    ui.spacing_mut().slider_width = 170.0;
                    let slider = egui::Slider::new(&mut gb, if shown { 0 } else { 1 }..=max)
                        .suffix(" GB")
                        .trailing_fill(true);
                    let response = ui.add(slider);
                    // 拖动时先显示，松手再写文件。
                    let id = egui::Id::unique("heap_drag");
                    if response.changed() {
                        ui.data_mut(|d| d.insert_temp(id, gb));
                        if !response.dragged() {
                            heap = Some(gb as u32 * 1024);
                        } else {
                            self.run_page.heap = Some(gb as u32 * 1024);
                        }
                    }
                    if response.drag_stopped()
                        && let Some(gb) = ui.data_mut(|d| d.remove_temp::<i64>(id))
                    {
                        heap = Some(gb as u32 * 1024);
                    }
                });
                if let Some(mb) = heap.filter(|mb| *mb + 3072 > total) {
                    let text = format!("{} 快占满这台电脑了", tuning::gb(mb));
                    ui.label(egui::RichText::new(text).size(13.0).color(t::warn()));
                }
            });
            ui.add_space(12.0);

            settings_card(ui, |ui| {
                section(ui, "Java");
                let (text, color) = match &self.run_page.chosen {
                    Some(Ok(java)) => (java.label(), t::ink()),
                    Some(Err(e)) => (e.clone(), t::danger()),
                    None => ("正在找…".into(), t::dim()),
                };
                let help = match &self.run_page.chosen {
                    Some(Ok(java)) => java.path.display().to_string(),
                    _ => String::new(),
                };
                setting(ui, "用哪个", &help, false, |ui| {
                    let shown = if server.settings.java.is_none() {
                        format!("自动 · {text}")
                    } else {
                        text
                    };
                    egui::ComboBox::from_id_salt("java_pick")
                        .selected_text(
                            egui::RichText::new(short_text(&shown, 30))
                                .size(13.0)
                                .color(color),
                        )
                        .width(250.0)
                        .show_ui(ui, |ui| {
                            let auto = server.settings.java.is_none();
                            if ui.selectable_label(auto, "自动").clicked() {
                                java_pick = Some(None);
                            }
                            for java in &self.run_page.javas {
                                let on = server.settings.java.as_ref() == Some(&java.path);
                                if ui
                                    .selectable_label(on, java.label())
                                    .on_hover_text(java.path.display().to_string())
                                    .clicked()
                                {
                                    java_pick = Some(Some(java.path.clone()));
                                }
                            }
                            if ui.button("选文件…").clicked()
                                && let Some(path) =
                                    rfd::FileDialog::new().set_title("选 java 程序").pick_file()
                            {
                                match java::probe(&path) {
                                    Ok(_) => java_pick = Some(Some(path)),
                                    Err(_) => self.error = Some("这不是 Java".into()),
                                }
                            }
                        });
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("JVM 参数（user_jvm_args.txt）")
                            .size(13.5)
                            .color(t::ink()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.run_page.jvm != self.run_page.jvm_saved {
                            save_jvm = small_accent(ui, "保存").clicked();
                            if tiny_button(ui, "不要了").clicked() {
                                self.run_page.jvm = self.run_page.jvm_saved.clone();
                            }
                        }
                    });
                });
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("jvm_args")
                    .max_height(190.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.run_page.jvm)
                                .font(egui::FontId::monospace(12.5))
                                .desired_width(f32::INFINITY)
                                .desired_rows(5)
                                .hint_text("一行一个，# 开头是注释")
                                .frame(field_frame()),
                        );
                    });
            });
            ui.add_space(12.0);

            settings_card(ui, |ui| {
                section(ui, "自动");
                if toggle_row(
                    ui,
                    "崩溃后重启",
                    "10 分钟最多 2 次，没开起来过的不重启",
                    server.settings.restart_on_crash,
                ) {
                    next.settings.restart_on_crash = !server.settings.restart_on_crash;
                }
                setting(
                    ui,
                    "每天重启",
                    "24 小时制，比如 04:30；空着不重启",
                    false,
                    |ui| {
                        let response = text_field(ui, &mut self.run_page.daily, "不重启", 90.0);
                        if response.lost_focus() {
                            match parse_clock(&self.run_page.daily) {
                                Ok(value) => next.settings.daily_restart = value,
                                Err(e) => self.error = Some(e),
                            }
                        }
                    },
                );
            });
            ui.add_space(12.0);

            settings_card(ui, |ui| {
                section(ui, "其他");
                setting(
                    ui,
                    "公网地址",
                    "给朋友的地址，只用来复制",
                    false,
                    |ui| {
                        let response =
                            text_field(ui, &mut self.run_page.address, "example.com:25565", 240.0);
                        if response.lost_focus() {
                            next.settings.public_address = self.run_page.address.trim().to_string();
                        }
                    },
                );
                if path_row(ui, "服务端", &server.dir) {
                    open_folder(&server.dir);
                }
                let state = self.data.state(&server.id);
                if path_row(ui, "快照", &state) {
                    open_folder(&state);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if tiny_button(ui, "改名").clicked() {
                        self.rename = Some(server.name.clone());
                    }
                    if danger_tiny(ui, "从列表里去掉").clicked() {
                        self.ask_forget();
                    }
                    dim(ui, "只是不再管理，文件和快照都留着");
                });
            });
        });
        if let Some(mb) = heap {
            self.set_heap(mb);
        }
        if save_jvm {
            self.save_jvm();
        }
        if let Some(path) = java_pick {
            next.settings.java = path;
            self.needs_restart("Java");
        }
        if next != server {
            let java = next.settings.java != server.settings.java;
            self.save_server(next);
            if java {
                self.load_run();
            }
        }
    }

    fn ask_forget(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if self.is_up() {
            self.error = Some("先停服".into());
            return;
        }
        self.ask(
            &format!("从列表里去掉「{}」？", server.name),
            "服务端文件夹和快照都不动，拖回来能接着用。",
            "去掉",
            move |app| {
                if let Err(e) = app.data.forget(&server.id) {
                    app.error = Some(e.to_string());
                }
                app.selected = None;
                app.reset_pages();
                app.reload_servers();
            },
        );
    }
}

/// `04:30` → 270；空的是不重启。
fn parse_clock(text: &str) -> Result<Option<u32>, String> {
    let text = text.trim().replace('：', ":");
    if text.is_empty() {
        return Ok(None);
    }
    text.split_once(':')
        .and_then(|(h, m)| Some((h.parse::<u32>().ok()?, m.parse::<u32>().ok()?)))
        .filter(|(h, m)| *h < 24 && *m < 60)
        .map(|(h, m)| Some(h * 60 + m))
        .ok_or_else(|| "时间写成 04:30 这样".to_string())
}

#[cfg(test)]
mod tests {
    use super::parse_clock;

    #[test]
    fn clock_input() {
        assert_eq!(parse_clock("04:30"), Ok(Some(270)));
        assert_eq!(parse_clock("4：05"), Ok(Some(245)));
        assert_eq!(parse_clock(" "), Ok(None));
        assert!(parse_clock("25:00").is_err());
        assert!(parse_clock("abc").is_err());
    }
}
