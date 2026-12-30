//! 玩家：在线和来过的人，OP、白名单、封禁、踢出、单人回档。

use crate::app::{App, Page};
use crate::ui::*;
use nailong_core::server::daemon::Command;
use nailong_core::server::players::{self, Player};
use nailong_core::server::world::{self, Operation};
use nailong_core::snapshots::Snapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Online,
    Op,
    Whitelist,
    Banned,
}

#[derive(Default)]
pub struct PlayersState {
    list: Vec<Player>,
    pub stale: bool,
    loading: bool,
    query: String,
    filter: Filter,
    pub focus: bool,
    add: String,
    whitelist: bool,
    online_mode: bool,
    loaded: bool,
    epoch: u64,
}

impl App {
    pub fn load_players(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if self.players.loading {
            self.players.stale = true;
            return;
        }
        self.players.loading = true;
        self.players.epoch = self.players.epoch.wrapping_add(1);
        let epoch = self.players.epoch;
        let id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.run(
            move || {
                let props = server.properties();
                (
                    players::all(&server.dir, &server.world_dir()),
                    props.get("white-list").as_deref() == Some("true"),
                    server.online_mode(),
                )
            },
            move |app, (list, whitelist, online_mode)| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&id)
                    || app.players.epoch != epoch
                {
                    return;
                }
                app.players.loading = false;
                match list {
                    Ok(list) => {
                        app.players.list = list;
                        app.players.loaded = true;
                    }
                    Err(e) => app.error = Some(e.to_string()),
                }
                app.players.whitelist = whitelist;
                app.players.online_mode = online_mode;
            },
        );
    }

    /// 开着服走命令，服务器自己会写名单；停着服才改文件。
    fn change_player(
        &mut self,
        line: String,
        edit: impl FnOnce(&std::path::Path) -> nailong_core::error::Result<()>,
    ) {
        if self.is_up() {
            let server_id = self.selected.clone();
            let sel_gen = self.selection_gen;
            if self.send(Command::Console { line }) {
                // 等服务器写完名单再读；若期间切换了服务器则丢弃。
                let ctx = self.ctx.clone();
                self.run(
                    move || {
                        std::thread::sleep(std::time::Duration::from_millis(700));
                        ctx.request_repaint();
                    },
                    move |app, ()| {
                        if app.selection_gen == sel_gen
                            && server_id.is_some()
                            && app.selected == server_id
                        {
                            app.load_players();
                        }
                    },
                );
            }
            return;
        }
        let Some(dir) = self.server().map(|s| s.dir.clone()) else {
            return;
        };
        if let Err(e) = edit(&dir) {
            self.error = Some(e.to_string());
        }
        self.load_players();
    }

    fn set_op(&mut self, player: &Player, level: Option<u8>) {
        let running = self.is_up();
        let (uuid, name) = (player.uuid.clone(), player.name.clone());
        let line = match level {
            Some(_) => format!("op {name}"),
            None => format!("deop {name}"),
        };
        if running && level.is_some() {
            self.notice("开着服只能给默认等级；停服后可以选 1–4");
        }
        self.change_player(line, move |dir| players::set_op(dir, &uuid, &name, level));
    }

    fn set_whitelisted(&mut self, player: &Player, on: bool) {
        let (uuid, name) = (player.uuid.clone(), player.name.clone());
        let verb = if on { "add" } else { "remove" };
        self.change_player(format!("whitelist {verb} {name}"), move |dir| {
            players::set_whitelisted(dir, &uuid, &name, on)
        });
    }

    fn set_banned(&mut self, player: &Player, on: bool) {
        let (uuid, name) = (player.uuid.clone(), player.name.clone());
        let verb = if on { "ban" } else { "pardon" };
        self.change_player(format!("{verb} {name}"), move |dir| {
            players::set_banned(dir, &uuid, &name, on)
        });
    }

    /// 开关白名单：参数文件和正在跑的服务器一起改。
    pub fn set_whitelist(&mut self, on: bool) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let mut props = server.properties();
        props.set("white-list", if on { "true" } else { "false" });
        if on {
            props.set("enforce-whitelist", "true");
        }
        if let Err(e) = props.save(&server.properties_path()) {
            self.error = Some(e.to_string());
            return;
        }
        self.players.whitelist = on;
        if self.is_up() {
            let line = format!("whitelist {}", if on { "on" } else { "off" });
            self.send(Command::Console { line });
        }
        self.overview.stale = true;
        self.load_params(true);
    }

    fn add_player(&mut self) {
        let name = self.players.add.trim().to_string();
        if !players::valid_name(&name) {
            self.error = Some("名字只能是字母、数字和下划线，最多 16 个".into());
            return;
        }
        let Some(server) = self.server().cloned() else {
            return;
        };
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.players.add.clear();
        let online = server.online_mode();
        let lookup = name.clone();
        self.run(
            move || players::lookup(&server.dir, &lookup, online),
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected.as_ref() != Some(&server_id) {
                    return;
                }
                match result {
                    Ok(uuid) => {
                        let player = Player {
                            uuid,
                            name: name.clone(),
                            ..Player::default()
                        };
                        app.set_whitelisted(&player, true);
                        app.notice(format!("已把 {name} 加进白名单"));
                    }
                    Err(e) => app.error = Some(e.to_string()),
                }
            },
        );
    }

    pub fn players_page(&mut self, ui: &mut egui::Ui) {
        let status = self.current_status();
        let online = |name: &str| status.players.contains(name);
        let total = self.players.list.len();
        let seen = self
            .players
            .list
            .iter()
            .filter(|p| p.last_seen.is_some())
            .count();
        let subtitle = format!("{} 人在线 · 来过 {seen} 人", status.players.len());
        let mut add = false;
        header(ui, "玩家", &subtitle, |ui| {
            add |= motion::primary_sized(
                ui,
                "加白名单",
                !self.players.add.trim().is_empty(),
                92.0,
                32.0,
                13.0,
            );
            let field = text_field(ui, &mut self.players.add, "玩家名字", 150.0);
            add |= field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let p = &mut self.players;
            let search = search_field(ui, &mut p.query, "搜索玩家", 150.0);
            if std::mem::take(&mut p.focus) {
                search.request_focus();
            }
        });
        if add {
            self.add_player();
        }

        // 谁能进来。
        let mut toggle = false;
        settings_card(ui, |ui| {
            let hint = match (self.players.online_mode, self.players.whitelist) {
                (_, true) => "只让名单里的人进",
                (true, false) => "正版验证开着，谁都能进",
                (false, false) => "正版验证关着，名字可以冒用",
            };
            toggle = toggle_row(ui, "白名单", hint, self.players.whitelist);
        });
        if toggle {
            let on = !self.players.whitelist;
            let listed = self.players.list.iter().filter(|p| p.whitelisted).count();
            if on && listed == 0 {
                self.ask(
                    "打开白名单？",
                    "名单是空的，除了 OP 谁都进不来。",
                    "打开",
                    |app| app.set_whitelist(true),
                );
            } else {
                self.set_whitelist(on);
            }
        }
        ui.add_space(12.0);

        let count = |f: Filter| {
            self.players
                .list
                .iter()
                .filter(|p| keep(p, f, online(&p.name)))
                .count()
        };
        let tabs = [
            (Filter::All, "全部"),
            (Filter::Online, "在线"),
            (Filter::Op, "OP"),
            (Filter::Whitelist, "白名单"),
            (Filter::Banned, "封禁"),
        ]
        .map(|(f, label)| (f, label, count(f)));
        ui.horizontal(|ui| {
            segmented_bar(ui, "players_filter", |ui| {
                for (f, label, n) in tabs {
                    if content_tab(ui, label, n, self.players.filter == f).clicked() {
                        self.players.filter = f;
                    }
                }
            });
        });
        ui.add_space(10.0);

        let query = self.players.query.trim().to_lowercase();
        let filter = self.players.filter;
        let mut rows: Vec<Player> = self
            .players
            .list
            .iter()
            .filter(|p| keep(p, filter, online(&p.name)))
            .filter(|p| query.is_empty() || p.name.to_lowercase().contains(&query))
            .cloned()
            .collect();
        rows.sort_by_key(|p| {
            (
                !online(&p.name),
                std::cmp::Reverse(p.last_seen.unwrap_or(0)),
                p.name.to_lowercase(),
            )
        });
        if rows.is_empty() {
            let (title, detail) = if !self.players.loaded {
                ("正在读…", "")
            } else if total == 0 {
                ("还没有人来过", "在右上角把朋友加进白名单")
            } else {
                ("没有符合的人", "换个筛选或搜索词")
            };
            empty(ui, title, detail);
            return;
        }
        scroll(ui, "players", |ui| {
            let height = 52.0;
            for player in rows {
                self.player_row(ui, &player, online(&player.name), height);
            }
        });
    }

    fn player_row(&mut self, ui: &mut egui::Ui, player: &Player, online: bool, height: f32) {
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), height),
            egui::Sense::hover(),
        );
        list_row_fill(ui, rect, false, &response);
        ui.painter().line_segment(
            [rect.left_bottom(), rect.right_bottom()],
            egui::Stroke::new(1.0, t::hairline()),
        );
        let tone = t::monogram_tone(&player.name);
        let icon = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 26.0, rect.center().y),
            egui::vec2(30.0, 30.0),
        );
        ui.painter()
            .rect_filled(icon, motion::R, t::tint(tone, 0.16));
        ui.painter().text(
            icon.center(),
            egui::Align2::CENTER_CENTER,
            player.name.chars().next().unwrap_or('?').to_uppercase(),
            egui::FontId::new(14.0, bold_family()),
            tone,
        );
        if online {
            ui.painter().circle(
                icon.right_bottom() - egui::vec2(2.0, 2.0),
                4.5,
                t::ok(),
                egui::Stroke::new(1.5, t::bg()),
            );
        }
        let name = if player.name.is_empty() {
            short_text(&player.uuid, 13)
        } else {
            player.name.clone()
        };
        ui.painter().text(
            egui::pos2(rect.left() + 52.0, rect.center().y - 9.0),
            egui::Align2::LEFT_CENTER,
            &name,
            egui::FontId::new(13.5, bold_family()),
            if player.banned { t::dim() } else { t::ink() },
        );
        let seen = match player.last_seen {
            _ if online => "在线".to_string(),
            Some(at) => human_age(at),
            None => "没来过".into(),
        };
        ui.painter().text(
            egui::pos2(rect.left() + 52.0, rect.center().y + 9.0),
            egui::Align2::LEFT_CENTER,
            seen,
            egui::FontId::proportional(12.0),
            if online { t::ok() } else { t::sub() },
        );
        let area = rect.shrink2(egui::vec2(10.0, 8.0));
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt(("player", &player.uuid))
                .max_rect(area)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        let ui = &mut child;
        ui.spacing_mut().item_spacing.x = 8.0;
        let known = !player.name.is_empty();
        let menu = egui::containers::menu::MenuButton::from_button(
            egui::Button::new(egui::RichText::new("⋯").size(15.0).color(t::sub()))
                .fill(egui::Color32::TRANSPARENT)
                .stroke(egui::Stroke::NONE)
                .min_size(egui::vec2(26.0, 24.0)),
        );
        let _ = menu.ui(ui, |ui| {
            ui.set_min_width(150.0);
            if ui.button("复制 UUID").clicked() {
                ui.ctx().copy_text(player.uuid.clone());
                ui.close();
            }
            if known && ui.button("回档背包和位置…").clicked() {
                self.open_player_rollback(player);
                ui.close();
            }
            if online && ui.button("踢出").clicked() {
                self.send(Command::Console {
                    line: format!("kick {}", player.name),
                });
                ui.close();
            }
            let ban = if player.banned { "解封" } else { "封禁…" };
            let text = egui::RichText::new(ban).color(t::danger());
            if known && ui.button(text).clicked() {
                if player.banned {
                    self.set_banned(player, false);
                } else {
                    let target = player.clone();
                    self.ask(
                        &format!("封禁 {}？", player.name),
                        "会立刻踢出，以后也进不来。",
                        "封禁",
                        move |app| app.set_banned(&target, true),
                    );
                }
                ui.close();
            }
        });
        if player.banned {
            tag_pill(ui, "已封禁", t::danger(), t::tint(t::danger(), 0.12));
        }
        if known {
            let mut level = player.op.map_or("0".to_string(), |l| l.to_string());
            if pick(ui, ("op", &player.uuid), &mut level, OPS, 108.0) {
                let level: u8 = level.parse().unwrap_or(0);
                self.set_op(player, (level > 0).then_some(level));
            }
            let response = chip(ui, "白名单", player.whitelisted);
            if response.clicked() {
                self.set_whitelisted(player, !player.whitelisted);
            }
        }
    }

    fn open_player_rollback(&mut self, player: &Player) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let data = self.data.clone();
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let player = player.clone();
        self.run(
            move || world::list(&data, &server),
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected.as_ref() != Some(&server_id) {
                    return;
                }
                match result {
                    Ok(list) => app.pick_player_snapshot(player, list),
                    Err(e) => app.error = Some(e.to_string()),
                }
            },
        );
    }

    fn pick_player_snapshot(&mut self, player: Player, list: Vec<Snapshot>) {
        let path = format!("playerdata/{}.dat", players::dashed(&player.uuid));
        let items: Vec<(String, u64)> = list
            .iter()
            .rev()
            .filter(|s| s.files.iter().any(|f| f.path == path))
            .take(40)
            .map(|s| (s.id.clone(), s.created_at))
            .collect();
        if items.is_empty() {
            self.error = Some(format!("快照里没有 {} 的数据", player.name));
            return;
        }
        let title = format!("把 {} 回档到", player.name);
        let uuid = player.uuid.clone();
        self.confirm = Some(crate::dialogs::confirm::Confirm::choose(
            &title,
            "背包、位置、经验回到那时，世界不动。动手前自动留一份快照。",
            "回档",
            items
                .iter()
                .map(|(_, at)| format!("{} · {}", human_age(*at), crate::pages::world::clock(*at)))
                .collect(),
            move |app, index| {
                app.perform(Operation::Player {
                    id: items[index].0.clone(),
                    uuid,
                });
                app.go(Page::World);
            },
        ));
    }
}

const OPS: &[(&str, &str)] = &[
    ("0", "不是 OP"),
    ("1", "OP 1 级"),
    ("2", "OP 2 级"),
    ("3", "OP 3 级"),
    ("4", "OP 4 级"),
];

fn keep(player: &Player, filter: Filter, online: bool) -> bool {
    match filter {
        Filter::All => true,
        Filter::Online => online,
        Filter::Op => player.op.is_some(),
        Filter::Whitelist => player.whitelisted,
        Filter::Banned => player.banned,
    }
}
