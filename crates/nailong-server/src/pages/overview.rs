//! 概览：状态、开停、数字、要处理的事、最近的崩溃。

use crate::app::{App, Page};
use crate::ui::*;
use nailong_core::server::console::{self, Crash};
use nailong_core::server::daemon::{self, Command, State};
use nailong_core::server::{Warning, WarningCode, detect, warnings};
use nailong_core::tuning;
use std::path::PathBuf;

#[derive(Default)]
pub struct OverviewState {
    pub stale: bool,
    loading: bool,
    warnings: Vec<Warning>,
    crashes: Vec<(PathBuf, u64, Crash)>,
    heap: Option<u32>,
    max_players: String,
    eula: bool,
    agree: bool,
    loaded: bool,
    epoch: u64,
}

impl App {
    pub fn load_overview(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if self.overview.loading {
            self.overview.stale = true;
            return;
        }
        self.overview.loading = true;
        self.overview.epoch = self.overview.epoch.wrapping_add(1);
        let epoch = self.overview.epoch;
        let running = self.is_up();
        let id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.run(
            move || {
                let props = server.properties();
                (
                    warnings(&server, running),
                    crashes(&server.dir),
                    detect::heap_mb(&server.dir),
                    props.get("max-players").unwrap_or_else(|| "20".into()),
                    server.eula(),
                )
            },
            move |app, (warnings, crashes, heap, max, eula)| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&id)
                    || app.overview.epoch != epoch
                {
                    return;
                }
                app.overview.loading = false;
                let o = &mut app.overview;
                o.warnings = warnings;
                o.crashes = crashes;
                o.heap = heap;
                o.max_players = max;
                o.eula = eula;
                o.loaded = true;
            },
        );
    }

    pub fn overview_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let status = self.current_status();
        let launching = self.launching.contains_key(&server.id);
        let label = self
            .runtime()
            .map(|r| r.label())
            .unwrap_or_else(|| "认不出服务端".into());
        let state = self.state_text(&server.id);
        let tone = self.state_color(&server.id);
        let subtitle = match status.started_at {
            Some(at) if status.state.alive() => {
                format!(
                    "{label} · 已运行 {}",
                    duration(daemon::now().saturating_sub(at))
                )
            }
            _ => label,
        };
        header(ui, &server.name, &subtitle, |ui| {
            if launching || matches!(status.state, State::Working) {
                motion::primary_sized(ui, &state, false, 120.0, 36.0, 14.0);
                return;
            }
            match status.state {
                State::Stopped | State::Crashed => {
                    if motion::primary_sized(ui, "开服", true, 120.0, 36.0, 14.0) {
                        self.start_server();
                    }
                }
                State::Stopping => {
                    if danger_button(ui, "强制结束", 100.0, 34.0).clicked() {
                        self.ask(
                            "强制结束？",
                            "还没存盘的内容会丢。正在存盘就再等等。",
                            "强制结束",
                            |app| {
                                app.send(Command::Kill);
                            },
                        );
                    }
                    motion::secondary_sized(ui, "停服中…", false, 100.0, 34.0, 13.0);
                }
                State::Waiting => {
                    if motion::secondary_sized(ui, "不重启了", true, 100.0, 34.0, 13.0).clicked()
                    {
                        self.send(Command::Stop);
                    }
                }
                _ => {
                    if motion::primary_sized(ui, "停服", true, 92.0, 36.0, 14.0) {
                        self.ask_stop();
                    }
                    if status.state == State::Running
                        && motion::secondary_sized(ui, "重启", true, 76.0, 36.0, 13.0).clicked()
                    {
                        self.ask_restart();
                    }
                }
            }
        });
        scroll(ui, "overview", |ui| {
            // 状态和地址。
            ui.horizontal(|ui| {
                let (dot, _) = ui.allocate_exact_size(egui::vec2(10.0, 20.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 4.0, tone);
                ui.label(
                    egui::RichText::new(&state)
                        .size(14.0)
                        .family(bold_family())
                        .color(t::ink()),
                );
                if let Some(message) = &status.message
                    && (status.failed || matches!(status.state, State::Working | State::Waiting))
                {
                    let color = if status.failed { t::danger() } else { t::sub() };
                    ui.add(
                        egui::Label::new(egui::RichText::new(message).size(13.0).color(color))
                            .truncate(),
                    )
                    .on_hover_text(message);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if action_link(ui, "打开文件夹")
                        .on_hover_text(server.dir.display().to_string())
                        .clicked()
                    {
                        open_folder(&server.dir);
                    }
                    let address = match server.settings.public_address.trim() {
                        "" => format!("localhost:{}", server.port()),
                        text => text.to_string(),
                    };
                    if action_link(ui, &address)
                        .on_hover_text("点一下复制")
                        .clicked()
                    {
                        ui.ctx().copy_text(address.clone());
                        self.notice(format!("已复制 {address}"));
                    }
                });
            });
            ui.add_space(12.0);
            self.eula_card(ui);

            // 数字。
            let gap = 12.0;
            let width = ((ui.available_width() - gap * 3.0) / 4.0).max(120.0);
            let live = status.state.alive();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let names: Vec<&str> = status.players.iter().map(String::as_str).collect();
                let detail = match names.as_slice() {
                    [] => "没有人在线".to_string(),
                    some => some.join("、"),
                };
                if tile(
                    ui,
                    width,
                    "在线",
                    &format!("{} / {}", names.len(), self.overview.max_players),
                    &short_text(&detail, 22),
                    t::ink(),
                )
                .on_hover_text(detail)
                .clicked()
                {
                    self.go(Page::Players);
                }
                let (value, color) = match status.tps {
                    Some(tps) if live => (
                        format!("{tps:.1}"),
                        if tps >= 19.0 {
                            t::ok()
                        } else if tps >= 15.0 {
                            t::warn()
                        } else {
                            t::danger()
                        },
                    ),
                    _ => ("—".into(), t::dim()),
                };
                let detail = match status.lag {
                    Some((ms, at)) if live => {
                        format!("{} 卡过 {:.1} 秒", human_age(at), ms as f32 / 1000.0)
                    }
                    _ if live => "点一下测".into(),
                    _ => String::new(),
                };
                let tps = tile(ui, width, "TPS", &value, &detail, color);
                let tps = tps.on_hover_text("满速是 20，点一下测");
                if tps.clicked() && status.state == State::Running {
                    let command = match self.runtime().map(|r| r.loader) {
                        Some(detect::Loader::Forge) => Some("forge tps"),
                        Some(detect::Loader::NeoForge) => Some("neoforge tps"),
                        Some(detect::Loader::Other) => Some("tps"),
                        _ => None,
                    };
                    match command {
                        Some(line) => {
                            self.send(Command::Console { line: line.into() });
                        }
                        None => self.notice("这个服务端没有测 TPS 的命令"),
                    }
                }
                let used = status.java_pid.and_then(daemon::memory_mb);
                let detail = match self.overview.heap {
                    Some(mb) => format!("上限 {}", tuning::gb(mb)),
                    None => "没设上限".into(),
                };
                if tile(
                    ui,
                    width,
                    "内存",
                    &used.map_or("—".into(), |mb| format!("{:.1} GB", mb as f32 / 1024.0)),
                    &detail,
                    if used.is_some() { t::ink() } else { t::dim() },
                )
                .on_hover_text("实际占用，含 Java 自己用的")
                .clicked()
                {
                    self.go(Page::Run);
                }
                let value = match status.last_snapshot.or(self.world.newest()) {
                    Some(at) => human_age(at),
                    None => "没有".into(),
                };
                let every = server.settings.snapshot_minutes;
                let detail = if every == 0 {
                    "自动快照已关".into()
                } else {
                    format!("每 {every} 分钟")
                };
                if tile(ui, width, "上次快照", &value, &detail, t::ink()).clicked() {
                    self.go(Page::World);
                }
            });
            ui.add_space(16.0);

            if !self.overview.warnings.is_empty() {
                let items = self.overview.warnings.clone();
                settings_card(ui, |ui| {
                    section(ui, "要处理");
                    for warning in items {
                        ui.horizontal(|ui| {
                            let (dot, _) = ui
                                .allocate_exact_size(egui::vec2(10.0, 30.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.5, t::warn());
                            ui.label(
                                egui::RichText::new(&warning.title)
                                    .size(13.5)
                                    .color(t::ink()),
                            );
                            dim(ui, &warning.detail);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| match warning.code {
                                    WarningCode::OfflineOps => {
                                        if action_link(ui, "去看玩家").clicked() {
                                            self.go(Page::Players);
                                        }
                                    }
                                    WarningCode::RconPassword => {
                                        if action_link(ui, "去参数").clicked() {
                                            self.params.query = "rcon".into();
                                            self.go(Page::Params);
                                        }
                                    }
                                    WarningCode::PortBusy => {
                                        if action_link(ui, "去参数").clicked() {
                                            self.params.query = "server-port".into();
                                            self.go(Page::Params);
                                        }
                                    }
                                },
                            );
                        });
                    }
                });
                ui.add_space(14.0);
            }

            settings_card(ui, |ui| {
                ui.horizontal(|ui| {
                    section(ui, "最近的崩溃");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if action_link(ui, "日志文件夹").clicked() {
                            open_folder(&server.dir.join("logs"));
                        }
                    });
                });
                if self.overview.crashes.is_empty() {
                    note(ui, "没有崩溃报告");
                }
                for (path, at, crash) in &self.overview.crashes {
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 46.0),
                        egui::Sense::click(),
                    );
                    list_row_fill(ui, rect, false, &response);
                    let clip = ui.painter().with_clip_rect(rect);
                    clip.text(
                        egui::pos2(rect.left() + 10.0, rect.top() + 14.0),
                        egui::Align2::LEFT_CENTER,
                        if crash.description.is_empty() {
                            "崩溃报告"
                        } else {
                            &crash.description
                        },
                        egui::FontId::proportional(13.5),
                        t::ink(),
                    );
                    let detail = if crash.suspects.is_empty() {
                        crash.error.clone()
                    } else {
                        format!("可能是 {}", crash.suspects.join("、"))
                    };
                    clip.text(
                        egui::pos2(rect.left() + 10.0, rect.top() + 33.0),
                        egui::Align2::LEFT_CENTER,
                        short_text(&detail, 90),
                        egui::FontId::proportional(12.5),
                        t::sub(),
                    );
                    clip.text(
                        egui::pos2(rect.right() - 10.0, rect.top() + 14.0),
                        egui::Align2::RIGHT_CENTER,
                        human_age(*at),
                        egui::FontId::proportional(12.5),
                        t::dim(),
                    );
                    if response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(format!("{}\n点一下打开", crash.error))
                        .clicked()
                    {
                        open_folder(path);
                    }
                }
            });
        });
    }

    fn eula_card(&mut self, ui: &mut egui::Ui) {
        if !self.overview.loaded || self.overview.eula {
            return;
        }
        settings_card(ui, |ui| {
            section(ui, "Minecraft 最终用户许可协议（EULA）");
            ui.horizontal(|ui| {
                note(ui, "开服前要同意 Mojang 的协议。");
                if action_link(ui, "看协议").clicked() {
                    ui.ctx()
                        .open_url(egui::OpenUrl::new_tab("https://aka.ms/MinecraftEULA"));
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut self.overview.agree,
                    egui::RichText::new("我看过并同意").size(13.0),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if motion::primary_sized(ui, "确定", self.overview.agree, 80.0, 30.0, 13.0)
                        && let Some(server) = self.server().cloned()
                    {
                        match server.accept_eula() {
                            Ok(()) => self.overview.eula = true,
                            Err(e) => self.error = Some(e.to_string()),
                        }
                    }
                });
            });
        });
        ui.add_space(14.0);
    }
}

/// 最近三份崩溃报告。
fn crashes(dir: &std::path::Path) -> Vec<(PathBuf, u64, Crash)> {
    let mut files: Vec<(PathBuf, u64)> = std::fs::read_dir(dir.join("crash-reports"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt"))
        .filter_map(|e| {
            let at = e.metadata().ok()?.modified().ok()?;
            let secs = at.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
            Some((e.path(), secs))
        })
        .collect();
    files.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
    files.truncate(3);
    files
        .into_iter()
        .filter_map(|(path, at)| {
            let bytes = std::fs::read(&path).ok()?;
            let crash = console::crash_report(&String::from_utf8_lossy(&bytes));
            Some((path, at, crash))
        })
        .collect()
}
