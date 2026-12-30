//! 世界：快照时间线、回档区块、整份恢复、导入世界和数据包。

use crate::app::App;
use crate::dialogs::confirm::Confirm;
use crate::tasks::report;
use crate::ui::*;
use nailong_core::server::daemon::{Command, State};
use nailong_core::server::world::{self, Operation};
use nailong_core::snapshots::{self, Snapshot};
use std::path::PathBuf;

#[derive(Default)]
pub struct WorldState {
    /// 新的在前。
    list: Vec<Snapshot>,
    worlds: Vec<String>,
    datapacks: Vec<String>,
    repo: u64,
    loading: bool,
    loaded: bool,
    pub stale: bool,
    epoch: u64,
}

impl WorldState {
    pub fn newest(&self) -> Option<u64> {
        self.list.first().map(|s| s.created_at)
    }
}

/// `11-30 18:05`。
pub fn clock(secs: u64) -> String {
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|at| {
            at.with_timezone(&chrono::Local)
                .format("%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn day(secs: u64) -> String {
    let Some(at) = chrono::DateTime::from_timestamp(secs as i64, 0) else {
        return String::new();
    };
    let date = at.with_timezone(&chrono::Local).date_naive();
    let today = chrono::Local::now().date_naive();
    match (today - date).num_days() {
        0 => "今天".into(),
        1 => "昨天".into(),
        _ => date.format("%Y-%m-%d").to_string(),
    }
}

impl App {
    pub fn load_world(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if self.world.loading {
            self.world.stale = true;
            return;
        }
        self.world.loading = true;
        self.world.epoch = self.world.epoch.wrapping_add(1);
        let epoch = self.world.epoch;
        let data = self.data.clone();
        let id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.run(
            move || {
                let packs: Vec<String> = std::fs::read_dir(server.world_dir().join("datapacks"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect();
                (
                    world::list(&data, &server),
                    world::worlds(&server),
                    packs,
                    snapshots::repo_stats(&data.state(&server.id)).1,
                )
            },
            move |app, (list, worlds, packs, repo)| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&id)
                    || app.world.epoch != epoch
                {
                    return;
                }
                app.world.loading = false;
                match list {
                    Ok(mut list) => {
                        list.sort_by_key(|s| std::cmp::Reverse(s.created_at));
                        app.world.list = list;
                        app.world.loaded = true;
                    }
                    Err(e) => app.error = Some(e.to_string()),
                }
                app.world.worlds = worlds;
                app.world.datapacks = packs;
                app.world.repo = repo;
            },
        );
    }

    /// 回档：开着服交给守护进程（停服 → 回档 → 再开），停着就直接做。
    pub fn perform(&mut self, operation: Operation) {
        if self.is_up() {
            if self.send(Command::Operation { operation }) {
                self.notice("正在停服，回档后会自动再开");
            }
            return;
        }
        let Some(server) = self.server().cloned() else {
            return;
        };
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let data = self.data.clone();
        self.start(
            "回档",
            move |_| world::perform(&data, &server, &operation),
            move |app, result| {
                report(app, result);
                if app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id) {
                    app.load_world();
                }
            },
        );
    }

    fn snapshot_now(&mut self) {
        if self.is_up() {
            if self.send(Command::Snapshot) {
                self.notice("正在快照");
            }
            return;
        }
        let Some(server) = self.server().cloned() else {
            return;
        };
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let data = self.data.clone();
        self.start(
            "快照",
            move |_| world::backup(&data, &server, None),
            move |app, result| {
                report(app, result.map(|_| "已快照".to_string()));
                if app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id) {
                    app.load_world();
                }
            },
        );
    }

    fn delete_snapshot(&mut self, snapshot: &Snapshot) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let data = self.data.clone();
        let (id, world) = (snapshot.id.clone(), snapshot.world.clone());
        self.ask(
            "删掉这份快照？",
            &format!("{}，删了找不回来。", clock(snapshot.created_at)),
            "删除",
            move |app| {
                app.run(
                    move || snapshots::delete(&data.state(&server.id), &world, &id),
                    move |app, result| {
                        if let Err(e) = result {
                            app.error = Some(e.to_string());
                        }
                        if app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id)
                        {
                            app.load_world();
                        }
                    },
                );
            },
        );
    }

    fn ask_whole(&mut self, snapshot: &Snapshot) {
        let id = snapshot.id.clone();
        let online = self.current_status().players.len();
        let mut detail = format!(
            "世界回到 {}。现在的世界先留一份快照，换下来的在回收站。",
            clock(snapshot.created_at)
        );
        if self.is_up() {
            detail.push_str("会先停服，完了自动再开。");
        }
        if online > 0 {
            detail.push_str(&format!("{online} 人在线，会断开。"));
        }
        self.ask("恢复整个世界？", &detail, "恢复", move |app| {
            app.perform(Operation::Whole { id });
        });
    }

    pub fn ask_import_world(&mut self, path: PathBuf) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        self.confirm = Some(Confirm::choose(
            &format!("导入世界「{}」", short_text(&name, 30)),
            "现在的世界不动，新的放在旁边。",
            "导入",
            vec!["导入并换成它（重启后生效）".into(), "只导入".into()],
            move |app, index| {
                let switch = index == 0;
                app.start(
                    "导入世界",
                    move |_| world::import(&server, &path),
                    move |app, result| {
                        let same = app.selection_gen == sel_gen
                            && app.selected.as_ref() == Some(&server_id);
                        match result {
                            Ok(name) => {
                                if same && switch {
                                    app.use_world(&name);
                                } else {
                                    app.notice(format!("已导入到 {name}"));
                                }
                                if same {
                                    app.load_world();
                                }
                            }
                            Err(e) => report(app, Err(e)),
                        }
                    },
                );
            },
        ));
    }

    /// 换一个世界：改 `level-name`。
    fn use_world(&mut self, name: &str) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let mut props = server.properties();
        props.set("level-name", name);
        match props.save(&server.properties_path()) {
            Ok(()) => {
                self.needs_restart(format!("世界换成 {name}"));
                self.notice(format!("世界换成了 {name}"));
                self.load_params(false);
                self.world = Default::default();
                self.load_world();
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn import_datapack(&mut self, path: PathBuf) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        self.start(
            "装数据包",
            move |_| world::add_datapack(&server, &path),
            move |app, result| {
                let same =
                    app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id);
                match result {
                    Ok(name) => {
                        if same && app.current_status().state == State::Running {
                            app.notice(format!("已装 {name}，在控制台 reload 生效"));
                        } else {
                            app.notice(format!("已装 {name}"));
                        }
                        if same {
                            app.load_world();
                        }
                    }
                    Err(e) => report(app, Err(e)),
                }
            },
        );
    }

    fn set_interval(&mut self, minutes: u64) {
        let Some(mut server) = self.server().cloned() else {
            return;
        };
        server.settings.snapshot_minutes = minutes;
        self.save_server(server);
    }

    pub fn save_server(&mut self, server: nailong_core::server::Server) {
        match self.data.update(&server) {
            Ok(()) => {
                if let Some(slot) = self.servers.iter_mut().find(|s| s.id == server.id) {
                    *slot = server;
                }
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn world_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let status = self.current_status();
        let level = server.level_name();
        let subtitle = format!(
            "{level} · {} 份快照 · 共占 {}",
            self.world.list.len(),
            human_size(self.world.repo)
        );
        let busy = status.snapshotting || self.task.is_some();
        header(ui, "世界", &subtitle, |ui| {
            let label = if status.snapshotting {
                "快照中…"
            } else {
                "立即快照"
            };
            if motion::primary_sized(ui, label, !busy, 100.0, 34.0, 13.0) {
                self.snapshot_now();
            }
            if action_link(ui, "打开文件夹").clicked() {
                open_folder(&server.world_dir());
            }
        });

        settings_card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("自动快照").size(13.5).color(t::ink()));
                ui.add_space(6.0);
                for (minutes, label) in [
                    (0, "关"),
                    (10, "10 分钟"),
                    (30, "30 分钟"),
                    (60, "1 小时"),
                    (180, "3 小时"),
                ] {
                    let on = server.settings.snapshot_minutes == minutes;
                    if chip(ui, label, on).clicked() && !on {
                        self.set_interval(minutes);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut keep = server.settings.snapshot_keep as i64;
                    if number(ui, &mut keep, 2..=1000, " 份") {
                        let mut next = server.clone();
                        next.settings.snapshot_keep = keep.max(2) as usize;
                        self.save_server(next);
                    }
                    ui.label(egui::RichText::new("留").size(13.0).color(t::sub()));
                });
            });
            let others: Vec<String> = self
                .world
                .worlds
                .iter()
                .filter(|w| **w != level)
                .cloned()
                .collect();
            if !others.is_empty() || !self.world.datapacks.is_empty() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if !others.is_empty() {
                        ui.label(egui::RichText::new("别的世界").size(13.0).color(t::sub()));
                        let mut picked = None;
                        egui::ComboBox::from_id_salt("other_worlds")
                            .selected_text(format!("{} 个", others.len()))
                            .show_ui(ui, |ui| {
                                for name in &others {
                                    if ui.button(format!("换成 {name}")).clicked() {
                                        picked = Some(name.clone());
                                    }
                                }
                            });
                        if let Some(name) = picked {
                            self.ask(
                                &format!("换成世界 {name}？"),
                                "现在的世界留着，重启后生效。",
                                "换成它",
                                move |app| app.use_world(&name),
                            );
                        }
                        ui.add_space(10.0);
                    }
                    let n = self.world.datapacks.len();
                    if n > 0
                        && action_link(ui, &format!("{n} 个数据包"))
                            .on_hover_text(self.world.datapacks.join("\n"))
                            .clicked()
                    {
                        open_folder(&server.world_dir().join("datapacks"));
                    }
                });
            }
        });
        ui.add_space(12.0);

        if self.world.list.is_empty() {
            if self.world.loaded {
                empty(ui, "还没有快照", "没改的区块不重复存，多做几份也不占多少");
            } else {
                empty(ui, "正在读…", "");
            }
            return;
        }
        enum Do {
            Chunks(usize),
            Whole(usize),
            Delete(usize),
        }
        let mut action = None;
        scroll(ui, "snapshots", |ui| {
            let mut last = String::new();
            for (i, snapshot) in self.world.list.iter().enumerate() {
                let today = day(snapshot.created_at);
                if today != last {
                    if i > 0 {
                        ui.add_space(8.0);
                    }
                    section(ui, &today);
                    last = today;
                }
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 44.0),
                    egui::Sense::hover(),
                );
                list_row_fill(ui, rect, false, &response);
                let x = rect.left() + 14.0;
                ui.painter().line_segment(
                    [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                    egui::Stroke::new(1.0, t::hairline()),
                );
                let auto = snapshot.note.is_none();
                ui.painter().circle_filled(
                    egui::pos2(x, rect.center().y),
                    if auto { 3.5 } else { 4.5 },
                    if auto { t::dot() } else { t::accent() },
                );
                let time = clock(snapshot.created_at);
                ui.painter().text(
                    egui::pos2(rect.left() + 32.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    time.split(' ').next_back().unwrap_or_default(),
                    egui::FontId::new(14.0, bold_family()),
                    t::ink(),
                );
                let detail = match &snapshot.note {
                    Some(note) => format!("{note} · {}", human_size(snapshot.bytes)),
                    None => human_size(snapshot.bytes),
                };
                ui.painter().text(
                    egui::pos2(rect.left() + 88.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    detail,
                    egui::FontId::proportional(13.0),
                    t::sub(),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("snap", &snapshot.id))
                        .max_rect(rect.shrink2(egui::vec2(8.0, 6.0)))
                        .layout(egui::Layout::right_to_left(egui::Align::Center)),
                );
                let ui = &mut child;
                let menu = egui::containers::menu::MenuButton::from_button(
                    egui::Button::new(egui::RichText::new("⋯").size(15.0).color(t::sub()))
                        .fill(egui::Color32::TRANSPARENT)
                        .stroke(egui::Stroke::NONE)
                        .min_size(egui::vec2(26.0, 24.0)),
                );
                let _ = menu.ui(ui, |ui| {
                    ui.set_min_width(140.0);
                    if ui.button("恢复整个世界…").clicked() {
                        action = Some(Do::Whole(i));
                        ui.close();
                    }
                    let text = egui::RichText::new("删除…").color(t::danger());
                    if ui.button(text).clicked() {
                        action = Some(Do::Delete(i));
                        ui.close();
                    }
                });
                if tiny_button(ui, "回档区块").clicked() {
                    action = Some(Do::Chunks(i));
                }
            }
        });
        match action {
            Some(Do::Chunks(i)) => {
                let snapshot = self.world.list[i].clone();
                self.open_chunks(&snapshot);
            }
            Some(Do::Whole(i)) => {
                let snapshot = self.world.list[i].clone();
                self.ask_whole(&snapshot);
            }
            Some(Do::Delete(i)) => {
                let snapshot = self.world.list[i].clone();
                self.delete_snapshot(&snapshot);
            }
            None => {}
        }
    }
}
